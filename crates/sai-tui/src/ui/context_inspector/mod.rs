//! 【TUI】【上下文面板】宽屏并排显示分类与明细，窄屏逐层进入，命中区域与实际绘制共用坐标。

pub(crate) mod detail;

use super::format::format_compact_tokens as tokens;
use crate::app::context_inspector::{Action, Inspector, Layout, Page};
use crate::i18n::t;
use crate::{linebreak::clip, sanitize::sanitize_inline, theme};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Clear,
};
use unicode_width::UnicodeWidthStr;

/// 【TUI】【行定位】用父区域 area、行偏移 dy 和水平留白 pad 返回一行的安全边界。
fn row(area: Rect, dy: u16, pad: u16) -> Rect {
    Rect::new(
        area.x + pad,
        area.y + dy,
        area.width.saturating_sub(pad * 2),
        1,
    )
}

/// 【TUI】【文本】在 frame 的 r 内以 style 单行绘制 label，无返回值。
fn text(frame: &mut Frame, r: Rect, label: &str, style: Style) {
    frame.render_widget(Line::styled(clip(label, r.width), style), r);
}

/// 【TUI】【按钮】在 r 内绘制 label 并将对应 action 和实际热区登记到 view，无返回值。
fn button(frame: &mut Frame, view: &mut Inspector, r: Rect, label: &str, action: Action) {
    let style = if view.hover == Some(action) {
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
    if v.page != Page::Categories {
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
    let close = t(lang, "关闭 q", "Close q");
    let w = close.width() as u16;
    button(
        frame,
        v,
        Rect::new(bar.right() - w, bar.y, w, 1),
        close,
        Action::Close,
    );
    bar.width = bar.width.saturating_sub(w + 2);
    let model = sanitize_inline(&v.report.model);
    text(
        frame,
        bar,
        &format!("{}   {model}", t(lang, "上下文", "Context")),
        theme::accent_bold(),
    );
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
    let pct = used as f64 / r.capacity.max(1) as f64;
    let color = if r.capacity == 0 {
        theme::dim()
    } else if pct >= 0.85 {
        theme::error()
    } else if pct >= 0.6 {
        theme::warn()
    } else {
        theme::good()
    };
    let width = area.width.saturating_sub(2) as usize;
    let mut summary = if r.capacity == 0 {
        format!(
            "{prefix} {} tokens   {}",
            amount(used, width),
            t(lang, "上限未知", "Unknown limit")
        )
    } else {
        format!(
            "{prefix} {} / {}   {:.1}%",
            amount(used, width),
            amount(r.capacity, width),
            pct * 100.0
        )
    };
    if r.capacity > 0 {
        let free = format!(
            "   {} {}",
            t(lang, "剩余", "Free"),
            amount(r.capacity.saturating_sub(used), width)
        );
        if summary.width() + free.width() <= width {
            summary.push_str(&free);
        }
    } else if summary.width() > width {
        summary = format!("{prefix} {} / ?", tokens(used));
    }
    let denom = r.cached.saturating_add(r.input);
    if denom > 0 {
        let cache = format!(
            "   {} {:.1}%",
            t(lang, "累计缓存命中", "Cache hit"),
            100.0 * r.cached as f64 / denom as f64
        );
        if summary.width() + cache.width() <= width {
            summary.push_str(&cache);
        }
    }
    text(frame, row(area, 1, 1), &summary, theme::text());
    let track = row(area, 2, 1);
    let w = track.width as usize;
    let n = if r.capacity == 0 {
        0
    } else {
        (pct.min(1.0) * w as f64).round() as usize
    };
    frame.render_widget(
        Line::from(vec![
            Span::styled("━".repeat(n), color),
            Span::styled("─".repeat(w - n), theme::faint()),
        ]),
        track,
    );
    if let Some(notice) = v.notice {
        text(frame, row(area, 3, 1), notice, theme::good());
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
    text(frame, row(area, 3, 1), &caption, theme::dim());
}

/// 【TUI】【分类导航】接收 frame、区域 area 与状态 v，显示各分类的估算量和相对占比，无返回值。
fn categories(frame: &mut Frame, area: Rect, v: &mut Inspector) {
    v.layout.categories = area;
    let mut head = row(area, 0, 1);
    text(
        frame,
        head,
        t(v.lang, "分类", "Categories"),
        theme::side_title(),
    );
    head.x = head.right() - 7;
    head.width = 7;
    text(frame, head, " tokens", theme::dim());
    let count = area.height.saturating_sub(1) as usize;
    let first = (v.category + 1).saturating_sub(count);
    for (y, i) in (first..8).take(count).enumerate() {
        let r = row(area, y as u16 + 1, 1);
        let sum = if i == 0 {
            v.report.estimate
        } else {
            v.report.sums[i - 1]
        };
        let label = format!("{i}  {}", v.category_label(i));
        let value = if sum == 0 {
            "—".to_string()
        } else {
            tokens(sum)
        };
        // 1. 按列对齐分类占比与数值，分母仅使用可见明细的合计
        let cells = (r.width as usize).saturating_sub(25).min(14);
        let room = (r.width as usize).saturating_sub(label.width() + value.width().max(5));
        let mut buf = label;
        if room >= cells + 7 && i > 0 && sum > 0 {
            let ratio = sum as f64 / v.report.estimate.max(1) as f64;
            let percent = if ratio < 0.01 {
                "<1%".to_string()
            } else {
                format!("{:.0}%", ratio * 100.0)
            };
            let n = ((ratio * cells as f64).round() as usize).max(1).min(cells);
            buf.push_str(&" ".repeat(room - cells - 6));
            buf.push_str(&"━".repeat(n));
            buf.push_str(&"·".repeat(cells - n));
            buf.push_str(&format!(" {percent:>4} "));
        } else {
            buf.push_str(&" ".repeat(room));
        }
        buf.push_str(&format!("{value:>5}"));
        let active = v.category == i;
        let action = Action::Category(i);
        let style = if active && v.page == Page::Categories || v.hover == Some(action) {
            theme::picked_bar()
        } else if active {
            theme::accent_bold()
        } else if sum == 0 {
            theme::faint()
        } else {
            theme::text()
        };
        frame.buffer_mut().set_style(r, style);
        text(frame, r, &buf, style);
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
    let title = if v.query.is_empty() && !v.searching {
        format!(
            "{}  ·  {}   {}",
            v.category_label(v.category),
            v.matches.len(),
            t(lang, "按估算用量排序", "Largest first")
        )
    } else {
        format!(
            "/ {}{}   ·  {}",
            v.query,
            if v.searching { "_" } else { "" },
            v.matches.len()
        )
    };
    text(frame, row(area, 0, 1), &title, theme::side_title());
    if v.matches.is_empty() {
        let msg = if !v.query.is_empty() {
            t(lang, "没有匹配内容", "No matches")
        } else {
            t(lang, "没有可查看的记录", "No data available")
        };
        text(frame, row(area, 1, 1), msg, theme::dim());
    }
    for (y, &idx) in v.matches.iter().skip(v.offset).take(size).enumerate() {
        let item = &v.report.items[idx];
        let r = row(area, y as u16 + 1, 1);
        let action = Action::Entry(v.offset + y);
        let active =
            (v.page == Page::Entries && v.selected == v.offset + y) || v.hover == Some(action);
        let n = tokens(item.tokens);
        let mut label = if v.category == 0
            && r.width >= 46
            && !item.title.starts_with(item.category.label(lang))
        {
            format!("{}  {}", item.category.label(lang), item.title)
        } else {
            item.title.clone()
        };
        label = clip(&label, r.width.saturating_sub(n.width() as u16 + 3));
        let gap = (r.width as usize).saturating_sub(label.width() + n.width() + 2);
        let value = format!(
            "{}{}{}{n}",
            if active { "› " } else { "  " },
            label,
            " ".repeat(gap)
        );
        let style = if active {
            theme::picked_bar()
        } else {
            theme::text()
        };
        frame.buffer_mut().set_style(r, style);
        text(frame, r, &value, style);
        v.layout.targets.push((r, action));
    }
}

/// 【TUI】【明细正文】将 v 的当前内容在 area 内排版，按行滚动，标题保留位置与页码。
fn detail(frame: &mut Frame, area: Rect, v: &mut Inspector) {
    let Some(index) = v.current() else {
        return;
    };
    let item = &v.report.items[index];
    let d = &mut v.detail;
    let h = area.height - 1;
    let w = area.width - 2;
    d.prepare(item, v.raw, w, h);
    let pos = if d.pages > 1 {
        format!("{}/{} · ", d.page + 1, d.pages)
    } else {
        String::new()
    };
    let title = format!(
        "{pos}{}/{}  ·  {} tokens   {}",
        d.offset + 1,
        d.lines.len(),
        amount(item.tokens, area.width as usize),
        item.title
    );
    text(frame, row(area, 0, 1), &title, theme::side_title());
    for (i, line) in d.lines.iter().skip(d.offset).take(h as usize).enumerate() {
        frame.render_widget(line, row(area, i as u16 + 1, 1));
    }
    v.layout.page = h as usize;
}

/// 【TUI】【底栏】绘制当前页面可用的快捷键和按钮，空间不足时省略低优先级项。
fn footer(frame: &mut Frame, area: Rect, v: &mut Inspector) {
    let lang = v.lang;
    let r = row(area, area.height - 1, 1);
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
        button(frame, v, Rect::new(x, r.y, width, 1), label, action);
        x += width + 3;
    }
    if x + hint.width() as u16 <= r.right() {
        text(
            frame,
            Rect::new(x, r.y, r.right() - x, 1),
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
    if area.width < 28 || area.height < 8 {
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
    let body = Rect::new(area.x, area.y + 4, area.width, area.height - 5);
    let wide = body.width >= 88 && body.height >= 9;
    v.layout.wide = wide;
    let mut content = body;
    if wide {
        let width = (body.width / 3).clamp(30, 40);
        categories(frame, Rect::new(body.x, body.y, width, body.height), v);
        content.x += width + 1;
        content.width -= width + 1;
        for y in body.y..body.bottom() {
            text(
                frame,
                Rect::new(body.x + width, y, 1, 1),
                "│",
                theme::faint(),
            );
        }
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
