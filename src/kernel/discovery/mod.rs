//! 【供应商接入】【模型自动发现流水线】根据用户输入的 Base URL 与 API Key 探测目标供应商的
//! 模型列表接口，并自动叠加 `models.dev` / OpenRouter / LiteLLM 目录与启发式推断，自动填充
//! 上下文窗口、最大输出、思考变体、图片输入与单价信息。

pub mod catalog;
pub mod match_score;
pub mod response;
#[cfg(test)]
mod tests;

use std::time::Duration;

use anyhow::{Result, bail};

use crate::kernel::ai::{ModelCost, ThinkingLevel, WireApi};

use catalog::{enrich_from_public_catalogs, merge_metadata_patch};
use match_score::{
    derive_provider_id_from_url, infer_heuristic_metadata, infer_wire_api, is_non_chat_model,
};
use response::parse_models_response;

/// 用户在 `/connect` 表单中可选的协议模式（含自动识别）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProtocolChoice {
    #[default]
    Auto,
    OpenAiCompletions,
    OpenAiResponses,
    AnthropicMessages,
    GoogleGenerativeAi,
}

impl ProtocolChoice {
    /// 全部可循环切换的协议选项。
    pub const fn all() -> &'static [Self] {
        &[
            Self::Auto,
            Self::OpenAiCompletions,
            Self::OpenAiResponses,
            Self::AnthropicMessages,
            Self::GoogleGenerativeAi,
        ]
    }

    /// 返回表单展示文本。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto (自动识别)",
            Self::OpenAiCompletions => "openai-completions",
            Self::OpenAiResponses => "openai-responses",
            Self::AnthropicMessages => "anthropic-messages",
            Self::GoogleGenerativeAi => "google-generative-ai",
        }
    }

    /// 根据当前选择与 Base URL / 供应商 ID 确定最终落盘的 `WireApi`。
    pub fn resolve(self, base_url: &str, provider_id: &str) -> WireApi {
        match self {
            Self::Auto => infer_wire_api(base_url, provider_id),
            Self::OpenAiCompletions => WireApi::OpenAiCompletions,
            Self::OpenAiResponses => WireApi::OpenAiResponses,
            Self::AnthropicMessages => WireApi::AnthropicMessages,
            Self::GoogleGenerativeAi => WireApi::GoogleGenerativeAi,
        }
    }

    /// 从已知 `WireApi` 转换为对应显式选项。
    pub const fn from_wire_api(api: WireApi) -> Self {
        match api {
            WireApi::OpenAiCompletions => Self::OpenAiCompletions,
            WireApi::OpenAiResponses => Self::OpenAiResponses,
            WireApi::AnthropicMessages => Self::AnthropicMessages,
            WireApi::GoogleGenerativeAi => Self::GoogleGenerativeAi,
        }
    }
}

/// 单条自动拉取并补全元信息后的模型候选。
#[derive(Debug, Clone, Default)]
pub struct DiscoveredModel {
    pub id: String,
    pub name: String,
    /// 可选单模型独立线协议覆盖（如 OpenCode Go 同 Key 下混用 Chat/Responses/Anthropic/Gemini）
    pub api: Option<WireApi>,
    /// 可选单模型独立 Base URL 覆盖（与供应商默认地址不同时持久化到 `models.json`）
    pub base_url: Option<String>,
    pub context_window: u64,
    pub max_tokens: u32,
    pub reasoning: bool,
    pub thinking_levels: Vec<ThinkingLevel>,
    pub supports_images: bool,
    pub cost: ModelCost,
    pub is_non_chat: bool,
    pub selected: bool,
}

impl DiscoveredModel {
    /// 生成紧凑元信息摘要（用于 `/connect` 模型预览列表）。
    pub fn metadata_badge(&self) -> String {
        let mut parts = vec![
            format!("{}k ctx", self.context_window / 1000),
            format!("{}k out", self.max_tokens / 1000),
        ];
        if self.reasoning {
            if !self.thinking_levels.is_empty() {
                let list: Vec<&str> = self
                    .thinking_levels
                    .iter()
                    .map(|t| t.as_str())
                    .collect();
                parts.push(format!("思考({})", list.join("/")));
            } else {
                parts.push("思考".into());
            }
        }
        if self.supports_images {
            parts.push("图片".into());
        }
        if let Some(api) = self.api {
            let tag = match api {
                WireApi::OpenAiCompletions => "chat",
                WireApi::OpenAiResponses => "responses",
                WireApi::AnthropicMessages => "anthropic",
                WireApi::GoogleGenerativeAi => "gemini",
            };
            parts.push(tag.into());
        }
        if self.is_non_chat {
            parts.push("非对话".into());
        }
        parts.join(" · ")
    }
}

