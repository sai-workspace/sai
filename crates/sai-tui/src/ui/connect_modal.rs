//! 【供应商接入】【弹窗布局】统一边框、焦点、可见行与鼠标坐标，绘制供应商列表和探测状态。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::{ConnectModalState, ConnectRow, ConnectStep};
use crate::i18n::{UiLang, t};
use crate::{linebreak, theme};

use super::HoverTarget;
use super::connect_modal_catalog::draw_catalog_overlay;
use super::connect_modal_form::draw_edit_form;
use super::connect_modal_models::draw_select_models;
use super::overlay_hits::{ConnectModalHits, OverlayFooterAction, build_right_hint_line};

pub(super) type View = (ConnectModalHits, Option<(u16, u16)>);

/// 【供应商接入】【绘制弹窗】按 modal 阶段在 full 内绘制，使用 hover 和 lang 返回热区及输入光标。
pub fn draw(
    frame: &mut Frame,
    full: Rect,
    modal: &ConnectModalState,
    hover: &HoverTarget,
    lang: UiLang,
) -> View {
    if let Some(panel) = &modal.request_panel {
        return super::connect_modal_request::draw(
            frame,
            full,
            panel,
            matches!(modal.step, ConnectStep::ChoosePreset { .. }),
            hover,
            lang,
        );
    }
    match &modal.step {
        ConnectStep::ChoosePreset { .. } => draw_presets(frame, full, modal, hover, lang),
        ConnectStep::CatalogOverlay(overlay) => {
            draw_catalog_overlay(frame, full, overlay, hover, lang)
        }
        ConnectStep::EditForm(form) => draw_edit_form(frame, full, form, hover, lang),
        ConnectStep::SelectModels { .. } => draw_select_models(frame, full, modal, hover, lang),
        ConnectStep::Fetching {
            form,
            started_at,
            status_text,
            ..
        } => {
            let (inner, hits) = panel(
                frame,
                full,
                1,
                &form.provider_name,
                hover,
                &[(
                    t(lang, "Esc 取消", "Esc Cancel"),
                    Some(OverlayFooterAction::Close),
                )],
            );
            let mut spans = Vec::new();
            if inner.width >= 32 {
                spans = super::motion::probe_spans(super::motion::elapsed_ms(started_at.elapsed()));
                spans.push(Span::raw("  "));
            }
            spans.push(Span::raw(status_text));
            frame.render_widget(Paragraph::new(Line::from(spans)).centered(), inner);
            (hits, None)
        }
    }
}

/// 【供应商接入】【统一边框】按正文行数、标题和边框快捷键在 full 内居中绘制，返回正文矩形与动作热区。
pub(super) fn panel(
    frame: &mut Frame,
    full: Rect,
    rows: usize,
    title: &str,
    hover: &HoverTarget,
    hints: &[(&str, Option<OverlayFooterAction>)],
) -> (Rect, ConnectModalHits) {
    let w = full.width.min(80);
    let h = full.height.min(rows as u16 + 2);
    let popup = Rect::new(
        full.x + (full.width - w) / 2,
        full.y + (full.height - h) / 2,
        w,
        h,
    );
    let (hint, footer_actions) =
        build_right_hint_line(popup, popup.bottom().saturating_sub(1), hints, hover);
    let p = theme::palette();
    let title = linebreak::clip(title, w.saturating_sub(4));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(Line::styled(format!(" {title} "), theme::accent_bold()))
        .title_bottom(hint)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(popup);
    frame.render_widget(super::ClearOverlay, popup);
    frame.render_widget(block, popup);
    (
        inner,
        ConnectModalHits {
            popup,
            footer_actions,
            ..Default::default()
        },
    )
}

