//! 【模型请求】【配置草稿】分别保留供应商原值与每个模型显式填写的覆盖值。

use std::collections::HashMap;

use super::ProviderFileEntry;
use crate::kernel::ai::RequestConfig;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProviderRequests {
    pub provider: RequestConfig,
    pub models: HashMap<String, RequestConfig>,
}

impl ProviderRequests {
    /// 【模型请求】【加载草稿】从供应商 entry 返回两级原始配置，未设置覆盖的模型不占用草稿项。
    pub fn from_entry(entry: &ProviderFileEntry) -> Self {
        Self {
            provider: entry.request.clone(),
            models: entry
                .models
                .iter()
                .filter(|model| model.request != RequestConfig::default())
                .map(|model| (model.id.to_ascii_lowercase(), model.request.clone()))
                .collect(),
        }
    }

    /// 【模型请求】【查询覆盖】按模型 ID 返回该模型独立设置的字段，未配置时返回空配置。
    pub fn model(&self, id: &str) -> RequestConfig {
        self.models
            .get(&id.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default()
    }

    /// 【模型请求】【探测配置】合并目标模型 id 的覆盖值并展开请求头，返回探测时使用的配置。
    pub fn effective(&self, id: &str) -> RequestConfig {
        self.provider.merged(&self.model(id)).resolved()
    }
}

/// 【模型请求】【独立保存】按 path、provider_id 和可选的 model_id 仅写入 request，返回保存结果，不改变模型列表或默认项。
pub fn save_request_config(
    path: &std::path::Path,
    provider_id: &str,
    model_id: Option<&str>,
    request: RequestConfig,
) -> anyhow::Result<()> {
    let mut update = super::ConfigUpdate::open(path)?;
    let provider = update
        .config
        .providers
        .get_mut(provider_id)
        .ok_or_else(|| anyhow::anyhow!("供应商已不存在"))?;
    let target = if let Some(id) = model_id {
        &mut provider
            .models
            .iter_mut()
            .find(|m| m.id.eq_ignore_ascii_case(id))
            .ok_or_else(|| anyhow::anyhow!("模型已不存在"))?
            .request
    } else {
        &mut provider.request
    };
    *target = request;
    update.save()
}
