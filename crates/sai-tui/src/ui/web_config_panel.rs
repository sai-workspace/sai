//! 【配置面板】【Web 列表】提供供应商统计、字段脱敏值与配色。
use super::knowledge_manager::clip_head;
use crate::app::web_config_ui::WebSettingField;
use crate::i18n::{UiLang, is_en, t};
use crate::kernel::tools::web::WebConfig;
use crate::theme;
use ratatui::style::Style;
use ratatui::text::Line;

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
    let marker = if field.is_customized(cfg) { "*" } else { "" };
    super::config_fields::row(
        field.label_styled(lang),
        field.group_label_styled(lang),
        &format!("{}{marker}", field.short_value_styled(cfg, lang)),
        web_value_style(field, cfg),
        selected,
        text_w,
    )
}

fn web_value_style(field: WebSettingField, cfg: &WebConfig) -> Style {
    if field.is_customized(cfg) {
        theme::accent()
    } else {
        theme::dim()
    }
}
