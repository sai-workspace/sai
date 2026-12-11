//! 【TUI ACP 配置】【表单渲染】绘制配置字段、命令预览与操作状态，保持聚焦输入框可见

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::app::acp_config_modal::{AcpConfigFocus, AcpConfigModalState};
use crate::i18n::{UiLang, is_en, t};
use crate::input::InputEditor;
use crate::{linebreak, theme};

use super::overlay_hits::AcpConfigHits;

/// 【TUI ACP 配置】【绘制编辑表单】根据可用高度选择字段窗口，保证当前焦点完整可见
///
/// 参数:
/// - `frame`: 当前终端渲染帧
/// - `rect`: 表单可用区域
/// - `modal`: 配置草稿与焦点
/// - `hits`: 写入可见字段及操作按钮热区
/// - `lang`: 界面语言
///
/// 返回:
/// - 当前输入框光标坐标；没有可编辑焦点时返回 `None`
pub(super) fn draw_editor_form(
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

    // 2. 根据焦点选择完整的两行字段，避免窄终端截断启动命令或环境变量
    let fields = [
        (
            AcpConfigFocus::IdField,
            if modal.adding_custom {
                t(
                    lang,
                    "后端 ID (如 kimi / my-acp):",
                    "Backend ID (e.g. kimi / my-acp):",
                )
            } else {
                t(lang, "后端 ID (只读):", "Backend ID (read-only):")
            },
            &modal.id_input,
            !modal.adding_custom,
            t(lang, "输入英文短标识", "Enter short ASCII ID"),
        ),
        (
            AcpConfigFocus::LabelField,
            t(lang, "显示名称 (可选):", "Display Label (optional):"),
            &modal.label_input,
            false,
            t(lang, "留空自动使用预设或 ID", "Optional display label"),
        ),
        (
            AcpConfigFocus::EntryField,
            t(
                lang,
                "ACP 入口命令 (可执行程序名或完整路径):",
                "ACP Entry Command (binary name or path):",
            ),
            &modal.entry_input,
            false,
            t(
                lang,
                "例如 agy / npx / /path/to/acp",
                "e.g. agy / npx / /path/to/acp",
            ),
        ),
        (
            AcpConfigFocus::LaunchField,
            t(
                lang,
                "ACP 启动命令 (子命令或启动参数):",
                "ACP Launch Command (subcommand/args):",
            ),
            &modal.launch_input,
            false,
            t(
                lang,
                "例如 acp / -y @agentclientprotocol/codex-acp",
                "e.g. acp / -y @agentclientprotocol/codex-acp",
            ),
        ),
        (
            AcpConfigFocus::EnvField,
            t(
                lang,
                "环境变量 (可选，KEY=VALUE 用 ; 分隔):",
                "Environment Variables (KEY=VALUE; ...):",
            ),
            &modal.env_input,
            false,
            t(
                lang,
                "例如 HTTP_PROXY=http://127.0.0.1:7890",
                "e.g. HTTP_PROXY=http://127.0.0.1:7890",
            ),
        ),
    ];
    let action_rows = 1 + u16::from(modal.status_note.is_some());
    let visible_count =
        usize::from(rect.height.saturating_sub(1 + action_rows) / 2).clamp(1, fields.len());
    let focused_idx = fields
        .iter()
        .position(|(kind, ..)| *kind == modal.focused)
        .unwrap_or(2);
    let start = (focused_idx + 1)
        .saturating_sub(visible_count)
        .min(fields.len().saturating_sub(visible_count));
    let mode_title = if modal.adding_custom {
        t(lang, "新增自定义 ACP 后端", "Add Custom ACP Backend")
    } else {
        t(
            lang,
            "编辑 ACP 入口与启动命令",
            "Edit ACP Entry & Launch Commands",
        )
    };
    let title = if modal.focused == AcpConfigFocus::BackendList {
        t(
            lang,
            "Enter/→ 编辑 · Tab 切换字段",
            "Enter/→ Edit · Tab Fields",
        )
        .to_string()
    } else if visible_count < fields.len() {
        if is_en(lang) {
            format!(
                "Fields {}-{} / {} · Tab",
                start + 1,
                start + visible_count,
                fields.len()
            )
        } else {
            format!(
                "字段 {}-{} / {} · Tab 切换",
                start + 1,
                start + visible_count,
                fields.len()
            )
        }
    } else {
        mode_title.to_string()
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            linebreak::clip(&title, w),
            theme::accent_bold(),
        )),
        Rect::new(x, y, w, 1),
    );
    y += 1;

    for &(kind, label, editor, readonly, placeholder) in
        fields.iter().skip(start).take(visible_count)
    {
        let c = draw_single_input_row(
            frame,
            Rect::new(x, y, w, 2),
            label,
            editor,
            modal.focused == kind && !readonly,
            readonly,
            placeholder,
            kind,
            hits,
        );
        cursor = cursor.or(c);
        y += 2;
    }

    // 3. 实时组合预览与可执行状态
    if y + action_rows < rect.bottom() {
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

/// 【TUI ACP 配置】【绘制输入行】绘制字段标签与文本，并登记对应输入热区
///
/// 参数:
/// - `frame`、`rect`: 渲染帧与两行字段区域
/// - `label`、`placeholder`: 标签与空值提示
/// - `editor`: 字段文本与光标状态
/// - `focused`、`readonly`: 聚焦状态与只读标记
/// - `focus_kind`、`hits`: 字段标识与热区输出
///
/// 返回:
/// - 聚焦且可编辑时返回输入光标坐标，否则返回 `None`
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
    let (clipped, col_offset) = if focused && !readonly && !raw.is_empty() {
        input_viewport(editor, inner_w)
    } else {
        (linebreak::clip(shown, inner_w), 0)
    };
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
        Some((box_rect.x + 2 + col_offset, box_rect.y))
    } else {
        None
    }
}

