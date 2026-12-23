//! 【TUI】【上下文面板】宽屏并排显示分类与明细，窄屏逐层进入，命中区域与实际绘制共用坐标。

pub(crate) mod detail;
mod trend;

use super::format::format_compact_tokens as tokens;
use crate::app::context_inspector::{Action, Inspector, Layout, Page};
use crate::i18n::t;
use crate::{linebreak::clip, sanitize::sanitize_inline, theme};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    style::Style,
    text::{Line, Span},
    widgets::Clear,
};
use unicode_width::UnicodeWidthStr;

/// 【TUI】【富文本】在 frame 的 r 内按 spans 绘制富文本行，无返回值。
pub(crate) fn rich(frame: &mut Frame, r: Rect, line: Line<'_>) {
    if r.height == 0 || r.width == 0 {
        return;
    }
    frame.render_widget(line, r);
}

/// 【TUI】【行定位】用父区域 area、行偏移 dy 和水平留白 pad 返回一行的安全边界。
pub(crate) fn row(area: Rect, dy: u16, pad: u16) -> Rect {
    Rect::new(
        area.x + pad,
        area.y + dy,
        area.width.saturating_sub(pad * 2),
        if dy < area.height { 1 } else { 0 },
    )
}

/// 【TUI】【文本】在 frame 的 r 内以 style 单行绘制 label，无返回值。
fn text(frame: &mut Frame, r: Rect, label: &str, style: Style) {
    if r.height == 0 || r.width == 0 {
        return;
    }
    frame.render_widget(Line::styled(clip(label, r.width), style), r);
}

/// 【TUI】【按钮】在 r 内绘制 label 并将对应 action 和实际热区登记到 view，无返回值。
fn button(frame: &mut Frame, view: &mut Inspector, r: Rect, label: &str, action: Action) {
    let style = if view.hover == Some(action) || view.pressed == Some(action) {
        theme::picked_bar()
    } else {
        theme::dim()
    };
    frame.buffer_mut().set_style(r, style);
    text(frame, r, label, style);
    view.layout.targets.push((r, action));
}

/// 【TUI】【面板标题】提供返回与关闭，剩余空间显示当前模型，返回值为空。
fn header(frame: &mut Frame, area: Rect, v: &mut Inspector) {
    let lang = v.lang;
    let mut bar = row(area, 0, 1);
    let close_text = t(lang, "关闭 q", "Close q");
    let close_w = close_text.width() as u16;
    let close = Rect::new(
        bar.right().saturating_sub(close_w),
        bar.y,
        close_w.min(bar.width),
        1,
    );
    button(frame, v, close, close_text, Action::Close);
    bar.width = bar.width.saturating_sub(close_w + 2);
    if v.page != Page::Categories && bar.width >= 10 {
        let back = t(lang, "‹ 返回", "‹ Back");
        let width = back.width() as u16;
        button(
            frame,
            v,
            Rect::new(bar.x, bar.y, width, 1),
            back,
            Action::Back,
        );
        bar.x += width + 2;
        bar.width = bar.width.saturating_sub(width + 2);
    }
    let model = sanitize_inline(&v.report.model);
    let title = t(lang, "上下文", "Context");
    let head = theme::accent_bold();
    let mut text_w = (title.width() + model.width() + 3) as u16;
    if text_w > bar.width {
        text_w = bar.width;
    }
    let target = Rect::new(bar.x, bar.y, text_w, 1);
    let line = if text_w as usize > title.width() + 2 {
        let room = text_w as usize - title.width() - 3;
        Line::from(vec![
            Span::styled(title, head),
            Span::styled("   ", theme::faint()),
            Span::styled(clip(&model, room as u16), theme::model()),
        ])
    } else {
        Line::from(vec![Span::styled(clip(title, text_w), head)])
    };
    rich(frame, target, line);
    let sep = row(area, 1, 1);
    if sep.height > 0 && sep.width > 0 {
        frame.render_widget(
            Line::styled("─".repeat(sep.width as usize), theme::faint()),
            sep,
        );
    }
}

