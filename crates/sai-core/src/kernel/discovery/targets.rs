//! 【模型选择】【供应商配置】解析模型列表请求使用的供应商级连接参数。

use std::collections::HashMap;

use super::{normalize_base_url, resolve_key_for_probe};
use crate::kernel::ai::WireApi;
use crate::kernel::config::{default_env_for_provider, expand_env_scalar};
use crate::kernel::config_catalog::{builtin_catalog, default_base_url_for};
use crate::kernel::config_store::ModelsFile;

/// 仅在内存中使用的请求参数，避免在日志或缓存中暴露认证信息。
pub struct ProviderTarget {
    pub id: String,
    pub base_url: String,
    pub api: WireApi,
    pub key: String,
    pub headers: HashMap<String, String>,
}

/// 【模型选择】【解析连接】根据配置快照返回可请求的服务商，每家只访问一次模型列表。
pub fn provider_targets(config: &ModelsFile) -> HashMap<String, ProviderTarget> {
    let mut targets = HashMap::new();
    // 1. 【模型选择】【内置服务商】沿用环境变量和内置目录的默认协议
    for model in builtin_catalog().into_iter().filter(|m| m.is_configured()) {
        let key = model.resolve_api_key().unwrap_or_default();
        targets
            .entry(model.provider.clone())
            .or_insert_with(|| ProviderTarget {
                id: model.provider,
                base_url: normalize_base_url(&model.base_url),
                api: model.api,
                key,
                headers: model.headers,
            });
    }
    // 2. 【模型选择】【自定义服务商】只使用供应商级地址，避免把密钥发送至某一模型专用的地址
    for (id, entry) in &config.providers {
        targets.remove(id);
        let api = entry.api.unwrap_or_else(|| {
            if entry.models.is_empty() {
                match id.as_str() {
                    "anthropic" => return WireApi::AnthropicMessages,
                    "google" | "gemini" => return WireApi::GoogleGenerativeAi,
                    "openai" => return WireApi::OpenAiResponses,
                    _ => {}
                }
            }
            WireApi::OpenAiCompletions
        });
        let base_url = match entry.base_url.as_deref() {
            Some(url) => normalize_base_url(url),
            None if default_env_for_provider(id).is_some() => {
                normalize_base_url(&default_base_url_for(id, api))
            }
            None => continue,
        };
        let key = match entry.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
            Some(raw) => resolve_key_for_probe(raw),
            None => default_env_for_provider(id)
                .and_then(|var| std::env::var(var).ok())
                .map(|value| value.trim().to_owned())
                .unwrap_or_default(),
        };
        let headers: HashMap<_, _> = entry
            .headers
            .iter()
            .map(|(name, val)| (name.clone(), expand_env_scalar(val)))
            .collect();
        if key.is_empty()
            && headers.is_empty()
            && !base_url.contains("://127.0.0.1")
            && !base_url.contains("://localhost")
            && !base_url.contains("://[::1]")
        {
            continue;
        }
        targets.insert(
            id.clone(),
            ProviderTarget {
                id: id.clone(),
                base_url,
                api,
                key,
                headers,
            },
        );
    }
    targets
}