/// 【供应商接入】【搜索框】在 area 首行绘制查询或占位，扣除占用高度并返回编辑态光标。
pub(super) fn search(
    frame: &mut Frame,
    area: &mut Rect,
    query: &str,
    editing: bool,
    placeholder: &str,
) -> Option<(u16, u16)> {
    if area.width < 4 || area.height < 2 {
        return None;
    }
    let room = area.width.saturating_sub(4);
    let text = tail_clip(query, room as usize);
    let cursor = editing.then_some((area.x + 3 + text.width() as u16, area.y));
    let value = if query.is_empty() {
        Span::styled(linebreak::clip(placeholder, room), theme::faint())
    } else {
        Span::styled(text, theme::text())
    };
    let line = Line::from(vec![Span::styled(" / ", theme::accent()), value]);
    frame.render_widget(
        Paragraph::new(line),
        Rect::new(area.x, area.y, area.width, 1),
    );
    area.y += 1;
    area.height -= 1;
    cursor
}

/// 【供应商接入】【列表视口】将过滤后的行号交给 render，返回的布尔值决定是否注册对应行热区。
pub(super) fn list(
    frame: &mut Frame,
    area: Rect,
    hits: &mut ConnectModalHits,
    selected: usize,
    total: usize,
    lang: UiLang,
    render: impl Fn(usize, bool) -> (Line<'static>, bool),
) {
    if area.is_empty() {
        return;
    }
    if total == 0 {
        frame.render_widget(
            Paragraph::new(Line::styled(
                t(lang, "  无匹配项", "  No matches"),
                theme::dim(),
            )),
            area,
        );
        return;
    }
    let height = usize::from(area.height);
    let selected = selected.min(total - 1);
    let start = super::overlay::centered_start(selected, total, height);
    for (offset, index) in (start..total).take(height).enumerate() {
        let rect = Rect::new(area.x, area.y + offset as u16, area.width, 1);
        let (line, selectable) = render(index, selected == index);
        frame.render_widget(Paragraph::new(line), rect);
        if selectable {
            hits.list_items.push((rect, index));
        }
    }
}

/// 【供应商接入】【选中行】按 focused 为整行应用主题焦点样式，返回补齐至 width 的文本行。
pub(super) fn highlighted(mut line: Line<'static>, focused: bool, width: u16) -> Line<'static> {
    if focused {
        line.push_span(" ".repeat(usize::from(width).saturating_sub(line.width())));
        // 【供应商接入】【焦点配色】各文本片段的前景色优先于行样式，逐段覆盖以免文字与底色相同
        let picked = theme::picked_bar();
        for span in &mut line.spans {
            span.style = span.style.patch(picked);
        }
    }
    line
}

/// 【供应商接入】【供应商行】按宽度裁剪名称，保留必要状态和当前焦点，返回单行文本。
pub(super) fn provider_line(name: &str, status: &str, focused: bool, width: u16) -> Line<'static> {
    let room = usize::from(width).saturating_sub(4);
    let status = if room >= status.width() + 8 {
        status
    } else {
        ""
    };
    let name = linebreak::clip(name, room.saturating_sub(status.width() + 1) as u16);
    let pad = " ".repeat(room.saturating_sub(name.width() + status.width()));
    let line = Line::from(vec![
        Span::styled(if focused { " ▸ " } else { "   " }, theme::accent()),
        Span::styled(name, theme::text()),
        Span::raw(pad),
        Span::styled(status.to_owned(), theme::good()),
    ]);
    highlighted(line, focused, width)
}

/// 【供应商接入】【预设列表】在 full 内按 modal 的筛选状态绘制供应商、分组和删除确认，返回热区与光标。
fn draw_presets(
    frame: &mut Frame,
    full: Rect,
    modal: &ConnectModalState,
    hover: &HoverTarget,
    lang: UiLang,
) -> View {
    let ConnectStep::ChoosePreset {
        rows,
        selected,
        filter,
        filtering,
        confirm_delete,
        local_probing,
    } = &modal.step
    else {
        unreachable!()
    };
    let indices = modal.filtered_preset_row_indices();
    let title = if *local_probing {
        t(lang, "接入模型供应商…", "Connect Provider…")
    } else {
        t(lang, "接入模型供应商", "Connect Provider")
    };
    let saved = indices
        .get(*selected)
        .is_some_and(|&i| matches!(&rows[i], ConnectRow::Provider(p) if p.is_existing));
    let hints: &[(&str, Option<OverlayFooterAction>)] = if confirm_delete.is_some() {
        &[
            (
                t(lang, "Y/Enter 删除", "Y/Enter Delete"),
                Some(OverlayFooterAction::Confirm),
            ),
            (" · ", None),
            (
                t(lang, "Esc 取消", "Esc Cancel"),
                Some(OverlayFooterAction::Close),
            ),
        ]
    } else {
        &[
            (
                if saved && !filtering {
                    t(lang, "R 测试 · D 删除 · ", "R Test · D Delete · ")
                } else {
                    ""
                },
                None,
            ),
            (t(lang, "Tab 浏览 · ", "Tab Next · "), None),
            (t(lang, "Shift+↑↓ 分组 · ", "Shift+↑↓ Group · "), None),
            if saved && !filtering {
                (
                    t(lang, "F4 请求 · ", "F4 Request · "),
                    Some(OverlayFooterAction::EditRequest),
                )
            } else {
                ("", None)
            },
            (
                if *filtering {
                    t(lang, "Enter 完成", "Enter Done")
                } else {
                    t(lang, "Enter 选择", "Enter")
                },
                Some(OverlayFooterAction::Confirm),
            ),
            (" · ", None),
            ("Esc", Some(OverlayFooterAction::Close)),
        ]
    };
    let (mut inner, mut hits) = panel(
        frame,
        full,
        indices.len().clamp(1, 14) + 1,
        title,
        hover,
        hints,
    );
    // 1. 【供应商接入】【删除确认】复用搜索行并暂停列表点击，避免误切换供应商
    let cursor = if let Some(id) = confirm_delete {
        if !inner.is_empty() {
            let question = format!(" {} {id}?", t(lang, "确认删除", "Delete"));
            frame.render_widget(
                Paragraph::new(Line::styled(question, theme::error())),
                Rect::new(inner.x, inner.y, inner.width, 1),
            );
            inner.height -= 1;
            inner.y += 1;
        }
        None
    } else {
        search(
            frame,
            &mut inner,
            filter,
            *filtering,
            t(lang, "搜索供应商", "Search providers"),
        )
    };
    // 2. 【供应商接入】【绘制列表】标题只占显示行，命中索引对应筛选结果
    list(
        frame,
        inner,
        &mut hits,
        *selected,
        indices.len(),
        lang,
        |i, focused| {
            let (name, status) = match &rows[indices[i]] {
                ConnectRow::Section(section) => {
                    return (
                        Line::styled(
                            format!(" {}", section.label(lang)),
                            theme::dim().add_modifier(Modifier::BOLD),
                        ),
                        false,
                    );
                }
                ConnectRow::Provider(p) => {
                    let status = if p.is_active_provider {
                        t(lang, "当前", "Active")
                    } else if p.is_existing && !filter.trim().is_empty() {
                        t(lang, "已配置", "Saved")
                    } else if p.detected_env.is_some() {
                        t(lang, "密钥就绪", "Key ready")
                    } else {
                        ""
                    };
                    (p.label.as_str(), status)
                }
                ConnectRow::MoreCatalog => (t(lang, "更多供应商…", "More Providers…"), ""),
                ConnectRow::Custom => (t(lang, "自定义供应商…", "Custom Provider…"), ""),
            };
            (
                provider_line(name, status, focused, inner.width),
                confirm_delete.is_none(),
            )
        },
    );
    (hits, cursor)
}

/// 【供应商接入】【输入裁剪】返回 raw 在 max_width 列内可见的尾部，保留输入光标前的字符。
pub(super) fn tail_clip(raw: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if raw.width() <= max_width {
        return raw.to_owned();
    }
    let mut start = raw.len();
    let mut width = 1;
    for (offset, ch) in raw.char_indices().rev() {
        width += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
        if width > max_width {
            break;
        }
        start = offset;
    }
    format!("…{}", &raw[start..])
}
