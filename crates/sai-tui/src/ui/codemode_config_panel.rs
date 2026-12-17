//! 【界面层】【Code Mode 离屏配置面板】负责 `[CodeMode]` 标签页的左侧配置列表渲染、
//! 右侧快捷操作条与单行数值内联编辑器。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::codemode_config_ui::{CodeModeFieldEditorState, CodeModeSettingField};
use crate::i18n::{UiLang, is_en, t};
use crate::kernel::tools::exposure::{ToolMode, ToolPolicyConfig};
use crate::theme;

use super::HoverTarget;
use super::knowledge_manager::{chip_style, clip_head};
use super::overlay_hits::KnowledgeManagerAction;

/// 返回顶栏 `[CodeMode]` 页签的极简双语状态徽标。
pub(super) const fn codemode_tab_badge(mode: ToolMode, lang: UiLang) -> &'static str {
    match mode {
        ToolMode::Direct => t(lang, "关", "Off"),
        ToolMode::CodeMode => t(lang, "混合", "On"),
        ToolMode::CodeModeOnly => t(lang, "纯沙箱", "Only"),
    }
}

/// 返回顶栏右侧 `[CodeMode]` 汇总统计文案。
pub(super) fn codemode_header_stats(cfg: &ToolPolicyConfig, lang: UiLang) -> String {
    let defer_s = if cfg.defer_non_core {
        t(lang, "开", "On")
    } else {
        t(lang, "关", "Off")
    };
    let yield_ms = cfg.effective_exec_yield_time_ms();
    if is_en(lang) {
        format!(
            "Mode:{} · Defer:{defer_s} · Yield:{yield_ms}ms",
            cfg.mode.as_str()
        )
    } else {
        format!(
            "模式:{} · 延迟:{defer_s} · 等待:{yield_ms}ms",
            cfg.mode.as_str()
        )
    }
}

/// 渲染左侧 `[CodeMode]` 配置列表单行（分组标签 + 字段名 + 覆盖标记 `*` + 右对齐值徽标）。
pub(super) fn render_codemode_list_row(
    field: CodeModeSettingField,
    cfg: &ToolPolicyConfig,
    selected: bool,
    text_w: u16,
    lang: UiLang,
) -> Line<'static> {
    let marker = if selected { "› " } else { "  " };
    let grp = field.group_label_styled(lang);
    let mark = if field.is_customized(cfg) { "*" } else { "" };
    let val = format!("{}{mark}", field.short_value_styled(cfg, lang));
    let val_w = UnicodeWidthStr::width(val.as_str()) as u16;
    let grp_w = UnicodeWidthStr::width(grp) as u16;
    let suffix_w = grp_w + val_w + 3;
    let avail_name = usize::from(text_w.saturating_sub(suffix_w + 2));
    let name = clip_head(field.label_styled(lang), avail_name.max(6));
    let name_w = UnicodeWidthStr::width(name.as_str()) as u16;
    let pad = text_w.saturating_sub(2 + name_w + suffix_w);

    let name_style = if selected {
        theme::accent_bold()
    } else {
        theme::text()
    };
    let val_style = codemode_value_style(field, cfg);

    Line::from(vec![
        Span::styled(marker, name_style),
        Span::styled(name, name_style),
        Span::raw(" ".repeat(usize::from(pad))),
        Span::styled(grp, theme::faint()),
        Span::raw(" "),
        Span::styled(val, val_style),
    ])
}

