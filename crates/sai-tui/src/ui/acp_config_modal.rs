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
use crate::input::InputEditor;
use crate::linebreak;
use crate::theme;

use super::HoverTarget;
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

fn draw_editor_form(
    frame: &mut Frame,
    rect: Rect,
    modal: &AcpConfigModalState,
    hits: &mut AcpConfigHits,
    lang: UiLang,
) -> Option<(u16, u16)> {
    if rect.height < 4 || rect.width < 12 {
        return None;
    }
    let p = theme::palette();
    let x = rect.x + 1;
    let w = rect.width.saturating_sub(2);
    let mut y = rect.y;
    let mut cursor: Option<(u16, u16)> = None;

    // 1. 选中内置内核时展示只读说明与设为默认按钮
    if !modal.can_edit_form() {
        let heading = t(
            lang,
            "内置 Agent 内核 (sai-kernel)",
            "Built-in Agent Kernel (sai-kernel)",
        );
        frame.render_widget(
            Paragraph::new(Line::styled(
                linebreak::clip(heading, w),
                theme::accent_bold(),
            )),
            Rect::new(x, y, w, 1),
        );
        y += 2;
        if y < rect.bottom() {
            let desc = t(
                lang,
                "进程内原生多协议内核，无需外部 CLI 入口或启动命令。",
                "In-process multi-protocol kernel. No external entry or launch command needed.",
            );
            frame.render_widget(
                Paragraph::new(Line::styled(linebreak::clip(desc, w), theme::dim())),
                Rect::new(x, y, w, 1),
            );
            y += 2;
        }
        draw_action_buttons_and_status(frame, rect, x, y, w, modal, hits, lang);
        return None;
    }

    // 2. 外部 ACP 后端编辑表单（ID / 名称 / 入口命令 / 启动命令）
    let mode_title = if modal.adding_custom {
        t(lang, "新增自定义 ACP 后端", "Add Custom ACP Backend")
    } else {
        t(lang, "编辑 ACP 入口与启动命令", "Edit ACP Entry & Launch Commands")
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            linebreak::clip(mode_title, w),
            theme::accent_bold(),
        )),
        Rect::new(x, y, w, 1),
    );
    y += 1;

    if y + 1 < rect.bottom() {
        let id_lbl = if modal.adding_custom {
            t(lang, "后端 ID (如 kimi / my-acp):", "Backend ID (e.g. kimi / my-acp):")
        } else {
            t(lang, "后端 ID (只读):", "Backend ID (read-only):")
        };
        let c = draw_single_input_row(
            frame,
            Rect::new(x, y, w, 2),
            id_lbl,
            &modal.id_input,
            modal.focused == AcpConfigFocus::IdField && modal.adding_custom,
            !modal.adding_custom,
            t(lang, "输入英文短标识", "Enter short ASCII ID"),
            AcpConfigFocus::IdField,
            hits,
        );
        cursor = cursor.or(c);
        y += 2;
    }

    if y + 1 < rect.bottom() {
        let c = draw_single_input_row(
            frame,
            Rect::new(x, y, w, 2),
            t(lang, "显示名称 (可选):", "Display Label (optional):"),
            &modal.label_input,
            modal.focused == AcpConfigFocus::LabelField,
            false,
            t(lang, "留空自动使用预设或 ID", "Optional display label"),
            AcpConfigFocus::LabelField,
            hits,
        );
        cursor = cursor.or(c);
        y += 2;
    }

    if y + 1 < rect.bottom() {
        let c = draw_single_input_row(
            frame,
            Rect::new(x, y, w, 2),
            t(
                lang,
                "ACP 入口命令 (可执行程序名或完整路径):",
                "ACP Entry Command (binary name or path):",
            ),
            &modal.entry_input,
            modal.focused == AcpConfigFocus::EntryField,
            false,
            t(lang, "例如 agy / npx / /usr/local/bin/codex-acp", "e.g. agy / npx / /path/to/acp"),
            AcpConfigFocus::EntryField,
            hits,
        );
        cursor = cursor.or(c);
        y += 2;
    }

    if y + 1 < rect.bottom() {
        let c = draw_single_input_row(
            frame,
            Rect::new(x, y, w, 2),
            t(
                lang,
                "ACP 启动命令 (子命令或启动参数，入口留空则作完整命令):",
                "ACP Launch Command (subcommand/args, or full cmd if entry empty):",
            ),
            &modal.launch_input,
            modal.focused == AcpConfigFocus::LaunchField,
            false,
            t(lang, "例如 acp / -y @agentclientprotocol/codex-acp", "e.g. acp / -y @agentclientprotocol/codex-acp"),
            AcpConfigFocus::LaunchField,
            hits,
        );
        cursor = cursor.or(c);
        y += 2;
    }

    if y + 1 < rect.bottom() {
        let c = draw_single_input_row(
            frame,
            Rect::new(x, y, w, 2),
            t(
                lang,
                "环境变量 Env (可选，KEY=VALUE 用分号 ; 分隔):",
                "Environment Variables (optional, KEY=VALUE separated by ;):",
            ),
            &modal.env_input,
            modal.focused == AcpConfigFocus::EnvField,
            false,
            t(
                lang,
                "例如 HTTP_PROXY=http://127.0.0.1:7890; API_KEY=sk-xxx",
                "e.g. HTTP_PROXY=http://127.0.0.1:7890; API_KEY=sk-xxx",
            ),
            AcpConfigFocus::EnvField,
            hits,
        );
        cursor = cursor.or(c);
        y += 2;
    }

    // 3. 实时组合预览与可执行状态
    if y < rect.bottom() {
        let (preview, avail) = modal.live_command_preview();
        let status_tag = if preview.is_empty() {
            t(lang, "[未配置]", "[Empty]")
        } else if avail {
            t(lang, "[可用]", "[Ready]")
        } else {
            t(lang, "[未找到入口]", "[Not Found]")
        };
        let status_style = if preview.is_empty() {
            theme::dim()
        } else if avail {
            Style::new().fg(p.good).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(p.warn).add_modifier(Modifier::BOLD)
        };
        let prefix = t(lang, "实际命令: ", "Effective: ");
        let shown_cmd = if preview.is_empty() {
            t(lang, "(空)", "(empty)").to_string()
        } else {
            preview
        };
        let max_cmd_w = w.saturating_sub((prefix.width() + status_tag.width() + 1) as u16);
        let line = Line::from(vec![
            Span::styled(prefix, theme::dim()),
            Span::styled(
                linebreak::clip(&shown_cmd, max_cmd_w),
                Style::new().fg(p.text),
            ),
            Span::raw(" "),
            Span::styled(status_tag, status_style),
        ]);
        frame.render_widget(Paragraph::new(line), Rect::new(x, y, w, 1));
        y += 1;
    }

    draw_action_buttons_and_status(frame, rect, x, y, w, modal, hits, lang);
    cursor
}

