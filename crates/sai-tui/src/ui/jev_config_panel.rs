//! 【界面层】【Jev System One 离屏配置面板】负责 `[Jev]` 标签页的左侧配置项列表渲染
//! 与右侧内联字段编辑框（单行文本/数字/密钥与多行审核策略编辑器）。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::jev_config_ui::{JevFieldEditorState, JevFieldKind, JevSettingField};
use crate::kernel::jev::JevConfig;
use crate::theme;

use super::HoverTarget;
use super::knowledge_manager::{chip_style, clip_head};
use super::overlay_hits::KnowledgeManagerAction;

/// 渲染左侧 Jev 配置项列表单行（含分组标签、字段名、覆盖标记 `*` 与右侧脱敏值徽标）。
///
/// 参数:
/// - `field`: Jev 配置项枚举
/// - `cfg`: 当前生效的 `JevConfig`
/// - `selected`: 是否为当前高亮选中行
/// - `text_w`: 列表纯文本列宽
///
/// 返回:
/// - 格式化后的单行 `Line`
pub(super) fn render_jev_list_row(
    field: JevSettingField,
    cfg: &JevConfig,
    selected: bool,
    text_w: u16,
    lang: crate::i18n::UiLang,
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
    let val_style = jev_value_style(field, cfg);

    Line::from(vec![
        Span::styled(marker, name_style),
        Span::styled(name, name_style),
        Span::raw(" ".repeat(usize::from(pad))),
        Span::styled(grp, theme::faint()),
        Span::raw(" "),
        Span::styled(val, val_style),
    ])
}

/// 渲染右侧 Jev 字段快捷操作条（开关切换 / 步进微调 / 编辑 / 重置默认值）。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `area`: 快捷操作行矩形
/// - `field`: 当前选中的 Jev 配置项
/// - `cfg`: 当前生效的 `JevConfig`
/// - `hover`: 当前悬停目标
/// - `actions`: 输出按钮点击热区
pub(super) fn draw_jev_field_action_bar(
    frame: &mut Frame,
    area: Rect,
    field: JevSettingField,
    cfg: &JevConfig,
    hover: &HoverTarget,
    actions: &mut Vec<(Rect, KnowledgeManagerAction)>,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::t;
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

    match field.kind() {
        JevFieldKind::Bool => {
            push_btn(
                t(lang, "[Space 切换开关]", "[Space Toggle]"),
                KnowledgeManagerAction::JevToggleOrEdit,
            );
        }
        JevFieldKind::Number => {
            push_btn(
                t(lang, "[← 减小]", "[← Dec]"),
                KnowledgeManagerAction::JevStep { delta: -1 },
            );
            push_btn(
                t(lang, "[→ 增大]", "[→ Inc]"),
                KnowledgeManagerAction::JevStep { delta: 1 },
            );
            push_btn(
                t(lang, "[e 精确输入]", "[e Edit Value]"),
                KnowledgeManagerAction::JevToggleOrEdit,
            );
        }
        JevFieldKind::Text | JevFieldKind::Secret | JevFieldKind::Multiline => {
            push_btn(
                t(lang, "[Enter/e 编辑]", "[Enter/e Edit]"),
                KnowledgeManagerAction::JevToggleOrEdit,
            );
        }
    }
    if field.is_customized(cfg) {
        push_btn(
            t(lang, "[0 恢复默认]", "[0 Reset]"),
            KnowledgeManagerAction::JevResetField,
        );
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// 【界面层】【绘制 Jev 字段内联编辑器】在右侧详情区渲染单行或多行输入框并精确返回硬件光标位置。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `area`: 右侧详情区矩形
/// - `ed`: 当前字段编辑状态
/// - `hover`: 当前鼠标悬停目标
/// - `actions`: 输出保存与取消按钮热区
///
/// 返回:
/// - 终端硬件光标坐标
pub(super) fn draw_jev_field_editor_pane(
    frame: &mut Frame,
    area: Rect,
    ed: &JevFieldEditorState,
    hover: &HoverTarget,
    actions: &mut Vec<(Rect, KnowledgeManagerAction)>,
    lang: crate::i18n::UiLang,
) -> Option<(u16, u16)> {
    use crate::i18n::t;
    if area.width < 16 || area.height < 7 {
        return None;
    }
    let is_multiline = ed.field.kind() == JevFieldKind::Multiline;
    let title_row = Rect::new(area.x + 1, area.y, area.width.saturating_sub(2), 1);
    let desc_row = Rect::new(area.x + 1, area.y + 1, area.width.saturating_sub(2), 2);
    let box_y = area.y + 3;
    let box_h = if is_multiline {
        area.height.saturating_sub(3).max(4)
    } else {
        3
    };
    let input_box = Rect::new(area.x + 1, box_y, area.width.saturating_sub(2), box_h);

    // 1. 顶栏标题与保存/取消按钮
    let title_text = format!(
        "{} {} ({})",
        t(lang, "编辑", "Edit"),
        ed.field.label_styled(lang),
        ed.field.json_path()
    );
    let save_lbl = if is_multiline {
        t(lang, "[保存 Ctrl+S]", "[Save Ctrl+S]")
    } else {
        t(lang, "[保存 Enter]", "[Save Enter]")
    };
    let btns = [
        (save_lbl, KnowledgeManagerAction::JevSaveEdit),
        (
            t(lang, "[取消 Esc]", "[Cancel Esc]"),
            KnowledgeManagerAction::JevCancelEdit,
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

    // 2. 字段说明（自动折行提示范围与默认值语义）
    frame.render_widget(
        Paragraph::new(Line::styled(
            ed.field.description_styled(lang),
            theme::dim(),
        ))
        .wrap(ratatui::widgets::Wrap { trim: false }),
        desc_row,
    );

    // 3. 输入框（同色系圆角细边框）
    let border_title = if is_multiline {
        t(
            lang,
            " 留空恢复内置默认策略 · Ctrl+S 保存 · Esc 取消 ",
            " Leave empty for default · Ctrl+S Save · Esc Cancel ",
        )
    } else if ed.field.kind() == JevFieldKind::Secret {
        t(
            lang,
            " 支持明文或 $TYPESAFE_API_KEY 引用 · 留空回退环境变量 · Enter 保存 ",
            " Plain key or $TYPESAFE_API_KEY · Empty uses env · Enter Save ",
        )
    } else {
        t(
            lang,
            " 输入新值（留空恢复缺省）· Enter 保存 · Esc 取消 ",
            " Enter value (empty resets default) · Enter Save · Esc Cancel ",
        )
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title(Span::styled(border_title, theme::accent()));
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
            let slice = raw.get(vl.start..vl.end).unwrap_or("");
            Line::styled(slice.to_string(), theme::text())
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

fn jev_value_style(field: JevSettingField, cfg: &JevConfig) -> Style {
    match field {
        JevSettingField::RoutingEnabled => {
            if cfg.routing.enabled {
                theme::good().add_modifier(Modifier::BOLD)
            } else {
                theme::dim()
            }
        }
        JevSettingField::AuditEnabled => {
            if cfg.audit.enabled {
                theme::good().add_modifier(Modifier::BOLD)
            } else {
                theme::dim()
            }
        }
        JevSettingField::ApiKey => {
            if cfg.connection_info().has_api_key {
                theme::good()
            } else {
                theme::warn()
            }
        }
        _ => {
            if field.is_customized(cfg) {
                theme::accent()
            } else {
                theme::dim()
            }
        }
    }
}