/// 渲染右侧 `[CodeMode]` 字段快捷操作条。
pub(super) fn draw_codemode_field_action_bar(
    frame: &mut Frame,
    area: Rect,
    field: CodeModeSettingField,
    cfg: &ToolPolicyConfig,
    hover: &HoverTarget,
    actions: &mut Vec<(Rect, KnowledgeManagerAction)>,
    lang: UiLang,
) {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cur_x = area.x;
    let mut push_btn = |label: &str, act: KnowledgeManagerAction| {
        let w = UnicodeWidthStr::width(label) as u16;
        if cur_x.saturating_add(w) > area.right() {
            return;
        }
        actions.push((Rect::new(cur_x, area.y, w, 1), act));
        spans.push(Span::styled(
            label.to_string(),
            chip_style(false, hover, act),
        ));
        spans.push(Span::raw(" "));
        cur_x = cur_x.saturating_add(w + 1);
    };

    match field {
        CodeModeSettingField::Mode => {
            push_btn(
                t(lang, "[Space 循环模式]", "[Space Cycle Mode]"),
                KnowledgeManagerAction::CodeModeToggleOrEdit,
            );
            push_btn(
                t(lang, "[← 上一模式]", "[← Prev]"),
                KnowledgeManagerAction::CodeModeStep { delta: -1 },
            );
            push_btn(
                t(lang, "[→ 下一模式]", "[→ Next]"),
                KnowledgeManagerAction::CodeModeStep { delta: 1 },
            );
        }
        CodeModeSettingField::DeferNonCore => {
            push_btn(
                t(lang, "[Space 切换开关]", "[Space Toggle]"),
                KnowledgeManagerAction::CodeModeToggleOrEdit,
            );
        }
        CodeModeSettingField::ExecYieldMs => {
            push_btn(
                t(lang, "[← 减小]", "[← Dec]"),
                KnowledgeManagerAction::CodeModeStep { delta: -1 },
            );
            push_btn(
                t(lang, "[→ 增大]", "[→ Inc]"),
                KnowledgeManagerAction::CodeModeStep { delta: 1 },
            );
            push_btn(
                t(lang, "[e 精确输入]", "[e Edit Value]"),
                KnowledgeManagerAction::CodeModeToggleOrEdit,
            );
        }
    }
    if field.is_customized(cfg) {
        push_btn(
            t(lang, "[0 恢复默认]", "[0 Reset]"),
            KnowledgeManagerAction::CodeModeResetField,
        );
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// 渲染 `[CodeMode]` 字段内联单行编辑框并返回硬件光标坐标。
pub(super) fn draw_codemode_field_editor_pane(
    frame: &mut Frame,
    area: Rect,
    ed: &CodeModeFieldEditorState,
    hover: &HoverTarget,
    actions: &mut Vec<(Rect, KnowledgeManagerAction)>,
    lang: UiLang,
) -> Option<(u16, u16)> {
    if area.width < 16 || area.height < 7 {
        return None;
    }
    let title_row = Rect::new(area.x + 1, area.y, area.width.saturating_sub(2), 1);
    let desc_row = Rect::new(area.x + 1, area.y + 1, area.width.saturating_sub(2), 2);
    let input_box = Rect::new(area.x + 1, area.y + 3, area.width.saturating_sub(2), 3);

    // 1. 顶栏标题与保存/取消按钮
    let title_text = format!(
        "{} {} ({})",
        t(lang, "编辑", "Edit"),
        ed.field.label_styled(lang),
        ed.field.json_path()
    );
    let btns = [
        (
            t(lang, "[保存 Enter]", "[Save Enter]"),
            KnowledgeManagerAction::CodeModeSaveEdit,
        ),
        (
            t(lang, "[取消 Esc]", "[Cancel Esc]"),
            KnowledgeManagerAction::CodeModeCancelEdit,
        ),
    ];
    let btns_w: u16 = btns
        .iter()
        .map(|(l, _)| UnicodeWidthStr::width(*l) as u16 + 1)
        .sum();
    let avail_title = usize::from(title_row.width.saturating_sub(btns_w + 2)).max(8);
    let clipped_title = clip_head(&title_text, avail_title);
    let clipped_w = UnicodeWidthStr::width(clipped_title.as_str()) as u16;
    let mut header_spans = vec![Span::styled(clipped_title, theme::accent_bold())];
    if title_row.width > clipped_w + btns_w + 1 {
        let gap = title_row.width.saturating_sub(clipped_w + btns_w);
        header_spans.push(Span::raw(" ".repeat(usize::from(gap))));
        let mut bx = title_row.right().saturating_sub(btns_w);
        for (lbl, act) in btns {
            let w = UnicodeWidthStr::width(lbl) as u16;
            actions.push((Rect::new(bx, title_row.y, w, 1), act));
            header_spans.push(Span::styled(lbl, chip_style(false, hover, act)));
            header_spans.push(Span::raw(" "));
            bx = bx.saturating_add(w + 1);
        }
    }
    frame.render_widget(Paragraph::new(Line::from(header_spans)), title_row);

    // 2. 字段说明
    frame.render_widget(
        Paragraph::new(Line::styled(
            ed.field.description_styled(lang),
            theme::dim(),
        ))
        .wrap(ratatui::widgets::Wrap { trim: false }),
        desc_row,
    );

    // 3. 输入框
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title(Span::styled(
            t(
                lang,
                " 输入毫秒整数（500..=300000，留空恢复 10000）· Enter 保存 · Esc 取消 ",
                " Enter ms (500..=300000, empty resets 10000) · Enter Save · Esc Cancel ",
            ),
            theme::accent(),
        ));
    let inner = block.inner(input_box);
    frame.render_widget(block, input_box);

    let w = inner.width.max(1);
    let raw = ed.input.text();
    let vlines = ed.input.visual_lines(w);
    let (cur_row, cur_col) = ed.input.cursor_visual(w);
    let vis_h = usize::from(inner.height.max(1));
    let scroll_y = cur_row.saturating_sub(vis_h.saturating_sub(1));
    let lines: Vec<Line<'static>> = vlines
        .iter()
        .skip(scroll_y)
        .take(vis_h)
        .map(|vl| {
            Line::styled(
                raw.get(vl.start..vl.end).unwrap_or("").to_string(),
                theme::text(),
            )
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);

    let rel_row = cur_row.saturating_sub(scroll_y) as u16;
    Some((
        inner
            .x
            .saturating_add(cur_col)
            .min(inner.right().saturating_sub(1)),
        inner
            .y
            .saturating_add(rel_row)
            .min(inner.bottom().saturating_sub(1)),
    ))
}

fn codemode_value_style(field: CodeModeSettingField, cfg: &ToolPolicyConfig) -> Style {
    match field {
        CodeModeSettingField::Mode => match cfg.mode {
            ToolMode::Direct => theme::dim(),
            ToolMode::CodeMode => theme::good().add_modifier(Modifier::BOLD),
            ToolMode::CodeModeOnly => theme::accent_bold(),
        },
        CodeModeSettingField::DeferNonCore => {
            if cfg.defer_non_core {
                theme::good().add_modifier(Modifier::BOLD)
            } else {
                theme::dim()
            }
        }
        CodeModeSettingField::ExecYieldMs => {
            if field.is_customized(cfg) {
                theme::accent()
            } else {
                theme::dim()
            }
        }
    }
}
