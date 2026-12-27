//! 【TUI `/btw`】【旁路追问浮窗渲染】以居中圆角浮层呈现旁路问题、流式思考摘要、
//! 语法高亮 Markdown 回答、内联追问输入框、右侧滚动条与可点击底栏快捷操作。

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_segmentation::UnicodeSegmentation;

use crate::app::BtwModalState;
use crate::i18n::{UiLang, is_en, t};
use crate::linebreak;
use crate::theme;
use crate::transcript::format_short;

use super::HoverTarget;
use super::motion;
use super::overlay_hits::{BtwModalHits, OverlayFooterAction, build_right_hint_line};
use super::prompt_viewer::render_markdown_document;
use super::pulse_line::draw_scrollbar_styled;

/// 【TUI `/btw`】【绘制浮窗】渲染居中 `/btw` 旁路追问浮窗并返回点击热区、滚动边界与可选硬件光标。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `area`: 终端整屏矩形
/// - `modal`: 旁路追问状态快照
/// - `started_at`: 应用启动时刻（驱动流光等待动效）
/// - `hover`: 当前鼠标悬停目标
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - `(浮窗热区, 可选硬件光标坐标)`
pub fn draw(
    frame: &mut Frame,
    area: Rect,
    modal: &BtwModalState,
    started_at: Instant,
    hover: &HoverTarget,
    lang: UiLang,
) -> (BtwModalHits, Option<(u16, u16)>) {
    let max_w = area.width.max(1);
    let max_h = area.height.max(1);
    let w = area
        .width
        .saturating_sub(4)
        .clamp(48.min(max_w), 92.min(max_w));
    let inner_w = w.saturating_sub(4).max(16);
    let elapsed_ms = motion::elapsed_ms(started_at.elapsed());

    // 1. 排版问题、思考折叠摘要、Markdown 回答与错误提示行
    let body_lines = build_body_lines(modal, inner_w, elapsed_ms, lang);
    let input_extra: u16 = if modal.editing_input { 3 } else { 0 };
    let desired_h = (body_lines.len() as u16)
        .saturating_add(4)
        .saturating_add(input_extra);
    let max_popup_h = area.height.saturating_sub(4).max(9.min(max_h)).min(max_h);
    let h = desired_h.clamp(10.min(max_h), max_popup_h);

    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    let popup = Rect::new(x, y, w, h);

    let mut hits = BtwModalHits {
        popup,
        ..BtwModalHits::default()
    };

    let p = theme::palette();
    frame.render_widget(super::ClearOverlay, popup);

    // 2. 顶部标题与右侧状态标签
    let title_line = build_title_line(modal, elapsed_ms, lang);

    // 3. 底部可点击动作提示（追问 / 复制 / 关闭）
    let bottom_y = popup.bottom().saturating_sub(1);
    let mut segs: Vec<(&str, Option<OverlayFooterAction>)> = Vec::with_capacity(8);
    if modal.editing_input {
        segs.push((
            t(lang, "Enter 发送", "Enter Send"),
            Some(OverlayFooterAction::Confirm),
        ));
        segs.push((" · ", None));
        segs.push((
            t(lang, "Esc 关闭", "Esc Close"),
            Some(OverlayFooterAction::Close),
        ));
    } else {
        segs.push((
            t(lang, "n 追问", "n Ask"),
            Some(OverlayFooterAction::Confirm),
        ));
        if !modal.answer.trim().is_empty() {
            segs.push((" · ", None));
            segs.push((t(lang, "c 复制", "c Copy"), Some(OverlayFooterAction::Copy)));
        }
        segs.push((" · ", None));
        segs.push((
            if modal.running {
                t(lang, "Esc 中止关闭", "Esc Stop & Close")
            } else {
                t(lang, "Esc 关闭", "Esc Close")
            },
            Some(OverlayFooterAction::Close),
        ));
    }
    let (hint_line, footer_actions) = build_right_hint_line(popup, bottom_y, &segs, hover);
    hits.footer_actions = footer_actions;

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(title_line)
        .title_bottom(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.height == 0 || inner.width < 8 {
        return (hits, None);
    }

    // 4. 若处于追问输入态，底部预留 2 行绘制内联输入框并输出硬件光标
    let input_rows = if modal.editing_input && inner.height >= 4 {
        2u16
    } else {
        0u16
    };
    let content_h = inner.height.saturating_sub(input_rows);
    let content_area = Rect::new(
        inner.x.saturating_add(1),
        inner.y,
        inner.width.saturating_sub(2),
        content_h,
    );

    let total_rows = body_lines.len();
    let visible_rows = usize::from(content_area.height);
    let max_scroll = total_rows.saturating_sub(visible_rows);
    let scroll = if modal.auto_follow {
        max_scroll
    } else {
        modal.scroll.min(max_scroll)
    };
    hits.visible_rows = visible_rows;
    hits.max_scroll = max_scroll;

    let text_area = if max_scroll > 0 && content_area.width > 4 {
        Rect::new(
            content_area.x,
            content_area.y,
            content_area.width.saturating_sub(1),
            content_area.height,
        )
    } else {
        content_area
    };

    if content_area.height > 0 {
        let visible_slice: Vec<Line<'static>> = body_lines
            .into_iter()
            .skip(scroll)
            .take(visible_rows)
            .collect();
        frame.render_widget(
            Paragraph::new(visible_slice).style(Style::new().bg(p.panel_bg).fg(p.text)),
            text_area,
        );
        if max_scroll > 0 && content_area.width > 4 {
            let sb = Rect::new(
                content_area.right().saturating_sub(1),
                content_area.y,
                1,
                content_area.height,
            );
            draw_scrollbar_styled(frame, sb, scroll, total_rows, visible_rows, false);
        }
    }

    // 5. 绘制底部内联追问输入框并返回硬件光标坐标
    let mut cursor_pos = None;
    if input_rows >= 2 {
        let sep_y = inner.bottom().saturating_sub(2);
        let inp_y = inner.bottom().saturating_sub(1);
        let sep_str = "─".repeat(usize::from(inner.width));
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(sep_str, theme::faint()))),
            Rect::new(inner.x, sep_y, inner.width, 1),
        );
        let prompt_prefix = "❯ ";
        let text = modal.input.text();
        let placeholder = t(
            lang,
            "输入旁路追问（不污染主上下文），Enter 发送…",
            "Ask a quick side question (ephemeral), Enter to send…",
        );
        let inp_line = if text.is_empty() {
            Line::from(vec![
                Span::styled(prompt_prefix, theme::accent_bold()),
                Span::styled(placeholder, theme::faint()),
            ])
        } else {
            Line::from(vec![
                Span::styled(prompt_prefix, theme::accent_bold()),
                Span::styled(text.to_owned(), theme::text()),
            ])
        };
        let inp_rect = Rect::new(
            inner.x.saturating_add(1),
            inp_y,
            inner.width.saturating_sub(2),
            1,
        );
        frame.render_widget(
            Paragraph::new(inp_line).style(Style::new().bg(p.panel_bg)),
            inp_rect,
        );
        let inp_w = inp_rect.width.saturating_sub(2).max(1);
        let (_, cur_offset) = modal.input.cursor_visual(inp_w);
        let cx = inp_rect
            .x
            .saturating_add(2)
            .saturating_add(cur_offset)
            .min(inp_rect.right().saturating_sub(1));
        cursor_pos = Some((cx, inp_y));
    }

    (hits, cursor_pos)
}

