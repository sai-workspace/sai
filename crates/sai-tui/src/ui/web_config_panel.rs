//! 【界面层】【Web 网络搜索离屏配置面板】负责 `[Web]` 标签页的左侧配置列表渲染、
//! 右侧快捷操作条与单行字段内联编辑器（密钥/地址/供应商/枚举/数值）。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::web_config_ui::{WebFieldEditorState, WebFieldKind, WebSettingField};
use crate::i18n::{UiLang, is_en, t};
use crate::kernel::tools::web::WebConfig;
use crate::theme;

use super::HoverTarget;
use super::knowledge_manager::{chip_style, clip_head};
use super::overlay_hits::KnowledgeManagerAction;

/// 返回顶栏 `[Web]` 页签的极简状态徽标（当前默认搜索供应商）。
pub(super) fn web_tab_badge(cfg: &WebConfig, _lang: UiLang) -> String {
    clip_head(cfg.search_provider.trim(), 10)
}

/// 返回顶栏右侧 `[Web]` 汇总统计文案（搜索/抓取供应商与回退直连开关）。
pub(super) fn web_header_stats(cfg: &WebConfig, lang: UiLang) -> String {
    let direct = if cfg.fallback_to_direct_fetch {
        t(lang, "开", "On")
    } else {
        t(lang, "关", "Off")
    };
    if is_en(lang) {
        format!(
            "Search:{} · Fetch:{} · DirectFallback:{direct}",
            cfg.search_provider, cfg.fetch_provider
        )
    } else {
        format!(
            "搜索:{} · 抓取:{} · 直连回退:{direct}",
            cfg.search_provider, cfg.fetch_provider
        )
    }
}

/// 渲染左侧 `[Web]` 配置列表单行（分组标签 + 字段名 + 定制标记 `*` + 右对齐脱敏值）。
pub(super) fn render_web_list_row(
    field: WebSettingField,
    cfg: &WebConfig,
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
    let val_style = web_value_style(field, cfg);

    Line::from(vec![
        Span::styled(marker, name_style),
        Span::styled(name, name_style),
        Span::raw(" ".repeat(usize::from(pad))),
        Span::styled(grp, theme::faint()),
        Span::raw(" "),
        Span::styled(val, val_style),
    ])
}

fn web_value_style(field: WebSettingField, cfg: &WebConfig) -> Style {
    if field.is_customized(cfg) {
        theme::accent()
    } else {
        theme::dim()
    }
}

/// 渲染右侧 `[Web]` 字段快捷操作条（切换/步进/编辑/重置）。
pub(super) fn draw_web_field_action_bar(
    frame: &mut Frame,
    area: Rect,
    field: WebSettingField,
    cfg: &WebConfig,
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

    match field.kind() {
        WebFieldKind::Bool => {
            push_btn(
                t(lang, "[Space 切换开关]", "[Space Toggle]"),
                KnowledgeManagerAction::WebToggleOrEdit,
            );
        }
        WebFieldKind::Choice => {
            push_btn(
                t(lang, "[Space 循环切换]", "[Space Cycle]"),
                KnowledgeManagerAction::WebToggleOrEdit,
            );
            push_btn(
                t(lang, "[← 上一个]", "[← Prev]"),
                KnowledgeManagerAction::WebStep { delta: -1 },
            );
            push_btn(
                t(lang, "[→ 下一个]", "[→ Next]"),
                KnowledgeManagerAction::WebStep { delta: 1 },
            );
        }
        WebFieldKind::Number => {
            push_btn(
                t(lang, "[← 减小]", "[← Dec]"),
                KnowledgeManagerAction::WebStep { delta: -1 },
            );
            push_btn(
                t(lang, "[→ 增大]", "[→ Inc]"),
                KnowledgeManagerAction::WebStep { delta: 1 },
            );
            push_btn(
                t(lang, "[Enter/e 精确输入]", "[Enter/e Edit]"),
                KnowledgeManagerAction::WebToggleOrEdit,
            );
        }
        WebFieldKind::Text | WebFieldKind::Secret => {
            push_btn(
                t(lang, "[Enter/e 编辑]", "[Enter/e Edit]"),
                KnowledgeManagerAction::WebToggleOrEdit,
            );
        }
    }
    if field.is_customized(cfg) {
        push_btn(
            t(lang, "[0 恢复默认]", "[0 Reset]"),
            KnowledgeManagerAction::WebResetField,
        );
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// 渲染 `[Web]` 字段内联编辑框并返回硬件光标坐标。
pub(super) fn draw_web_field_editor_pane(
    frame: &mut Frame,
    area: Rect,
    ed: &WebFieldEditorState,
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
            KnowledgeManagerAction::WebSaveEdit,
        ),
        (
            t(lang, "[取消 Esc]", "[Cancel Esc]"),
            KnowledgeManagerAction::WebCancelEdit,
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

    // 3. 输入框（同色系圆角细边框）
    let border_title = match ed.field.kind() {
        WebFieldKind::Secret => t(
            lang,
            " 支持明文或 $ENV_VAR 引用 · 留空恢复默认 · Enter 保存 ",
            " Plain key or $ENV_VAR · Empty resets · Enter Save ",
        ),
        _ => t(
            lang,
            " 输入新值（留空恢复默认）· Enter 保存 · Esc 取消 ",
            " Enter value (empty resets) · Enter Save · Esc Cancel ",
        ),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title(Span::styled(border_title, theme::accent()));
    let inner = block.inner(input_box);
    frame.render_widget(block, input_box);

    // 4. 单行输入内容与硬件光标定位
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
    Some((
        inner
            .x
            .saturating_add(cur_col)
            .min(inner.right().saturating_sub(1)),
        inner
            .y
            .saturating_add(cur_row.saturating_sub(scroll_y) as u16)
            .min(inner.bottom().saturating_sub(1)),
    ))
}
