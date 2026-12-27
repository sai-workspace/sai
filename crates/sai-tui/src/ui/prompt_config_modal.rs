//! 【TUI 内置提示词配置】【模态弹窗渲染】绘制 `/prompt-config` 居中配置弹窗：
//! 1. 外部指令文件路径（`instructionFile`）输入框、快捷预设胶囊与实时磁盘解析状态；
//! 2. 可编辑的最开始内置提示词（`basePrompt`）多行编辑框（支持滚轮、外部 `$EDITOR` 与一键恢复默认）；
//! 3. 底部共享落盘提示、保存热重载与关闭动作热区。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::prompt_config_modal::{
    PromptConfigAction, PromptConfigFocus, PromptConfigModalState,
};
use crate::i18n::{UiLang, is_en, t};
use crate::linebreak;
use crate::theme;

use super::HoverTarget;
use super::overlay_hits::{OverlayFooterAction, PromptConfigHits, build_right_hint_line};
use super::pulse_line::draw_scrollbar_styled;

/// 【TUI 内置提示词配置】【绘制弹窗】渲染居中浮层并返回精确鼠标热区与硬件光标坐标。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `area`: 终端整屏矩形
/// - `modal`: 提示词配置弹窗状态
/// - `hover`: 当前鼠标悬停目标
/// - `lang`: 当前界面语言
///
/// 返回:
/// - `(PromptConfigHits, Option<(u16, u16)>)` 热区集合与当前聚焦输入框光标坐标
pub fn draw(
    frame: &mut Frame,
    area: Rect,
    modal: &PromptConfigModalState,
    hover: &HoverTarget,
    lang: UiLang,
) -> (PromptConfigHits, Option<(u16, u16)>) {
    let max_w = area.width.max(1);
    let max_h = area.height.max(1);
    let w = area
        .width
        .saturating_sub(4)
        .clamp(46.min(max_w), 96.min(max_w));
    let h = area
        .height
        .saturating_sub(4)
        .clamp(16.min(max_h), 28.min(max_h));
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    let popup = Rect::new(x, y, w, h);

    let mut hits = PromptConfigHits {
        popup,
        ..PromptConfigHits::default()
    };

    let p = theme::palette();
    frame.render_widget(super::ClearOverlay, popup);

    let title = t(
        lang,
        "内置提示词配置 (/prompt-config)",
        "Built-in Prompt Config (/prompt-config)",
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
                    "Tab 切焦点 · Ctrl+G 外部编辑 · Ctrl+R 恢复默认 · ",
                    "Tab Focus · Ctrl+G $EDITOR · Ctrl+R Default · ",
                ),
                None,
            ),
            (
                t(lang, "Ctrl+S 保存", "Ctrl+S Save"),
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

    if inner.height < 10 || inner.width < 24 {
        return (hits, None);
    }

    // 1. 顶部共享落盘与生效语义摘要条
    let customized = modal.is_base_customized();
    let base_tag = if customized {
        t(lang, "开头提示词：已自定义", "Opening: Custom")
    } else {
        t(lang, "开头提示词：内核默认", "Opening: Built-in Default")
    };
    let summary = if is_en(lang) {
        format!(" {base_tag}  ·  Shared: agent.json (TUI & Winc, KV-safe hot reload)")
    } else {
        format!(" {base_tag}  ·  共享：agent.json（TUI 与 Winc 同步，新会话直用/旧会话增量生效）")
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            linebreak::clip(&summary, inner.width),
            if customized {
                theme::accent()
            } else {
                theme::dim()
            },
        )),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );

    let pad_x = inner.x + 1;
    let body_w = inner.width.saturating_sub(2).max(12);
    let mut cur_y = inner.y + 2;

    // 2. 外部指令文件路径标签 + 快捷预设按钮行
    let file_label = t(
        lang,
        "外部指令文件路径 (instructionFile，支持 ~/ 与相对路径)",
        "Instruction File Path (instructionFile, ~/ or relative)",
    );
    draw_label_with_chips(
        frame,
        Rect::new(pad_x, cur_y, body_w, 1),
        file_label,
        modal.focused == PromptConfigFocus::InstructionFile,
        &[
            ("[AGENTS.md]", PromptConfigAction::PresetAgentsMd),
            ("[CLAUDE.md]", PromptConfigAction::PresetClaudeMd),
            (
                t(lang, "[清空]", "[Clear]"),
                PromptConfigAction::ClearInstructionFile,
            ),
        ],
        &mut hits.actions,
    );
    cur_y += 1;

    // 3. 外部指令文件路径单行输入框
    let instr_box = Rect::new(pad_x, cur_y, body_w, 3);
    hits.instruction_box = instr_box;
    let instr_cursor = draw_single_line_input(
        frame,
        instr_box,
        modal.instruction_file.text(),
        modal
            .instruction_file
            .cursor_visual(body_w.saturating_sub(2).max(1))
            .1,
        t(
            lang,
            "留空表示不加载（可填 AGENTS.md、CLAUDE.md 或任意 xxx.md）",
            "Leave blank to disable (e.g. AGENTS.md, CLAUDE.md, ~/rules.md)",
        ),
        modal.focused == PromptConfigFocus::InstructionFile,
    );
    cur_y += 3;

    // 4. 外部指令文件实时磁盘解析状态行
    let preview = modal.inspect_instruction_file();
    let (status_text, status_style) = match &preview.resolved_path {
        None => (
            t(
                lang,
                "当前未指定指令文件（默认不自动读取工作区 AGENTS.md / CLAUDE.md）",
                "Disabled (workspace AGENTS.md / CLAUDE.md are not auto-loaded)",
            )
            .to_string(),
            theme::faint(),
        ),
        Some(resolved) if preview.exists && preview.char_count > 0 => (
            if is_en(lang) {
                format!(
                    "Found: {} ({} chars)",
                    resolved.display(),
                    preview.char_count
                )
            } else {
                format!(
                    "已定位：{}（{} 字符）",
                    resolved.display(),
                    preview.char_count
                )
            },
            theme::good(),
        ),
        Some(resolved) if preview.exists => (
            if is_en(lang) {
                format!("Found empty file: {}", resolved.display())
            } else {
                format!("文件为空：{}", resolved.display())
            },
            theme::warn(),
        ),
        Some(resolved) => (
            if is_en(lang) {
                format!("File not found: {}", resolved.display())
            } else {
                format!("未找到文件：{}", resolved.display())
            },
            theme::warn(),
        ),
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            linebreak::clip(&status_text, body_w),
            status_style,
        )),
        Rect::new(pad_x, cur_y, body_w, 1),
    );
    cur_y += 2;

    // 5. 最开始内置系统提示词标签 + 快捷动作按钮（外部编辑器 / 恢复默认）
    let base_chars = modal.base_prompt.text().chars().count();
    let base_label = if is_en(lang) {
        format!("Opening Built-in System Prompt ({base_chars} chars)")
    } else {
        format!("最开始的内置系统提示词 (basePrompt · {base_chars} 字符)")
    };
    draw_label_with_chips(
        frame,
        Rect::new(pad_x, cur_y, body_w, 1),
        &base_label,
        modal.focused == PromptConfigFocus::BasePrompt,
        &[
            (
                t(lang, "[$EDITOR]", "[$EDITOR]"),
                PromptConfigAction::OpenExternalEditor,
            ),
            (
                t(lang, "[恢复默认]", "[Reset Default]"),
                PromptConfigAction::ResetBasePrompt,
            ),
        ],
        &mut hits.actions,
    );
    cur_y += 1;

    // 6. 底部保留 1 行用于保存/错误状态反馈，其余空间全部给多行提示词编辑器
    let reserve_bottom = if modal.status_note.is_some() { 1 } else { 0 };
    let base_h = inner.bottom().saturating_sub(cur_y + reserve_bottom).max(4);
    let base_box = Rect::new(pad_x, cur_y, body_w, base_h);
    hits.base_prompt_box = base_box;

    let (base_cursor, base_text_w, base_max_scroll) = draw_multiline_prompt_input(
        frame,
        base_box,
        modal,
        modal.focused == PromptConfigFocus::BasePrompt,
    );
    hits.base_text_width = base_text_w;
    hits.base_max_scroll = base_max_scroll;

    // 7. 可选底部状态反馈行
    if let Some((note, is_err)) = &modal.status_note
        && base_box.bottom() < inner.bottom()
    {
        let style = if *is_err {
            Style::new().fg(p.error)
        } else {
            Style::new().fg(p.good)
        };
        frame.render_widget(
            Paragraph::new(Line::styled(linebreak::clip(note, body_w), style)),
            Rect::new(pad_x, base_box.bottom(), body_w, 1),
        );
    }

    let cursor = match modal.focused {
        PromptConfigFocus::InstructionFile => instr_cursor,
        PromptConfigFocus::BasePrompt => base_cursor,
    };
    (hits, cursor)
}