/// 【TUI】【用量精度】接收词元数量 n 和显示宽度 width，宽屏返回带千位分隔的完整数字。
fn amount(n: u64, width: usize) -> String {
    if width < 80 {
        return tokens(n);
    }
    let mut text = n.to_string();
    for pos in (1..text.len()).rev().skip(2).step_by(3) {
        text.insert(pos, ',');
    }
    text
}

/// 【TUI】【利用率配色】按占用比例返回满度 1.0、高档 0.6、中档 0.2 等档位，未知容量返回暗色。
fn ratio_color(ratio: Option<f64>) -> Style {
    match ratio {
        None => theme::dim(),
        Some(v) if v >= 0.85 => theme::error(),
        Some(v) if v >= 0.6 => theme::warn(),
        Some(_) => theme::good(),
    }
}

/// 【TUI】【容量与缓存】用当前窗口实测值绘制容量条，估算和累计缓存单独标注，不将估算冒充实际使用量。
fn meter(frame: &mut Frame, area: Rect, v: &Inspector) {
    let lang = v.lang;
    let r = &v.report;
    let used = if r.used > 0 { r.used } else { r.estimate };
    let prefix = if r.used > 0 {
        t(lang, "已用", "Used")
    } else {
        t(lang, "估算", "Est.")
    };
    let ratio = (r.capacity > 0).then(|| used as f64 / r.capacity as f64);
    let color = ratio_color(ratio);
    let width = area.width.saturating_sub(2) as usize;
    let used_text = amount(used, width);
    let mut line = vec![
        Span::styled(prefix, theme::dim()),
        Span::styled(" ", theme::dim()),
    ];
    // 1. 已用与总量加粗，比例按告警档位着色，窄屏退化为紧凑词元
    match ratio {
        Some(p) => {
            line.push(Span::styled(used_text, theme::model()));
            line.push(Span::styled(" / ", theme::dim()));
            line.push(Span::styled(amount(r.capacity, width), theme::model()));
            line.push(Span::styled("   ", theme::faint()));
            line.push(Span::styled(
                format!("{:.1}%", p * 100.0),
                color.add_modifier(Modifier::BOLD),
            ));
        }
        None => {
            let fallback = if prefix.width()
                + 1
                + used_text.width()
                + 3
                + t(lang, "上限未知", "Unknown limit").width()
                > width
            {
                format!("{} / ?", tokens(used))
            } else {
                format!("{used_text}   {}", t(lang, "上限未知", "Unknown limit"))
            };
            line.push(Span::styled(fallback, theme::text()));
        }
    }
    let mut tail_w: usize = line.iter().map(|s| s.width()).sum();
    if ratio.is_some() {
        let free = format!(
            "   {} {}",
            t(lang, "剩余", "Free"),
            amount(r.capacity.saturating_sub(used), width)
        );
        if tail_w + free.width() <= width {
            line.push(Span::styled(free, theme::dim()));
            tail_w += line.last().map_or(0, |s| s.width());
        }
        let denom = r.cached.saturating_add(r.input);
        if denom > 0 {
            let cache = format!(
                "   {} {:.1}%",
                t(lang, "累计缓存命中", "Cache hit"),
                100.0 * r.cached as f64 / denom as f64
            );
            if tail_w + cache.width() <= width {
                line.push(Span::styled("   ", theme::faint()));
                line.push(Span::styled(
                    t(lang, "累计缓存命中", "Cache hit").to_string(),
                    theme::dim(),
                ));
                line.push(Span::styled(
                    format!(" {:.1}%", 100.0 * r.cached as f64 / denom as f64),
                    theme::accent(),
                ));
            }
        }
    }
    rich(frame, row(area, 2, 1), Line::from(line));
    // 2. 容量条仅反映当前用量，累计缓存比例单独显示
    let track = row(area, 3, 1);
    let w = track.width as usize;
    let used_cells = match ratio {
        Some(p) => (p.min(1.0) * w as f64).round() as usize,
        None => 0,
    };
    let mut segs = vec![Span::styled("━".repeat(used_cells), color)];
    if used_cells < w {
        segs.push(Span::styled("─".repeat(w - used_cells), theme::faint()));
    }
    rich(frame, track, Line::from(segs));
    if let Some(notice) = v.notice {
        text(frame, row(area, 4, 1), notice, theme::good());
        return;
    }
    let mut caption = format!(
        "{}  ·  {} {} tokens",
        v.source,
        t(lang, "可见内容估算", "Estimated visible content"),
        amount(r.estimate, width)
    );
    if caption.width() > width {
        caption = format!(
            "{} · {} {}",
            v.source,
            t(lang, "估算", "Est."),
            tokens(r.estimate)
        );
        if caption.width() > width {
            caption = v.source.into();
        }
    }
    text(frame, row(area, 4, 1), &caption, theme::dim());
}