/// 组装浮窗顶部标题与实时状态徽标。
fn build_title_line(modal: &BtwModalState, elapsed_ms: u64, lang: UiLang) -> Line<'static> {
    let p = theme::palette();
    let mut spans = vec![
        Span::styled(
            format!(" {} ", t(lang, "旁路追问 (/btw)", "Side Question (/btw)")),
            theme::accent_bold(),
        ),
        Span::styled("· ", theme::faint()),
    ];
    if modal.running {
        let spinner = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let frame_idx = ((elapsed_ms / 90) as usize) % spinner.len();
        spans.push(Span::styled(
            format!(
                "{} {} ",
                spinner[frame_idx],
                t(lang, "旁路生成中", "Streaming")
            ),
            Style::new().fg(p.accent),
        ));
    } else if modal.error.is_some() {
        spans.push(Span::styled(
            format!("{} ", t(lang, "异常", "Error")),
            Style::new().fg(p.error),
        ));
    } else if let Some(u) = &modal.usage {
        let tok = if u.cached_read_tokens > 0 {
            format!(
                "{} tok (cache {}) ",
                format_short(u.total_tokens),
                format_short(u.cached_read_tokens)
            )
        } else {
            format!("{} tok ", format_short(u.total_tokens))
        };
        spans.push(Span::styled(tok, theme::good()));
    } else {
        spans.push(Span::styled(
            format!("{} ", t(lang, "零污染主上下文", "Ephemeral")),
            theme::dim(),
        ));
    }
    Line::from(spans)
}

