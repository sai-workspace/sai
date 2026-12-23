//! 【模型标识】【路由拆分】把会话模型选项解析为供应商、分组、模型与完整标识。

use crate::acp::ConfigOption;

/// 当前会话模型的完整身份，分段口径与 `/model` 选择器保持一致。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelIdentity {
    /// 完整模型标识（如 `relay/vendor/model`），回退时为会话模型名。
    pub full: String,
    /// 首个 `/` 前的供应商标识，缺少有效前缀时为空。
    pub provider: Option<String>,
    /// 首尾之间的渠道路径（分组），直连模型时为空。
    pub group: Option<String>,
    /// 最后一个 `/` 后的模型标识或回退模型名。
    pub model: String,
}

/// 【模型标识】【提取供应商】从会话选项 options 的完整模型标识中提取供应商，缺少有效前缀时返回空值。
pub(crate) fn active_model_provider_id(options: &[ConfigOption]) -> Option<&str> {
    let model = options
        .iter()
        .find(|c| c.id == "model" || c.category == "model")?;
    let (provider, id) = model.current_value.split_once('/')?;
    let provider = provider.trim();
    (!provider.is_empty() && !id.trim().is_empty()).then_some(provider)
}

impl ModelIdentity {
    /// 【模型标识】【解析身份】按模型选项 options 与回退名称 fallback 解析当前模型分段，返回结构化身份。
    pub(crate) fn from_options(options: &[ConfigOption], fallback: &str) -> Self {
        let current = options
            .iter()
            .find(|c| c.id == "model" || c.category == "model")
            .map(|c| c.current_value.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback.trim());
        let fallback = fallback.trim();

        // 1. 【模型标识】【完整标识】优先沿用完整模型键，空值时回退为会话模型名
        let full = if current.is_empty() {
            fallback.to_string()
        } else {
            current.to_string()
        };
        if let Some((provider, rest)) = current.split_once('/')
            && !provider.trim().is_empty()
            && !rest.trim().is_empty()
        {
            // 2. 【模型标识】【分段】首段为供应商，末段为模型，中间段保留为分组渠道
            let provider = provider.trim().to_string();
            let rest = rest.trim();
            let (group, model) = match rest.rsplit_once('/') {
                Some((group, model))
                    if !group.trim().trim_matches('/').is_empty() && !model.trim().is_empty() =>
                {
                    (
                        Some(group.trim().trim_matches('/').to_string()),
                        model.trim().to_string(),
                    )
                }
                _ => (None, rest.to_string()),
            };
            return Self {
                full,
                provider: Some(provider),
                group,
                model,
            };
        }

        // 3. 【模型标识】【无前缀回退】外部后端或裸模型名无法拆分供应商与分组
        Self {
            full,
            provider: None,
            group: None,
            model: if current.is_empty() {
                fallback.to_string()
            } else {
                current.to_string()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::ConfigChoice;

    /// 【模型标识】【测试样本】按模型值 value 创建唯一模型选项，返回配置选项列表。
    fn model_option(value: &str) -> Vec<ConfigOption> {
        vec![ConfigOption {
            id: "model".into(),
            name: "Model".into(),
            category: "model".into(),
            current_value: value.into(),
            options: vec![ConfigChoice {
                value: value.into(),
                name: "Display".into(),
                description: String::new(),
            }],
        }]
    }

    /// 【模型标识】【分段规则】无参数，验证多级、直连与裸模型名三种拆分结果，无返回值。
    #[test]
    fn parses_provider_group_and_model_segments() {
        let nested = ModelIdentity::from_options(&model_option("relay/source/model"), "");
        assert_eq!(nested.full, "relay/source/model");
        assert_eq!(nested.provider.as_deref(), Some("relay"));
        assert_eq!(nested.group.as_deref(), Some("source"));
        assert_eq!(nested.model, "model");

        let direct = ModelIdentity::from_options(&model_option("cloud/model"), "");
        assert_eq!(direct.provider.as_deref(), Some("cloud"));
        assert_eq!(direct.group, None);
        assert_eq!(direct.model, "model");

        let plain = ModelIdentity::from_options(&[], "fallback-model");
        assert_eq!(plain.full, "fallback-model");
        assert_eq!(plain.provider, None);
        assert_eq!(plain.model, "fallback-model");
        for unknown in ["", "/model", "cloud/"] {
            let side = ModelIdentity::from_options(&model_option(unknown), "");
            assert_eq!(side.provider, None);
            assert_eq!(side.group, None);
        }
    }
}