/// 【TUI】【分类导航】接收 frame、区域 area 与状态 v，显示各分类的估算量和相对占比，无返回值。
fn categories(frame: &mut Frame, area: Rect, v: &mut Inspector) {
    let lang = v.lang;
    v.layout.categories = area;
    let head = row(area, 0, 1);
    text(
        frame,
        head,
        t(lang, "分类", "Categories"),
        theme::side_title(),
    );
    let right = row(area, 0, 1);
    if right.width > 7 {
        text(
            frame,
            Rect::new(right.right() - 7, right.y, 7, 1),
            " tokens",
            theme::dim(),
        );
    }
    let label_width = (0..8)
        .map(|i| v.category_label(i).width())
        .max()
        .unwrap_or(0)
        + 5;
    let count = area.height.saturating_sub(1) as usize;
    let first = (v.category + 1).saturating_sub(count);
    for (y, i) in (first..8).take(count).enumerate() {
        let r = row(area, y as u16 + 1, 1);
        if r.height == 0 {
            break;
        }
        let sum = if i == 0 {
            v.report.estimate
        } else {
            v.report.sums[i - 1]
        };
        let value = if sum == 0 {
            "—".to_string()
        } else {
            tokens(sum)
        };
        let ratio = sum as f64 / v.report.estimate.max(1) as f64;
        let percent = if sum == 0 {
            String::new()
        } else if i == 0 {
            "100%".to_string()
        } else if ratio < 0.01 {
            "<1%".to_string()
        } else {
            format!("{:.0}%", ratio.min(1.0) * 100.0)
        };
        let active = v.category == i;
        let action = Action::Category(i);
        let picked = (active && v.page == Page::Categories) || v.hover == Some(action);
        let label_style = if picked {
            theme::picked_bar()
        } else if active {
            theme::accent_bold()
        } else if sum == 0 {
            theme::faint()
        } else {
            theme::text()
        };
        // 1. 分类和数字占用固定列，条形图按剩余列数逐格取整
        let marker = if active { "›" } else { " " };
        let label = format!("{marker} {i}  {}", v.category_label(i));
        let label = clip(&label, r.width.saturating_sub(11));
        let space = usize::from(r.width).saturating_sub(11);
        let bars = space.saturating_sub(label_width + 1);
        let gap = space.saturating_sub(bars + label.width());
        let used = (ratio * bars as f64).round().min(bars as f64) as usize;
        let number = if picked || active {
            label_style
        } else {
            theme::dim()
        };
        let bar = if picked { label_style } else { theme::accent() };
        let track = if picked { label_style } else { theme::faint() };
        let mut spans = vec![
            Span::styled(label, label_style),
            Span::styled(" ".repeat(gap), label_style),
        ];
        if bars >= 3 && i > 0 && sum > 0 {
            spans.push(Span::styled("━".repeat(used), bar));
            spans.push(Span::styled("─".repeat(bars - used), track));
        } else {
            spans.push(Span::styled(" ".repeat(bars), label_style));
        }
        spans.push(Span::styled(format!(" {percent:>4}"), number));
        spans.push(Span::styled(format!("{value:>6}"), label_style));
        rich(frame, r, Line::from(spans));
        v.layout.targets.push((r, action));
    }
}

