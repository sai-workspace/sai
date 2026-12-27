//! 【模型/上下文配置弹窗渲染】绘制 `/context` 单栏与内置内核切模型后的「思考等级 + 上下文窗口」双栏浮层。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::model_config::{
    CONTEXT_CUSTOM_INDEX, CONTEXT_OPTION_COUNT, ModelConfigColumn, ModelConfigModalState,
};
use crate::linebreak;
use crate::theme;

use super::HoverTarget;
use super::overlay_hits::{ModelConfigHits, OverlayFooterAction, build_right_hint_line};

/// 渲染模型/上下文配置模态浮层，返回精准鼠标热区与可选硬件光标位置（自定义输入时）。
pub fn draw(
    frame: &mut Frame,
    area: Rect,
    modal: &ModelConfigModalState,
    hover: &HoverTarget,
    lang: crate::i18n::UiLang,
) -> (ModelConfigHits, Option<(u16, u16)>) {
    use crate::i18n::t;
    let two_col = modal.has_thinking();
    let max_w = area.width.max(1);
    let max_h = area.height.max(1);
    let desired_w = if two_col { 74u16 } else { 54u16 };
    let w = area
        .width
        .saturating_sub(4)
        .clamp(34.min(max_w), desired_w.min(max_w));

    let list_rows = if two_col {
        modal.thinking_choices.len().max(CONTEXT_OPTION_COUNT)
    } else {
        CONTEXT_OPTION_COUNT
    }
    .clamp(4, 10) as u16;
    // 顶部边框(1) + 列标题(1) + 分隔线(1) + 列表(list_rows) + 分隔线(1) + 状态预览(1) + 底部边框(1)
    let desired_h = list_rows + 6;
    let h = desired_h
        .min(area.height.saturating_sub(2).max(1))
        .max(8.min(max_h))
        .min(max_h);

    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let popup = Rect::new(x, y, w, h);

    let mut hits = ModelConfigHits {
        popup,
        ..ModelConfigHits::default()
    };

    let p = theme::palette();
    frame.render_widget(super::ClearOverlay, popup);

    let title_line = Line::from(vec![Span::styled(
        format!(
            " {} ",
            linebreak::clip(&modal.title_styled(lang), w.saturating_sub(6))
        ),
        theme::accent_bold(),
    )]);
    let bottom_y = popup.bottom().saturating_sub(1);
    let (hint_line, footer_actions) = if two_col {
        build_right_hint_line(
            popup,
            bottom_y,
            &[
                (
                    t(
                        lang,
                        "←→/Tab 切列 · ↑↓ 选择 · ",
                        "←→/Tab Col · ↑↓ Select · ",
                    ),
                    None,
                ),
                (
                    t(lang, "Enter 确认", "Enter Confirm"),
                    Some(OverlayFooterAction::Confirm),
                ),
                (" · ", None),
                (
                    t(lang, "Esc 跳过", "Esc Skip"),
                    Some(OverlayFooterAction::Close),
                ),
            ],
            hover,
        )
    } else {
        build_right_hint_line(
            popup,
            bottom_y,
            &[
                (
                    t(
                        lang,
                        "↑↓ 选择 · 键入数值自定义 · ",
                        "↑↓ Select · Type custom · ",
                    ),
                    None,
                ),
                (
                    t(lang, "Enter 确认", "Enter Confirm"),
                    Some(OverlayFooterAction::Confirm),
                ),
                (" · ", None),
                (
                    t(lang, "Esc 关闭", "Esc Close"),
                    Some(OverlayFooterAction::Close),
                ),
            ],
            hover,
        )
    };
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

    if inner.height < 5 || inner.width < 12 {
        return (hits, None);
    }

    let header_y = inner.y;
    let top_sep_y = inner.y + 1;
    let status_y = inner.bottom().saturating_sub(1);
    let bot_sep_y = status_y.saturating_sub(1);
    let body_y = top_sep_y + 1;
    let body_h = bot_sep_y.saturating_sub(body_y);

    // 上下分隔横线
    let hrule = "─".repeat(usize::from(inner.width));
    frame.render_widget(
        Paragraph::new(Line::styled(hrule.clone(), theme::faint())),
        Rect::new(inner.x, top_sep_y, inner.width, 1),
    );
    frame.render_widget(
        Paragraph::new(Line::styled(hrule, theme::faint())),
        Rect::new(inner.x, bot_sep_y, inner.width, 1),
    );

    // 窄终端宽度不足 26 列时自动降级为单栏，防止左右两栏挤出右边框或光标越界
    let render_two_col = two_col && inner.width >= 26;
    let cursor_pos = if render_two_col {
        let left_w =
            ((inner.width.saturating_sub(3)) * 45 / 100).clamp(11, inner.width.saturating_sub(14));
        let sep_x = inner.x + left_w + 1;
        let right_x = sep_x + 2;
        let right_w = inner.right().saturating_sub(right_x);

        hits.thinking_col = Rect::new(inner.x, body_y, left_w, body_h);
        hits.context_col = Rect::new(right_x, body_y, right_w, body_h);

        // 列标题
        let th_focused = modal.focused == ModelConfigColumn::Thinking;
        let ctx_focused = modal.focused == ModelConfigColumn::Context;
        let left_hdr = if th_focused {
            Line::styled(
                t(lang, " ▸ 思考等级", " ▸ Reasoning Effort"),
                theme::accent_bold(),
            )
        } else {
            Line::styled(t(lang, "   思考等级", "   Reasoning Effort"), theme::dim())
        };
        let right_hdr = if ctx_focused {
            Line::styled(
                t(lang, " ▸ 上下文窗口", " ▸ Context Window"),
                theme::accent_bold(),
            )
        } else {
            Line::styled(t(lang, "   上下文窗口", "   Context Window"), theme::dim())
        };
        frame.render_widget(
            Paragraph::new(left_hdr),
            Rect::new(inner.x, header_y, left_w, 1),
        );
        frame.render_widget(
            Paragraph::new(Line::styled("│", theme::faint())),
            Rect::new(sep_x, header_y, 1, 1),
        );
        frame.render_widget(
            Paragraph::new(right_hdr),
            Rect::new(right_x, header_y, right_w, 1),
        );

        // 列间竖线
        for row_off in 0..body_h {
            frame.render_widget(
                Paragraph::new(Line::styled("│", theme::faint())),
                Rect::new(sep_x, body_y + row_off, 1, 1),
            );
        }

        // 左列：思考等级列表
        let visible = usize::from(body_h);
        let th_start = if modal.thinking_index >= visible && visible > 0 {
            modal.thinking_index + 1 - visible
        } else {
            0
        };
        for (slot, (idx, choice)) in modal
            .thinking_choices
            .iter()
            .enumerate()
            .skip(th_start)
            .take(visible)
            .enumerate()
        {
            let row_y = body_y + slot as u16;
            let row_rect = Rect::new(inner.x, row_y, left_w, 1);
            hits.thinking_items.push((row_rect, idx));
            let selected = idx == modal.thinking_index;
            let marker = if selected {
                if th_focused { " ❯ " } else { " • " }
            } else {
                "   "
            };
            let label = linebreak::clip(&choice.name, left_w.saturating_sub(4));
            let line = style_option_line(marker, &label, left_w, selected, th_focused);
            frame.render_widget(Paragraph::new(line), row_rect);
        }

        // 右列：上下文窗口列表
        draw_context_column(
            frame,
            Rect::new(right_x, body_y, right_w, body_h),
            modal,
            ctx_focused,
            lang,
            &mut hits.context_items,
        )
    } else {
        hits.context_col = Rect::new(inner.x, body_y, inner.width, body_h);
        frame.render_widget(
            Paragraph::new(Line::styled(
                t(
                    lang,
                    " ▸ 上下文窗口甜点上限（长上下文推荐 300k / 400k）",
                    " ▸ Context Window Cap (300k / 400k recommended)",
                ),
                theme::accent_bold(),
            )),
            Rect::new(inner.x, header_y, inner.width, 1),
        );
        draw_context_column(
            frame,
            Rect::new(inner.x, body_y, inner.width, body_h),
            modal,
            true,
            lang,
            &mut hits.context_items,
        )
    };

    // 底部实时预览 / 校验错误栏
    let (status_text, is_err) = modal.status_line_styled(lang);
    let status_style = if is_err { theme::error() } else { theme::dim() };
    let clipped = linebreak::clip(&status_text, inner.width.saturating_sub(2));
    frame.render_widget(
        Paragraph::new(Line::styled(format!(" {clipped}"), status_style)),
        Rect::new(inner.x, status_y, inner.width, 1),
    );

    (hits, cursor_pos)
}

