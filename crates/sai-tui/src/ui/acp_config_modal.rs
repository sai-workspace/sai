//! 【TUI ACP 配置】【模态弹窗渲染】绘制共享 ACP 入口命令与启动命令配置浮层：
//! 左侧为后端列表（内置内核、5 个内置 ACP 预设、自定义后端与新增入口），
//! 右侧为 ID / 名称 / 入口命令 / 启动命令表单、实时实际命令预览与快捷操作按钮。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::acp_config_modal::{AcpConfigFocus, AcpConfigModalState, AcpListItem};
use crate::i18n::{UiLang, is_en, t};
use crate::linebreak;
use crate::theme;

use super::HoverTarget;
use super::acp_config_form::draw_editor_form;
use super::overlay_hits::{AcpConfigHits, OverlayFooterAction, build_right_hint_line};

/// 【TUI ACP 配置】【绘制配置弹窗】渲染居中浮层并返回精确鼠标热区与硬件光标坐标。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `area`: 终端整屏矩形
/// - `modal`: ACP 配置弹窗状态
/// - `hover`: 当前鼠标悬停目标
/// - `lang`: 当前界面语言
///
/// 返回:
/// - `(AcpConfigHits, Option<(u16, u16)>)` 热区集合与当前聚焦输入框光标坐标
pub fn draw(
    frame: &mut Frame,
    area: Rect,
    modal: &AcpConfigModalState,
    hover: &HoverTarget,
    lang: UiLang,
) -> (AcpConfigHits, Option<(u16, u16)>) {
    let max_w = area.width.max(1);
    let max_h = area.height.max(1);
    let w = area
        .width
        .saturating_sub(4)
        .clamp(42.min(max_w), 94.min(max_w));
    let h = area
        .height
        .saturating_sub(4)
        .clamp(14.min(max_h), 25.min(max_h));
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    let popup = Rect::new(x, y, w, h);

    let mut hits = AcpConfigHits {
        popup,
        ..AcpConfigHits::default()
    };

    let p = theme::palette();
    frame.render_widget(Clear, popup);

    let title = t(
        lang,
        "ACP 配置 · 入口命令与启动命令 (/acp config)",
        "ACP Config · Entry & Launch Commands (/acp config)",
    );
    let title_line = Line::from(vec![Span::styled(
        format!(" {} ", linebreak::clip(title, w.saturating_sub(6))),
        theme::accent_bold(),
    )]);

    let bottom_y = popup.bottom().saturating_sub(1);
    let (hint_line, footer_actions) = build_right_hint_line(
        popup,
        bottom_y,
        &[
            (
                t(
                    lang,
                    "Tab 切焦点 · Ctrl+D 设为默认 · Ctrl+R 重置 · ",
                    "Tab Focus · Ctrl+D Default · Ctrl+R Reset · ",
                ),
                None,
            ),
            (
                t(lang, "Enter/Ctrl+S 保存", "Enter/Ctrl+S Save"),
                Some(OverlayFooterAction::Confirm),
            ),
            (" · ", None),
            (
                t(lang, "Esc 关闭", "Esc Close"),
                Some(OverlayFooterAction::Close),
            ),
        ],
        hover,
    );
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

    if inner.height < 8 || inner.width < 20 {
        return (hits, None);
    }

    // 1. 顶部共享状态摘要栏（默认启动后端 + 共享文件提示）
    let def_id = modal.config.effective_default_backend();
    let header_text = if is_en(lang) {
        format!(" Default Backend: {def_id}   ·   Shared: models.json -> acp (TUI & Winc)")
    } else {
        format!(" 默认启动后端：{def_id}   ·   共享配置：models.json -> acp（TUI 与 Winc 互通）")
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            linebreak::clip(&header_text, inner.width),
            theme::dim(),
        )),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    let hrule = "─".repeat(usize::from(inner.width));
    frame.render_widget(
        Paragraph::new(Line::styled(hrule, theme::faint())),
        Rect::new(inner.x, inner.y + 1, inner.width, 1),
    );

    let content_y = inner.y + 2;
    let content_h = inner.height.saturating_sub(2);
    if content_h < 5 {
        return (hits, None);
    }

    // 2. 宽屏左右双栏（左列表 + 右表单）；极窄终端降级为表单优先视图
    let two_col = inner.width >= 54;
    let cursor = if two_col {
        let left_w = ((inner.width * 31) / 100).clamp(18, 28);
        let sep_x = inner.x + left_w;
        let right_x = sep_x + 1;
        let right_w = inner.right().saturating_sub(right_x);

        let left_rect = Rect::new(inner.x, content_y, left_w, content_h);
        let right_rect = Rect::new(right_x, content_y, right_w, content_h);
        draw_backend_list(frame, left_rect, modal, &mut hits, lang);
        for dy in 0..content_h {
            frame.render_widget(
                Paragraph::new(Line::styled("│", theme::faint())),
                Rect::new(sep_x, content_y + dy, 1, 1),
            );
        }
        draw_editor_form(frame, right_rect, modal, &mut hits, lang)
    } else {
        let list_h = (content_h / 3).clamp(3, 5);
        let left_rect = Rect::new(inner.x, content_y, inner.width, list_h);
        let right_rect = Rect::new(
            inner.x,
            content_y + list_h,
            inner.width,
            content_h.saturating_sub(list_h),
        );
        draw_backend_list(frame, left_rect, modal, &mut hits, lang);
        draw_editor_form(frame, right_rect, modal, &mut hits, lang)
    };

    (hits, cursor)
}