fn draw_label_with_chips(
    frame: &mut Frame,
    area: Rect,
    label: &str,
    focused: bool,
    chips: &[(&str, PromptConfigAction)],
    actions: &mut Vec<(Rect, PromptConfigAction)>,
) {
    let chips_w: u16 = chips
        .iter()
        .map(|(lbl, _)| UnicodeWidthStr::width(*lbl) as u16 + 1)
        .sum();
    let avail_lbl = area.width.saturating_sub(chips_w + 1).max(8);
    let prefix = if focused { "▸ " } else { "  " };
    let full_lbl = format!("{prefix}{label}");
    let clipped = linebreak::clip(&full_lbl, avail_lbl);
    let clipped_w = UnicodeWidthStr::width(clipped.as_str()) as u16;

    let mut spans = vec![Span::styled(
        clipped,
        if focused {
            theme::accent_bold()
        } else {
            theme::dim()
        },
    )];

    if area.width > clipped_w + chips_w {
        let gap = area.width.saturating_sub(clipped_w + chips_w);
        spans.push(Span::raw(" ".repeat(usize::from(gap))));
        let mut bx = area.right().saturating_sub(chips_w);
        for &(lbl, act) in chips {
            let cw = UnicodeWidthStr::width(lbl) as u16;
            actions.push((Rect::new(bx, area.y, cw, 1), act));
            spans.push(Span::styled(lbl.to_string(), theme::dim()));
            spans.push(Span::raw(" "));
            bx = bx.saturating_add(cw + 1);
        }
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_single_line_input(
    frame: &mut Frame,
    area: Rect,
    text: &str,
    cursor_col: u16,
    placeholder: &str,
    focused: bool,
) -> Option<(u16, u16)> {
    let border_style = if focused {
        theme::accent()
    } else {
        theme::faint()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return None;
    }

    let line = if text.is_empty() {
        Line::styled(linebreak::clip(placeholder, inner.width), theme::faint())
    } else {
        Line::styled(linebreak::clip(text, inner.width), theme::text())
    };
    frame.render_widget(Paragraph::new(line), inner);

    if !focused {
        return None;
    }
    let cx = inner
        .x
        .saturating_add(cursor_col)
        .min(inner.right().saturating_sub(1));
    Some((cx, inner.y))
}

fn draw_multiline_prompt_input(
    frame: &mut Frame,
    area: Rect,
    modal: &PromptConfigModalState,
    focused: bool,
) -> (Option<(u16, u16)>, u16, usize) {
    let border_style = if focused {
        theme::accent()
    } else {
        theme::faint()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 4 || inner.height == 0 {
        return (None, inner.width.max(1), 0);
    }

    let text_w = inner.width.saturating_sub(1).max(1);
    let raw = modal.base_prompt.text();
    let vlines = modal.base_prompt.visual_lines(text_w);
    let (cur_row, cur_col) = modal.base_prompt.cursor_visual(text_w);
    let vis_h = usize::from(inner.height);
    let total = vlines.len();
    let max_scroll = total.saturating_sub(vis_h);

    let scroll_y = if modal.manual_scroll {
        modal.base_scroll.min(max_scroll)
    } else {
        cur_row
            .saturating_sub(vis_h.saturating_sub(1))
            .min(max_scroll)
    };

    let text_rect = Rect::new(inner.x, inner.y, text_w, inner.height);
    let rendered: Vec<Line<'static>> = vlines
        .iter()
        .skip(scroll_y)
        .take(vis_h)
        .map(|vl| {
            let slice = raw.get(vl.start..vl.end).unwrap_or("");
            Line::styled(slice.to_string(), theme::text())
        })
        .collect();
    frame.render_widget(Paragraph::new(rendered), text_rect);

    if total > vis_h {
        draw_scrollbar_styled(
            frame,
            Rect::new(inner.right().saturating_sub(1), inner.y, 1, inner.height),
            total,
            vis_h,
            scroll_y,
            false,
        );
    }

    let cursor = if focused && cur_row >= scroll_y && cur_row < scroll_y + vis_h {
        let rel_row = (cur_row - scroll_y) as u16;
        Some((
            text_rect
                .x
                .saturating_add(cur_col)
                .min(text_rect.right().saturating_sub(1)),
            text_rect
                .y
                .saturating_add(rel_row)
                .min(text_rect.bottom().saturating_sub(1)),
        ))
    } else {
        None
    };

    (cursor, text_w, max_scroll)
}
