//! ACP `elicitation/create`（含 `agy ask_question`）交互式提问表单抽屉渲染。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::ElicitationState;
use crate::theme;

use super::HoverTarget;
use super::elicitation_layout::{build_body, compute_scroll_offset};
use super::overlay_hits::ElicitationHits;
mod chrome;
use chrome::{build_drawer_title, build_footer_hints, build_tabs_line};

/// 计算提问抽屉在当前内容列宽与主栏高度下的合理外框高度（基于真实折行行数，最高可用约 75% 主栏高度）。
///
/// 参数:
/// - `state`: 活跃中的提问状态
/// - `drawer_w`: 抽屉外框列宽（含左右边框）
/// - `max_h`: 主栏最大可用高度
///
/// 返回:
/// - 抽屉边框总高度（含上下边框）
pub fn drawer_height(
    state: &ElicitationState,
    drawer_w: u16,
    max_h: u16,
    lang: crate::i18n::UiLang,
) -> u16 {
    let inner_w = drawer_w.saturating_sub(2).max(6);
    let built = build_body(state, inner_w, lang);
    let tab_rows = usize::from(state.req.fields.len() > 1);
    let body_rows = built.lines.len().saturating_add(tab_rows).max(3);
    let max_allowed = ((u32::from(max_h) * 3) / 4)
        .max(7)
        .min(u32::from(max_h.saturating_sub(4).max(5))) as u16;
    let min_h = 7u16.min(max_allowed);
    u16::try_from(body_rows)
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .clamp(min_h, max_allowed)
}

/// 在输入框区域绘制 `elicitation/create` 交互式提问/表单抽屉，并返回各页签、选项与滚动边界热区。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `area`: 抽屉外框区域
/// - `state`: 当前提问表单状态
/// - `hover`: 全局悬停目标
/// - `show_cursor`: 当前是否允许显示终端输入光标
///
/// 返回:
/// - `(抽屉鼠标热区, 可选终端硬件光标坐标)`
pub fn draw_elicitation_drawer(
    frame: &mut Frame,
    area: Rect,
    state: &ElicitationState,
    hover: &HoverTarget,
    show_cursor: bool,
    lang: crate::i18n::UiLang,
) -> (ElicitationHits, Option<(u16, u16)>) {
    let mut hits = ElicitationHits {
        area,
        ..ElicitationHits::default()
    };
    frame.render_widget(super::ClearOverlay, area);

    let field_count = state.req.fields.len();
    let title = build_drawer_title(state, area.width, lang);

    let bottom_y = area.bottom().saturating_sub(1);
    let (hint_line, footer_actions) = build_footer_hints(area, bottom_y, state, hover, lang);
    hits.footer_actions = footer_actions;

    let inner = Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    if inner.width < 6 || inner.height == 0 {
        let block = make_drawer_block(title, None, hint_line);
        frame.render_widget(block, area);
        return (hits, None);
    }

    // 1. 按内容区可用列宽做零截断软折行；若内容超出高度则预留最右 1 列给细滚动条
    let has_tabs_candidate = field_count > 1 && state.req.mode != "url" && inner.height > 1;
    let prelim_body_h = usize::from(inner.height.saturating_sub(u16::from(has_tabs_candidate)));
    let mut text_w = inner.width;
    let mut built = build_body(state, text_w, lang);
    let has_scrollbar = prelim_body_h > 0 && built.lines.len() > prelim_body_h && inner.width >= 10;
    if has_scrollbar {
        text_w = inner.width.saturating_sub(1);
        built = build_body(state, text_w, lang);
    }

    // 2. 构造固定在顶部的多题切换页签行（按实际 text_w 计算热区，与滚动条严格对齐）
    let tab_area = Rect::new(inner.x, inner.y, text_w, 1);
    let (tab_line, raw_tabs) = if has_tabs_candidate {
        build_tabs_line(state, tab_area, lang)
    } else {
        (None, Vec::new())
    };
    let has_tabs = tab_line.is_some();
    let body_top_y = inner.y.saturating_add(u16::from(has_tabs));
    let body_h = usize::from(inner.height.saturating_sub(u16::from(has_tabs)));

    // 3. 计算当前滚动偏移量（支持自动聚焦与手动滚轮/PageUp/PageDown 翻阅）
    let active = if field_count > 0 {
        state.active_field.min(field_count - 1)
    } else {
        0
    };
    let (manual_off, pinned) = if let Some(scroll) = state.review_scroll {
        (scroll, false)
    } else {
        state
            .answers
            .get(active)
            .map_or((0, true), |a| (a.scroll_offset, a.scroll_pinned_to_cursor))
    };
    let (scroll_off, max_scroll) = compute_scroll_offset(
        built.lines.len(),
        body_h,
        built.focus_start,
        built.focus_end,
        built.cursor_is_first_opt,
        manual_off,
        pinned,
    );
    hits.scroll_offset = scroll_off;
    hits.max_scroll = max_scroll;

    // 4. 绘制带溢出滚动提示的抽屉外框（窄屏宽度不足时自动省略右侧滚动提示防止覆盖左标题）
    let scroll_hint = build_scroll_hint(scroll_off, max_scroll, lang)
        .filter(|h| usize::from(area.width) >= title.width() + h.width() + 4);
    let block = make_drawer_block(title, scroll_hint, hint_line);
    frame.render_widget(block, area);

    // 5. 登记多题页签、选项与 URL 链接的精确屏幕命中矩形（支持多行折行选项任意一行点击）
    if has_tabs {
        for (tx, tw, idx) in raw_tabs {
            let tab = Rect::new(tx, inner.y, tw, 1);
            if idx == field_count {
                hits.review_tab = Some(tab);
            } else {
                hits.tabs.push((tab, idx));
            }
        }
    }
    let vis_end = scroll_off.saturating_add(body_h);
    for span in &built.options {
        let s = span.line_start.max(scroll_off);
        let e = span.line_end.min(vis_end);
        if s < e {
            let sy = body_top_y.saturating_add((s - scroll_off) as u16);
            let h = (e - s) as u16;
            let rect = Rect::new(inner.x, sy, text_w, h);
            if state.review_scroll.is_some() {
                hits.review_rows.push((rect, span.opt_idx));
            } else {
                hits.options.push((rect, span.opt_idx, span.is_other));
            }
        }
    }
    if let Some((us, ue)) = built.url_line_range {
        let s = us.max(scroll_off);
        let e = ue.min(vis_end);
        if s < e {
            let sy = body_top_y.saturating_add((s - scroll_off) as u16);
            hits.url_row = Some(Rect::new(inner.x, sy, text_w, (e - s) as u16));
        }
    }

    // 6. 渲染页签行、滚动窗口内的折行主体，以及溢出时的右侧细滚动条
    let mut rendered: Vec<Line<'static>> = Vec::with_capacity(usize::from(inner.height));
    if let Some(tline) = tab_line {
        rendered.push(tline);
    }
    rendered.extend(built.lines.into_iter().skip(scroll_off).take(body_h));
    let text_area = Rect::new(inner.x, inner.y, text_w, inner.height);
    frame.render_widget(Paragraph::new(rendered), text_area);

    if has_scrollbar && max_scroll > 0 && body_h >= 2 {
        let bar_area = Rect::new(
            inner.right().saturating_sub(1),
            body_top_y,
            1,
            body_h as u16,
        );
        draw_mini_scrollbar(frame, bar_area, body_h + max_scroll, body_h, scroll_off);
    }

    // 7. 编辑态终端光标映射至实际视口坐标并回传，供同步帧擦拭与图片叠绘后精准归位
    let mut cursor_pos = None;
    if show_cursor
        && let Some((rel_col, line_idx)) = built.cursor_pos
        && line_idx >= scroll_off
        && line_idx < vis_end
    {
        let cx = inner
            .x
            .saturating_add(rel_col)
            .min(inner.x.saturating_add(text_w).saturating_sub(1));
        let cy = body_top_y.saturating_add((line_idx - scroll_off) as u16);
        if cy >= body_top_y && cy < inner.bottom() {
            frame.set_cursor_position((cx, cy));
            cursor_pos = Some((cx, cy));
        }
    }
    (hits, cursor_pos)
}

