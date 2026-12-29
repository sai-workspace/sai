//! 【供应商接入】【模型确认】显示勾选状态、默认模型和可用宽度内的模型信息。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::app::{ConnectModalState, ConnectStep, ProbeSuccessKind};
use crate::i18n::{UiLang, is_en, t};
use crate::kernel::discovery::DiscoveredModel;
use crate::{linebreak, theme};

use super::connect_modal::{View, highlighted, list, panel, search};
use super::{HoverTarget, OverlayFooterAction};

/// 【供应商接入】【确认模型】按 modal 的筛选、勾选与默认项绘制列表，返回热区及搜索光标。
pub(super) fn draw_select_models(
    frame: &mut Frame,
    full: Rect,
    modal: &ConnectModalState,
    hover: &HoverTarget,
    lang: UiLang,
) -> View {
    let ConnectStep::SelectModels {
        provider_id,
        models,
        default_model_id,
        selected_row,
        filter,
        filtering,
        probe_kind,
        ..
    } = &modal.step
    else {
        unreachable!()
    };
    let filtered = modal.filtered_model_indices();
    let checked = models.iter().filter(|m| m.selected).count();
    let label = match probe_kind {
        ProbeSuccessKind::SavedAnyway => t(lang, "未验证", "Untested"),
        ProbeSuccessKind::Cached {
            request_id: Some(_),
            ..
        } => t(lang, "模型 · 刷新中", "Models · Refreshing"),
        ProbeSuccessKind::Cached { .. } => {
            t(lang, "刷新失败 · 使用缓存", "Refresh failed · Cached")
        }
        _ => t(lang, "确认模型", "Models"),
    };
    let title = format!("{label} {checked}/{} · {provider_id}", models.len());
    let hints: &[(&str, Option<OverlayFooterAction>)] = if *filtering {
        &[
            (
                t(lang, "Enter 完成", "Enter Done"),
                Some(OverlayFooterAction::Confirm),
            ),
            (" · ", None),
            ("Esc", Some(OverlayFooterAction::Close)),
        ]
    } else {
        &[
            (t(lang, "A 全选 · ", "A All · "), None),
            (t(lang, "Space 勾选 · ", "Space Toggle · "), None),
            (t(lang, "D 默认 · ", "D Default · "), None),
            (
                t(lang, "F4 请求 · ", "F4 Request · "),
                Some(OverlayFooterAction::EditRequest),
            ),
            (
                if checked == 0 && !filtered.is_empty() {
                    t(lang, "Enter 保存当前", "Enter Save current")
                } else {
                    t(lang, "Enter 保存", "Enter Save")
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
        filtered.len().clamp(1, 14) + 1,
        &title,
        hover,
        hints,
    );
    let cursor = search(
        frame,
        &mut inner,
        filter,
        *filtering,
        t(lang, "搜索模型", "Search models"),
    );
    list(
        frame,
        inner,
        &mut hits,
        *selected_row,
        filtered.len(),
        lang,
        |index, focused| {
            let model = &models[filtered[index]];
            let default = model.selected && default_model_id.as_ref() == Some(&model.id);
            (model_line(model, default, focused, inner.width, lang), true)
        },
    );
    (hits, cursor)
}

/// 【供应商接入】【模型行】依据默认标记和焦点生成模型行，窄屏优先保留勾选、名称和默认标记。
fn model_line(
    model: &DiscoveredModel,
    default: bool,
    focused: bool,
    width: u16,
    lang: UiLang,
) -> Line<'static> {
    let (glyph, style) = super::elicitation_choices::choice_mark(focused, model.selected, true);
    let room = usize::from(width.saturating_sub(6));
    let tag = if !default {
        ""
    } else if room < 18 {
        " *"
    } else {
        t(lang, " [默认]", " [Default]")
    };
    let meta_width = if room >= 36 {
        (room * 2 / 5).min(24)
    } else {
        0
    };
    let name_width = room.saturating_sub(meta_width + tag.width());
    let (group, leaf) = model.id.rsplit_once('/').unwrap_or(("", &model.id));
    let name = super::overlay::model_label(group, leaf, name_width);
    let pad = " ".repeat(name_width.saturating_sub(name.width()) + 1);
    let badge = linebreak::clip(
        &model.metadata_badge_for_lang(is_en(lang)),
        meta_width as u16,
    );
    let line = Line::from(vec![
        Span::styled(if focused { " ▸ " } else { "   " }, theme::accent()),
        Span::styled(format!("{glyph} "), style),
        Span::styled(
            name,
            if model.is_non_chat {
                theme::dim()
            } else {
                theme::text()
            },
        ),
        Span::styled(tag, theme::good()),
        Span::raw(pad),
        Span::styled(badge, theme::dim()),
    ]);
    highlighted(line, focused, width)
}