/// 【TUI】【明细列表】按可见高度保持选中行可见，结合分类、标题和估算量绘制可点击行。
fn entries(frame: &mut Frame, area: Rect, v: &mut Inspector) {
    let lang = v.lang;
    let size = area.height.saturating_sub(1) as usize;
    v.layout.page = size;
    v.offset = v
        .offset
        .min(v.selected)
        .max((v.selected + 1).saturating_sub(size))
        .min(v.matches.len().saturating_sub(size));
    let head = row(area, 0, 1);
    let right = format!(
        "{} {}",
        if v.query.is_empty() && !v.searching {
            t(lang, "按用量", "By usage")
        } else {
            t(lang, "匹配", "Matches")
        },
        v.matches.len()
    );
    if v.query.is_empty() && !v.searching {
        let room = head.width as usize;
        let rw = right.width() as u16;
        let label = v.category_label(v.category);
        if room > right.width() + 2 {
            text(
                frame,
                Rect::new(head.x, head.y, room as u16 - rw - 2, 1),
                label,
                theme::side_title(),
            );
            text(
                frame,
                Rect::new(head.right() - rw, head.y, rw, 1),
                &right,
                theme::dim(),
            );
        } else {
            text(
                frame,
                head,
                &format!("{label} {right}"),
                theme::side_title(),
            );
        }
    } else {
        let q = format!(
            "/ {}{}   ·  {}",
            v.query,
            if v.searching { "_" } else { "" },
            v.matches.len()
        );
        text(frame, head, &q, theme::side_title());
    }
    if v.matches.is_empty() {
        let msg = if !v.query.is_empty() {
            t(lang, "没有匹配内容", "No matches")
        } else {
            t(lang, "没有可查看的记录", "No data available")
        };
        text(frame, row(area, 1, 1), msg, theme::dim());
    }
    // 1. 【TUI】【滚动条】列表超过可见行数时在右缘登记轨道并预留一列间距
    let bar = Rect::new(area.right().saturating_sub(1), area.y + 1, 1, size as u16);
    let has_bar = area.width >= 12 && v.matches.len() > size && size > 0;
    if has_bar {
        v.layout.content_bar = bar;
    }
    for (y, &idx) in v.matches.iter().skip(v.offset).take(size).enumerate() {
        let item = &v.report.items[idx];
        let mut r = row(area, y as u16 + 1, 1);
        if has_bar {
            r.width = r.width.saturating_sub(1);
        }
        if r.height == 0 {
            break;
        }
        let action = Action::Entry(v.offset + y);
        let active =
            (v.page == Page::Entries && v.selected == v.offset + y) || v.hover == Some(action);
        let n = tokens(item.tokens);
        let value_w = 5usize;
        let mut label = if v.category == 0
            && r.width >= 46
            && !item.title.starts_with(item.category.label(lang))
        {
            format!("{}  {}", item.category.label(lang), item.title)
        } else {
            item.title.clone()
        };
        let badge = item.category.label(lang);
        let full = r.width as usize;
        label = clip(&label, full.saturating_sub(value_w + 4) as u16);
        let gap = full.saturating_sub(label.width() + value_w + 3);
        if active {
            frame.buffer_mut().set_style(r, theme::picked_bar());
            let line = format!("› {label}{} {n:>value_w$}", " ".repeat(gap));
            text(frame, r, &line, theme::picked_bar());
        } else if v.category == 0 && r.width >= 46 && inner_badge(&label, badge) {
            // 3. 全部列表给分类徽标单独着强调色，标题保持正文色
            let rest = format!(
                "{}{} {n:>value_w$}",
                &label[badge.len() + 2..],
                " ".repeat(gap)
            );
            rich(
                frame,
                r,
                Line::from(vec![
                    Span::styled("  ", theme::text()),
                    Span::styled(badge.to_string(), theme::accent()),
                    Span::styled("  ", theme::text()),
                    Span::styled(rest, theme::text()),
                ]),
            );
        } else {
            let line = format!("  {label}{} {n:>value_w$}", " ".repeat(gap));
            text(frame, r, &line, theme::text());
        }
        v.layout.targets.push((r, action));
    }
    if has_bar {
        super::pulse_line::draw_scrollbar_styled(
            frame,
            bar,
            v.matches.len(),
            size,
            v.offset,
            v.dragging_bar,
        );
    }
}