/// 构造浮窗正文全部可见行（问题摘要、可选思考、语法高亮 Markdown 回答与错误提示）。
fn build_body_lines(
    modal: &BtwModalState,
    width: u16,
    _elapsed_ms: u64,
    lang: UiLang,
) -> Vec<Line<'static>> {
    let p = theme::palette();
    let mut lines: Vec<Line<'static>> = Vec::new();
    let w = usize::from(width.max(16));

    // 1. 问题回显栏
    if !modal.question.trim().is_empty() {
        let q_wrapped = wrap_plain_text(modal.question.trim(), w.saturating_sub(4).max(12));
        for (i, seg) in q_wrapped.into_iter().enumerate() {
            let prefix = if i == 0 { "Q: " } else { "   " };
            lines.push(Line::from(vec![
                Span::styled(prefix, theme::accent_bold()),
                Span::styled(seg, Style::new().fg(p.text).add_modifier(Modifier::BOLD)),
            ]));
        }
        lines.push(Line::raw(""));
    } else if modal.editing_input {
        let hint = t(
            lang,
            "直接输入旁路问题：复用当前对话上下文与缓存前缀，绝不写入主历史，也不会打断运行中的任务。",
            "Ask a quick side question using the current conversation context without mutating history or interrupting active turns.",
        );
        for seg in wrap_plain_text(hint, w) {
            lines.push(Line::from(Span::styled(seg, theme::dim())));
        }
        return lines;
    }

    // 2. 思考过程折叠行或展开正文
    if !modal.thought.trim().is_empty() {
        let toggle_hint = if modal.show_thought {
            t(
                lang,
                "▾ 思考过程（按 t 收起）",
                "▾ Thinking (press t to collapse)",
            )
        } else {
            t(
                lang,
                "▸ 思考过程（按 t 展开）",
                "▸ Thinking (press t to expand)",
            )
        };
        lines.push(Line::from(Span::styled(toggle_hint, theme::dim())));
        if modal.show_thought {
            for raw_line in modal.thought.lines() {
                for seg in wrap_plain_text(raw_line, w.saturating_sub(2).max(12)) {
                    lines.push(Line::from(vec![
                        Span::styled("│ ", theme::faint()),
                        Span::styled(seg, theme::dim()),
                    ]));
                }
            }
        }
        lines.push(Line::raw(""));
    }

    // 3. 流式 Markdown 回答主体
    if !modal.answer.trim().is_empty() {
        let doc = render_markdown_document(&modal.answer, true, width.saturating_sub(1).max(16));
        for md_line in doc.lines {
            lines.push(Line::from(md_line.to_spans()));
        }
    } else if modal.running {
        lines.push(Line::from(Span::styled(
            t(
                lang,
                "正在基于当前会话上下文生成旁路回答…",
                "Generating ephemeral answer from current context…",
            ),
            theme::dim(),
        )));
    }

    // 4. 错误信息（若有）
    if let Some(err) = &modal.error {
        if !lines.is_empty() {
            lines.push(Line::raw(""));
        }
        for seg in wrap_plain_text(err, w.saturating_sub(2).max(12)) {
            lines.push(Line::from(Span::styled(
                seg,
                Style::new().fg(p.error).add_modifier(Modifier::BOLD),
            )));
        }
    }

    if lines.is_empty() && !is_en(lang) {
        lines.push(Line::from(Span::styled("暂无内容", theme::dim())));
    }
    lines
}

/// 按中英文混排断行规则将纯文本折行为多行字符串切片。
fn wrap_plain_text(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let max_w = width.max(4);
    for raw in text.lines() {
        let cells: Vec<&str> = raw.graphemes(true).collect();
        if cells.is_empty() {
            out.push(String::new());
            continue;
        }
        for range in linebreak::lines(&cells, max_w) {
            out.push(cells[range].concat());
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}