/// 一次完整的供应商模型拉取与自动补全结果。
#[derive(Debug, Clone)]
pub struct DiscoveredProviderResult {
    pub provider_id: String,
    pub base_url: String,
    pub api: WireApi,
    pub models: Vec<DiscoveredModel>,
    pub catalog_enriched_count: usize,
}

/// 规范化用户输入的 Base URL（去除尾部斜杠及误粘入的接口路径后缀）。
pub fn normalize_base_url(raw: &str) -> String {
    let mut url = raw.trim().trim_end_matches('/').to_string();
    for suffix in ["/chat/completions", "/responses", "/messages", "/models"] {
        if url.ends_with(suffix) {
            url.truncate(url.len() - suffix.len());
            url = url.trim_end_matches('/').to_string();
        }
    }
    url
}

/// 展开 `$ENV_VAR` 形式的 API Key 供探测请求使用（保存时仍保留原文本）。
pub fn resolve_key_for_probe(raw_key: &str) -> String {
    let trimmed = raw_key.trim();
    if let Some(env_name) = trimmed.strip_prefix('$') {
        let clean = env_name.strip_prefix("env:").unwrap_or(env_name);
        return std::env::var(clean).unwrap_or_default().trim().to_string();
    }
    trimmed.to_string()
}

/// 生成按协议与地址排列的候选模型列表 URL。
pub fn candidate_model_urls(base_url: &str, api: WireApi) -> Vec<String> {
    let base = normalize_base_url(base_url);
    match api {
        WireApi::GoogleGenerativeAi => {
            if base.ends_with("/v1beta") {
                vec![format!("{base}/models")]
            } else {
                vec![format!("{base}/v1beta/models"), format!("{base}/models")]
            }
        }
        WireApi::AnthropicMessages => {
            if base.ends_with("/v1") {
                vec![format!("{base}/models")]
            } else {
                vec![format!("{base}/v1/models"), format!("{base}/models")]
            }
        }
        WireApi::OpenAiCompletions | WireApi::OpenAiResponses => {
            if base.ends_with("/v1") || base.ends_with("/openai") {
                vec![format!("{base}/models")]
            } else {
                vec![format!("{base}/v1/models"), format!("{base}/models")]
            }
        }
    }
}