fn draw_backend_list(
    frame: &mut Frame,
    rect: Rect,
    modal: &AcpConfigModalState,
    hits: &mut AcpConfigHits,
    lang: UiLang,
) {
    if rect.height == 0 || rect.width < 6 {
        return;
    }
    let p = theme::palette();
    let list_focused = modal.focused == AcpConfigFocus::BackendList;
    let hdr = if list_focused {
        Line::styled(
            t(lang, " ▸ ACP 后端列表", " ▸ ACP Backends"),
            theme::accent_bold(),
        )
    } else {
        Line::styled(t(lang, "   ACP 后端列表", "   ACP Backends"), theme::dim())
    };
    frame.render_widget(Paragraph::new(hdr), Rect::new(rect.x, rect.y, rect.width, 1));

    let visible_rows = usize::from(rect.height.saturating_sub(1));
    if visible_rows == 0 {
        return;
    }
    let scroll = if modal.selected_idx >= visible_rows {
        modal.selected_idx + 1 - visible_rows
    } else {
        0
    };
    let def_id = modal.config.effective_default_backend();

    for (vi, idx) in (scroll..modal.items.len()).take(visible_rows).enumerate() {
        let row_y = rect.y + 1 + vi as u16;
        let row_rect = Rect::new(rect.x, row_y, rect.width, 1);
        hits.backend_items.push((row_rect, idx));

        let selected = idx == modal.selected_idx;
        let item = &modal.items[idx];
        let (name, badge) = match item {
            AcpListItem::Builtin => {
                let tag = if def_id == "builtin" {
                    t(lang, "[默认]", "[Def]")
                } else {
                    ""
                };
                (t(lang, "builtin (内置)", "builtin (core)").to_string(), tag)
            }
            AcpListItem::External(row) => {
                let tag = if def_id == row.id {
                    t(lang, "[默认]", "[Def]")
                } else if row.is_customized {
                    "*"
                } else {
                    ""
                };
                (row.id.clone(), tag)
            }
            AcpListItem::AddCustom => (
                t(lang, "+ 新增自定义 ACP", "+ Add Custom ACP").to_string(),
                "",
            ),
        };

        let prefix = if selected { " ▸ " } else { "   " };
        let avail_w = usize::from(rect.width)
            .saturating_sub(prefix.width() + badge.width() + usize::from(!badge.is_empty()));
        let clipped_name = linebreak::clip(&name, avail_w as u16);
        let style = if selected && list_focused {
            Style::new()
                .bg(p.row_focus_bg)
                .fg(p.text)
                .add_modifier(Modifier::BOLD)
        } else if selected {
            Style::new().bg(p.surface).fg(p.accent)
        } else if matches!(item, AcpListItem::AddCustom) {
            theme::accent()
        } else {
            Style::new().fg(p.text)
        };
        let badge_style = if badge.starts_with('[') {
            theme::accent_bold()
        } else {
            theme::dim()
        };
        let pad = usize::from(rect.width).saturating_sub(
            prefix.width() + clipped_name.width() + badge.width(),
        );
        let line = Line::from(vec![
            Span::styled(prefix, style),
            Span::styled(clipped_name, style),
            Span::styled(" ".repeat(pad), style),
            Span::styled(badge, if selected { style } else { badge_style }),
        ]);
        frame.render_widget(Paragraph::new(line), row_rect);
    }
}