/// 构造提问抽屉外框 Block（含顶部左侧标题、顶部右侧可选滚动提示与底部快捷键提示）。
fn make_drawer_block(
    title: String,
    scroll_hint: Option<String>,
    hint_line: Line<'static>,
) -> Block<'static> {
    let p = theme::palette();
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::faint())
        .title_top(Line::styled(title, theme::accent_bold()))
        .title_bottom(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    if let Some(sh) = scroll_hint {
        block = block.title_top(Line::styled(sh, theme::dim()).right_aligned());
    }
    block
}

/// 生成抽屉内容溢出时的顶部右侧滚动状态提示（无溢出返回 `None`）。
fn build_scroll_hint(
    scroll_off: usize,
    max_scroll: usize,
    lang: crate::i18n::UiLang,
) -> Option<String> {
    if max_scroll == 0 {
        return None;
    }
    let below = max_scroll.saturating_sub(scroll_off);
    match (crate::i18n::is_en(lang), scroll_off > 0, below > 0) {
        (false, true, true) => Some(format!(" ↑{scroll_off} · ↓{below} · 滚轮/PgUp/PgDn ")),
        (false, false, true) => Some(format!(" ↓还有 {below} 行 · 滚轮/PgDn ")),
        (false, true, false) => Some(format!(" ↑上方 {scroll_off} 行 · 滚轮/PgUp ")),
        (true, true, true) => Some(format!(" ↑{scroll_off} · ↓{below} · Wheel/PgUp/PgDn ")),
        (true, false, true) => Some(format!(" ↓{below} more · Wheel/PgDn ")),
        (true, true, false) => Some(format!(" ↑{scroll_off} above · Wheel/PgUp ")),
        (_, false, false) => None,
    }
}

/// 在提问抽屉最右列绘制 1 列细滚动条，明确呈现当前阅读进度。
fn draw_mini_scrollbar(
    frame: &mut Frame,
    area: Rect,
    total_rows: usize,
    visible_rows: usize,
    scroll: usize,
) {
    let h = usize::from(area.height);
    if h == 0 || total_rows <= visible_rows {
        return;
    }
    let max_scroll = total_rows.saturating_sub(visible_rows);
    let thumb_h = ((visible_rows * h) / total_rows).clamp(1, h);
    let track = h.saturating_sub(thumb_h);
    let thumb_top = if max_scroll == 0 {
        0
    } else {
        (scroll.min(max_scroll) * track + max_scroll / 2)
            .checked_div(max_scroll)
            .unwrap_or_default()
    };
    let buf = frame.buffer_mut();
    for dy in 0..h {
        let cell = &mut buf[(area.x, area.y + dy as u16)];
        if dy >= thumb_top && dy < thumb_top + thumb_h {
            cell.set_symbol("┃").set_style(theme::accent());
        } else {
            cell.set_symbol(" ");
        }
    }
}

#[cfg(test)]
mod tests;