/// 【TUI ACP 配置】【输入水平滚动】按字素宽度移动单行窗口，保持光标和相邻文本可见
///
/// 参数:
/// - `editor`: 当前文本与光标状态
/// - `width`: 输入框可用文本列数
///
/// 返回:
/// - `(可见文本, 窗口内光标列)`
fn input_viewport(editor: &InputEditor, width: u16) -> (String, u16) {
    let text = crate::sanitize::sanitize_inline(editor.text());
    let before = crate::sanitize::sanitize_inline(editor.text_before_cursor());
    let mut cursor_col = before.width();
    let max_col = usize::from(width.saturating_sub(1));
    let mut start = 0;

    // 1. 按完整字素向右移动窗口起点，为光标保留至少一列
    for (idx, grapheme) in text.grapheme_indices(true) {
        if cursor_col <= max_col {
            break;
        }
        cursor_col = cursor_col.saturating_sub(grapheme.width());
        start = idx + grapheme.len();
    }

    // 2. 仅截取可用宽度内的原始文本，避免省略号遮挡光标所在字符
    let mut used = 0;
    let visible = text[start..]
        .graphemes(true)
        .take_while(|grapheme| {
            used += grapheme.width();
            used <= usize::from(width)
        })
        .collect();
    (visible, cursor_col.min(max_col) as u16)
}

/// 【TUI ACP 配置】【绘制操作状态】绘制设为默认、重置或删除按钮及保存结果
///
/// 参数:
/// - `frame`、`rect`: 渲染帧与表单边界
/// - `x`、`y`、`w`: 按钮起始坐标与可用宽度
/// - `modal`: 当前配置状态
/// - `hits`: 操作按钮热区输出
/// - `lang`: 界面语言
///
/// 返回:
/// - 无返回值，更新渲染帧和操作热区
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
        } else if modal.can_edit_form()
            && !crate::acp::is_builtin_preset_id(&modal.current_backend_id())
        {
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