/// 【供应商接入】【拉取并自动补全模型列表】先访问目标供应商模型接口，再叠加公开目录与启发式元数据。
///
/// 参数:
/// - `provider_id`: 用户填写的供应商 ID（为空时按 Base URL 自动推导）
/// - `base_url`: 用户填写的 Base URL
/// - `api_key`: 用户填写的 API Key（支持 `$ENV_VAR`）
/// - `protocol`: 协议模式（支持 `Auto` 自动识别）
///
/// 返回:
/// - 完整补全后的 `DiscoveredProviderResult`
pub async fn fetch_provider_models(
    provider_id: &str,
    base_url: &str,
    api_key: &str,
    protocol: ProtocolChoice,
) -> Result<DiscoveredProviderResult> {
    let norm_url = normalize_base_url(base_url);
    if !norm_url.starts_with("http://") && !norm_url.starts_with("https://") {
        bail!("Base URL 必须以 http:// 或 https:// 开头");
    }
    let eff_provider_id = if provider_id.trim().is_empty() {
        derive_provider_id_from_url(&norm_url)
    } else {
        provider_id.trim().to_string()
    };
    let resolved_api = protocol.resolve(&norm_url, &eff_provider_id);
    let probe_key = resolve_key_for_probe(api_key);

    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(18))
        .build()?;

    // 1. 依次探测目标供应商候选模型列表接口
    let mut parsed = None;
    let mut last_err = None;
    for url in candidate_model_urls(&norm_url, resolved_api) {
        let mut req = http
            .get(&url)
            .header("Accept", "application/json")
            .header("User-Agent", concat!("sai/", env!("CARGO_PKG_VERSION")));
        if !probe_key.is_empty() {
            match resolved_api {
                WireApi::AnthropicMessages => {
                    req = req
                        .header("x-api-key", &probe_key)
                        .header("anthropic-version", "2023-06-01")
                        .bearer_auth(&probe_key);
                }
                WireApi::GoogleGenerativeAi => {
                    req = req.header("x-goog-api-key", &probe_key);
                }
                WireApi::OpenAiCompletions | WireApi::OpenAiResponses => {
                    req = req.bearer_auth(&probe_key);
                }
            }
        }
        match req.send().await {
            Ok(resp) => {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                if status.is_success() {
                    match parse_models_response(&body, &eff_provider_id) {
                        Ok(res) if !res.ids.is_empty() => {
                            parsed = Some(res);
                            break;
                        }
                        Ok(_) => {
                            last_err = Some(format!("{url} 返回了空模型列表"));
                        }
                        Err(err) => {
                            last_err = Some(format!("解析 {url} 响应失败: {err}"));
                        }
                    }
                } else {
                    let brief: String = body.trim().chars().take(180).collect();
                    last_err = Some(format!("HTTP {} ({url}): {brief}", status.as_u16()));
                    if status.as_u16() != 404 {
                        break;
                    }
                }
            }
            Err(err) => {
                last_err = Some(format!("连接 {url} 失败: {err}"));
                break;
            }
        }
    }

    let mut raw = match parsed {
        Some(r) => r,
        None => bail!(
            "{}",
            last_err.unwrap_or_else(|| "未能从供应商拉取模型列表".into())
        ),
    };

    // 2. 并发从 models.dev / OpenRouter / LiteLLM 公开目录补全缺失上下文、最大输出、思考变体与单价
    let enriched_count = enrich_from_public_catalogs(&http, &raw.ids, &mut raw.metadata).await;

    // 3. 叠加离线启发式推断并组装排序后的模型预览列表
    let mut chat_count = 0usize;
    let mut models = Vec::with_capacity(raw.ids.len());
    for id in &raw.ids {
        let heuristic = infer_heuristic_metadata(id);
        merge_metadata_patch(&mut raw.metadata, id, heuristic);
        let meta = raw.metadata.get(id).cloned().unwrap_or_default();
        let non_chat = is_non_chat_model(id) || meta.is_non_chat == Some(true);
        // 对话类模型默认勾选（若总量极大则默认勾选前 20 个，避免一次塞入数百模型）
        let selected = if non_chat {
            false
        } else {
            chat_count += 1;
            chat_count <= 20
        };
        let reasoning = meta.reasoning.unwrap_or(!meta.thinking_levels.is_empty());
        models.push(DiscoveredModel {
            id: id.clone(),
            name: meta.display_name.unwrap_or_else(|| id.clone()),
            api: meta.api,
            base_url: meta.base_url,
            context_window: meta.context_window.unwrap_or(128_000),
            max_tokens: meta.max_tokens.unwrap_or(8_192),
            reasoning,
            thinking_levels: meta.thinking_levels,
            supports_images: meta.supports_images.unwrap_or(false),
            cost: meta.cost.unwrap_or_default(),
            is_non_chat: non_chat,
            selected,
        });
    }

    // 将对话模型排在前列，非对话模型沉底，方便快速勾选
    models.sort_by(|a, b| a.is_non_chat.cmp(&b.is_non_chat).then_with(|| a.id.cmp(&b.id)));

    Ok(DiscoveredProviderResult {
        provider_id: eff_provider_id,
        base_url: norm_url,
        api: resolved_api,
        models,
        catalog_enriched_count: enriched_count,
    })
}

/// 为手工输入单个模型 ID 的兜底路径构造带公开目录 + 启发式补全的 `DiscoveredModel`。
pub async fn build_manual_model_entry(model_id: &str) -> DiscoveredModel {
    let id = model_id.trim().to_string();
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut map = std::collections::BTreeMap::new();
    let _ = enrich_from_public_catalogs(&http, std::slice::from_ref(&id), &mut map).await;
    merge_metadata_patch(&mut map, &id, infer_heuristic_metadata(&id));
    let meta = map.remove(&id).unwrap_or_default();
    let reasoning = meta.reasoning.unwrap_or(!meta.thinking_levels.is_empty());
    DiscoveredModel {
        id: id.clone(),
        name: meta.display_name.unwrap_or(id),
        api: meta.api,
        base_url: meta.base_url,
        context_window: meta.context_window.unwrap_or(128_000),
        max_tokens: meta.max_tokens.unwrap_or(8_192),
        reasoning,
        thinking_levels: meta.thinking_levels,
        supports_images: meta.supports_images.unwrap_or(true),
        cost: meta.cost.unwrap_or_default(),
        is_non_chat: false,
        selected: true,
    }
}
