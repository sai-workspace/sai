//! 【供应商接入】【更多供应商】复用供应商列表和即时搜索布局。

use ratatui::Frame;
use ratatui::layout::Rect;

use crate::app::CatalogOverlayState;
use crate::i18n::{UiLang, t};
use crate::kernel::discovery::detect_env_key;

use super::connect_modal::{View, list, panel, provider_line, search};
use super::{HoverTarget, OverlayFooterAction};

/// 【供应商接入】【目录搜索】按 overlay 中的搜索词渲染候选，在 full 内返回匹配行热区与输入光标。
pub(super) fn draw_catalog_overlay(
    frame: &mut Frame,
    full: Rect,
    overlay: &CatalogOverlayState,
    hover: &HoverTarget,
    lang: UiLang,
) -> View {
    let filtered = overlay.filtered_indices();
    let title = if overlay.loading_remote {
        t(lang, "更多供应商…", "More Providers…")
    } else {
        t(lang, "更多供应商", "More Providers")
    };
    let mut hints = Vec::new();
    if !filtered.is_empty() {
        if full.width >= 44 {
            hints.push((t(lang, "Tab 浏览 · ", "Tab Browse · "), None));
        }
        hints.push((
            t(lang, "F2 隐藏", "F2 Hide"),
            Some(OverlayFooterAction::HideProvider),
        ));
        let separator = if full.width < 32 { "  " } else { " · " };
        hints.push((separator, None));
        let select = if full.width < 32 {
            "Enter"
        } else {
            t(lang, "Enter 选择", "Enter Select")
        };
        hints.push((select, Some(OverlayFooterAction::Confirm)));
        hints.push((separator, None));
    }
    hints.push(("Esc", Some(OverlayFooterAction::Close)));
    let (mut inner, mut hits) = panel(
        frame,
        full,
        filtered.len().clamp(1, 14) + 1,
        title,
        hover,
        &hints,
    );
    let cursor = search(
        frame,
        &mut inner,
        &overlay.query,
        true,
        t(lang, "搜索供应商", "Search providers"),
    );
    list(
        frame,
        inner,
        &mut hits,
        overlay.selected,
        filtered.len(),
        lang,
        |index, focused| {
            let entry = &overlay.entries[filtered[index]];
            let ready = entry
                .env_var
                .as_deref()
                .is_some_and(|key| detect_env_key(&[key]).is_some());
            let status = if ready {
                t(lang, "密钥就绪", "Key ready")
            } else {
                ""
            };
            let name = if entry.name.is_empty() {
                &entry.id
            } else {
                &entry.name
            };
            (provider_line(name, status, focused, inner.width), true)
        },
    );
    (hits, cursor)
}
