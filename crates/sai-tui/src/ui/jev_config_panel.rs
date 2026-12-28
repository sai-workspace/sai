//! 【配置面板】【Jev 列表】为 Jev 字段提供脱敏值与状态配色。
use crate::app::jev_config_ui::JevSettingField;
use crate::kernel::jev::JevConfig;
use crate::theme;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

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
    let marker = if field.is_customized(cfg) { "*" } else { "" };
    super::config_fields::row(
        field.label_styled(lang),
        field.group_label_styled(lang),
        &format!("{}{marker}", field.short_value_styled(cfg, lang)),
        jev_value_style(field, cfg),
        selected,
        text_w,
    )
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