/// 【TUI】【徽标判断】检查 label 是否以分类徽标 badge 起头，返回是否带徽标前缀。
fn inner_badge(label: &str, badge: &str) -> bool {
    label
        .strip_prefix(badge)
        .is_some_and(|rest| rest.starts_with("  "))
}

/// 【TUI】【明细正文】将 v 的当前内容在 area 内排版，按行滚动，标题保留位置与页码。
fn detail(frame: &mut Frame, area: Rect, v: &mut Inspector) {
    let Some(index) = v.current() else {
        return;
    };
    let item = &v.report.items[index];
    let d = &mut v.detail;
    let h = area.height - 1;
    let base_w = area.width.saturating_sub(4);
    d.prepare(item, v.raw, base_w, h);
    // 1. 【TUI】【滚动条】正文超出当前页可见高度时缩窄一列并登记滚动条轨道
    let has_bar = area.width >= 12 && d.max_scroll() > 0;
    let w = if has_bar {
        base_w.saturating_sub(1)
    } else {
        base_w
    };
    let bar = Rect::new(area.right().saturating_sub(1), area.y + 1, 1, h);
    if has_bar {
        d.prepare(item, v.raw, w, h);
        v.layout.content_bar = bar;
    }
    let pos = if d.pages > 1 {
        format!("{}/{} · ", d.page + 1, d.pages)
    } else {
        String::new()
    };
    let tail = format!(" · {}", t(v.lang, "词元", "tok"));
    let counted = format!(" · {} tokens", amount(item.tokens, area.width as usize));
    let tail = if counted.width() <= 24 { counted } else { tail };
    let head = format!(
        "{pos}{}/{}",
        d.offset.saturating_add(1),
        d.lines.len().max(1)
    );
    let title_bar = row(area, 0, 1);
    let head_line = format!("{head}{tail}");
    text(frame, title_bar, &head_line, theme::side_title());
    // 1. 标题行右侧保留当前条目标题，空间不足时先裁剪标题
    let used = head_line.width();
    if title_bar.width as usize > used + 6 {
        let room = title_bar.width as usize - used - 3;
        let t_rect = Rect::new(title_bar.x + used as u16 + 3, title_bar.y, room as u16, 1);
        text(frame, t_rect, &item.title, theme::dim());
    }
    for (i, line) in d.lines.iter().skip(d.offset).take(h as usize).enumerate() {
        let r = row(area, i as u16 + 1, 1);
        if r.height == 0 {
            break;
        }
        frame.render_widget(line, r);
    }
    if has_bar {
        super::pulse_line::draw_scrollbar_styled(
            frame,
            bar,
            d.lines.len(),
            h as usize,
            d.offset,
            v.dragging_bar,
        );
    }
    v.layout.page = h as usize;
}