#[allow(clippy::too_many_arguments)]
fn draw_single_input_row(
    frame: &mut Frame,
    rect: Rect,
    label: &str,
    editor: &InputEditor,
    focused: bool,
    readonly: bool,
    placeholder: &str,
    focus_kind: AcpConfigFocus,
    hits: &mut AcpConfigHits,
) -> Option<(u16, u16)> {
    let p = theme::palette();
    let lbl_style = if focused {
        theme::accent_bold()
    } else {
        theme::dim()
    };
    frame.render_widget(
        Paragraph::new(Line::styled(linebreak::clip(label, rect.width), lbl_style)),
        Rect::new(rect.x, rect.y, rect.width, 1),
    );

    let box_rect = Rect::new(rect.x, rect.y + 1, rect.width, 1);
    hits.field_boxes.push((box_rect, focus_kind));

    let raw = editor.text();
    let box_bg = if focused { p.row_focus_bg } else { p.surface };
    let box_fg = if readonly {
        p.dim
    } else if raw.is_empty() {
        p.dim
    } else {
        p.text
    };
    let shown = if raw.is_empty() { placeholder } else { raw };
    let inner_w = rect.width.saturating_sub(2);
    let prefix = if focused { "▸ " } else { "  " };
    let clipped = linebreak::clip(shown, inner_w);
    let pad = usize::from(inner_w).saturating_sub(clipped.width());
    let line = Line::from(vec![
        Span::styled(
            prefix,
            Style::new()
                .bg(box_bg)
                .fg(if focused { p.accent } else { p.dim }),
        ),
        Span::styled(clipped, Style::new().bg(box_bg).fg(box_fg)),
        Span::styled(" ".repeat(pad), Style::new().bg(box_bg)),
    ]);
    frame.render_widget(Paragraph::new(line), box_rect);

    if focused && !readonly {
        let (_, vis_col) = editor.cursor_visual(inner_w.max(1));
        let col_offset = vis_col.min(inner_w.saturating_sub(1));
        Some((box_rect.x + 2 + col_offset, box_rect.y))
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_action_buttons_and_status(
    frame: &mut Frame,
    rect: Rect,
    x: u16,
    mut y: u16,
    w: u16,
    modal: &AcpConfigModalState,
    hits: &mut AcpConfigHits,
    lang: UiLang,
) {
    let p = theme::palette();
    if y < rect.bottom() {
        let def_btn = t(lang, "[设为默认 Ctrl+D]", "[Set Default Ctrl+D]");
        let rst_btn = if modal.adding_custom {
            t(lang, "[取消新增 Esc]", "[Cancel Add Esc]")
        } else if modal.can_edit_form() && !crate::acp::is_builtin_preset_id(&modal.current_backend_id()) {
            t(lang, "[删除后端 Ctrl+R]", "[Delete Ctrl+R]")
        } else {
            t(lang, "[恢复默认 Ctrl+R]", "[Reset Ctrl+R]")
        };
        let def_w = (def_btn.width() as u16).min(w);
        hits.set_default_btn = Rect::new(x, y, def_w, 1);
        let rst_x = x + def_w + 2;
        if rst_x < x + w {
            let rst_w = (rst_btn.width() as u16).min((x + w).saturating_sub(rst_x));
            hits.reset_btn = Rect::new(rst_x, y, rst_w, 1);
        }
        let line = Line::from(vec![
            Span::styled(def_btn, theme::accent()),
            Span::raw("  "),
            Span::styled(rst_btn, theme::dim()),
        ]);
        frame.render_widget(Paragraph::new(line), Rect::new(x, y, w, 1));
        y += 1;
    }

    if y < rect.bottom()
        && let Some((note, is_err)) = &modal.status_note
    {
        let st = if *is_err {
            Style::new().fg(p.error)
        } else {
            Style::new().fg(p.good)
        };
        frame.render_widget(
            Paragraph::new(Line::styled(linebreak::clip(note, w), st)),
            Rect::new(x, y, w, 1),
        );
    }
}