fn draw_context_column(
    frame: &mut Frame,
    area: Rect,
    modal: &ModelConfigModalState,
    focused: bool,
    lang: crate::i18n::UiLang,
    out_hits: &mut Vec<(Rect, usize)>,
) -> Option<(u16, u16)> {
    let visible = usize::from(area.height);
    let sel = modal.context.index;
    let start = if sel >= visible && visible > 0 {
        sel + 1 - visible
    } else {
        0
    };
    let mut cursor_pos = None;

    for (slot, idx) in (start..CONTEXT_OPTION_COUNT).take(visible).enumerate() {
        let row_y = area.y + slot as u16;
        let row_rect = Rect::new(area.x, row_y, area.width, 1);
        out_hits.push((row_rect, idx));

        let selected = idx == sel;
        let marker = if selected {
            if focused { " ❯ " } else { " • " }
        } else {
            "   "
        };
        let raw_label = modal.context.option_label_styled(idx, lang);
        let label = linebreak::clip(&raw_label, area.width.saturating_sub(4));
        let line = style_option_line(marker, &label, area.width, selected, focused);
        frame.render_widget(Paragraph::new(line), row_rect);

        if focused && selected && modal.context.is_custom_selected() && idx == CONTEXT_CUSTOM_INDEX
        {
            let prefix_w = crate::i18n::t(lang, " ❯ 输入: ", " ❯ Input: ").width();
            let input_w = modal.context.input.width();
            let cx = area
                .x
                .saturating_add(u16::try_from(prefix_w + input_w).unwrap_or(0))
                .min(area.right().saturating_sub(1));
            cursor_pos = Some((cx, row_y));
        }
    }
    cursor_pos
}

fn style_option_line(
    marker: &str,
    label: &str,
    width: u16,
    selected: bool,
    focused: bool,
) -> Line<'static> {
    let p = theme::palette();
    let base_w = marker.width() + label.width();
    let pad = " ".repeat(usize::from(width).saturating_sub(base_w));
    if selected && focused {
        let bg = p.row_focus_bg;
        let transparent = bg == ratatui::style::Color::Reset;
        let mut text_style = Style::new().fg(p.text).bg(bg).add_modifier(Modifier::BOLD);
        if transparent {
            text_style = text_style.add_modifier(Modifier::UNDERLINED);
        }
        Line::from(vec![
            Span::styled(
                marker.to_string(),
                Style::new()
                    .fg(p.accent)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("{label}{pad}"), text_style),
        ])
    } else if selected {
        Line::from(vec![
            Span::styled(marker.to_string(), theme::accent()),
            Span::styled(
                format!("{label}{pad}"),
                theme::text().add_modifier(Modifier::BOLD),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(marker.to_string(), theme::faint()),
            Span::styled(format!("{label}{pad}"), theme::dim()),
        ])
    }
}