/// 【TUI】【底栏】绘制当前页面可用的快捷键和按钮，空间不足时省略低优先级项。
fn footer(frame: &mut Frame, area: Rect, v: &mut Inspector) {
    let lang = v.lang;
    let r = row(area, area.height.saturating_sub(1), 1);
    if r.height == 0 {
        return;
    }
    let mut actions = Vec::new();
    let hint = match v.page {
        Page::Categories => t(lang, "↑↓ 选择  Enter 查看", "↑↓ Select  Enter Open"),
        Page::Entries => t(lang, "↑↓ 选择  Enter 详情", "↑↓ Select  Enter Detail"),
        Page::Detail => t(lang, "↑↓ 滚动", "↑↓ Scroll"),
    };
    if v.searching {
        text(
            frame,
            r,
            t(lang, "Enter 确认   Esc 清除", "Enter Apply   Esc Clear"),
            theme::accent(),
        );
        return;
    }
    if v.page == Page::Detail {
        actions.push((Action::Copy, t(lang, "c 复制原文", "c Copy")));
        if v.current().is_some_and(|i| v.report.items[i].markdown)
            && v.detail.pages == 1
            && v.layout.content.width >= 30
        {
            actions.push((
                Action::Raw,
                if v.raw {
                    t(lang, "v 排版", "v Preview")
                } else {
                    t(lang, "v 原文", "v Raw")
                },
            ));
        }
        if v.detail.pages > 1 || v.detail.lines.len() > v.layout.page {
            actions.push((Action::Prev, t(lang, "上页", "Prev")));
            actions.push((Action::Next, t(lang, "下页", "Next")));
        }
    } else {
        actions.push((Action::Search, t(lang, "/ 搜索", "/ Search")));
        actions.push((Action::Refresh, t(lang, "r 刷新", "r Refresh")));
    }
    if v.owner.child.is_none() {
        actions.push((Action::Status, t(lang, "s 会话状态", "s Status")));
    }
    let mut x = r.x;
    for (action, label) in actions {
        let width = label.width() as u16;
        if x + width > r.right() {
            break;
        }
        let hot = v.hover == Some(action) || v.pressed == Some(action);
        // 2. 底栏按键高亮动作字样，说明文字降低强调层级
        let key_end = label.find(' ').unwrap_or(0);
        let rect = Rect::new(x, r.y, width, 1);
        if hot {
            frame.buffer_mut().set_style(rect, theme::picked_bar());
            text(frame, rect, label, theme::picked_bar());
        } else {
            let (key, rest) = label.split_at(key_end);
            rich(
                frame,
                rect,
                Line::from(vec![
                    Span::styled(key, theme::accent_bold()),
                    Span::styled(rest, theme::dim()),
                ]),
            );
        }
        v.layout.targets.push((rect, action));
        x += width + 3;
    }
    // 2. 间隔充足时在右侧补全操作提示，空间不足时仅保留快捷键按钮
    let rest = r.right().saturating_sub(x);
    if rest >= hint.width() as u16 + 2 {
        let hint_w = hint.width() as u16;
        text(
            frame,
            Rect::new(r.right() - hint_w, r.y, hint_w, 1),
            hint,
            theme::faint(),
        );
    }
}

/// 【TUI】【上下文入口】将 v 绘制到终端 frame 并更新鼠标区域，无返回值。
pub(crate) fn draw(frame: &mut Frame, v: &mut Inspector) {
    let area = frame.area();
    frame.render_widget(Clear, area);
    v.layout = Layout::default();
    if area.width < 28 || area.height < 9 {
        text(
            frame,
            area,
            t(v.lang, "窗口过小 · Esc 返回", "Too small · Esc"),
            theme::dim(),
        );
        return;
    }
    header(frame, area, v);
    meter(frame, area, v);
    let mut body = Rect::new(area.x, area.y + 6, area.width, area.height - 7);
    if trend::should_show(v, area) {
        let trend_r = Rect::new(body.x, body.y, body.width, trend::HEIGHT);
        trend::draw(frame, trend_r, v);
        body.y += trend::HEIGHT + 1;
        body.height = body.height.saturating_sub(trend::HEIGHT + 1);
    }
    let wide = body.width >= 88 && body.height >= 10;
    v.layout.wide = wide;
    let mut content = body;
    if wide {
        let width = (body.width / 3).clamp(34, 42);
        categories(frame, Rect::new(body.x, body.y, width, body.height), v);
        content.x += width + 1;
        content.width -= width + 1;
        for y in body.y..body.bottom() {
            text(
                frame,
                Rect::new(body.x + width + 1, y, 1, 1),
                "│",
                theme::faint(),
            );
        }
        content.x += 1;
        content.width = content.width.saturating_sub(1);
    } else if v.page == Page::Categories {
        categories(frame, body, v);
        footer(frame, area, v);
        return;
    }
    v.layout.content = content;
    if v.page == Page::Detail {
        detail(frame, content, v);
    } else {
        entries(frame, content, v);
    }
    footer(frame, area, v);
}
