//! 【供应商接入】【模型自动发现流水线】根据用户输入的 Base URL 与 API Key 探测目标供应商的
//! 模型列表接口，并自动叠加 `models.dev` / OpenRouter / LiteLLM 目录与启发式推断，自动填充
//! 上下文窗口、最大输出、思考变体、图片输入与单价信息。

pub mod catalog;
pub mod match_score;
pub mod onboard;
pub mod onboard_probe;
pub mod response;
pub mod targets;
#[cfg(test)]
mod tests;

pub use onboard::{
    DetectedLocalService, FeaturedProviderSpec, detect_env_key, detect_local_services,
    featured_providers, is_valid_provider_id, sanitize_provider_slug, suggest_unique_provider_id,
};
pub use onboard_probe::{
    CatalogProviderEntry, ProbeFailure, ProbeFailureStage, SingleModelProbeResult,
    fetch_public_provider_catalog, offline_provider_catalog, parse_models_dev_providers,
    probe_single_model, probe_single_model_with_request,
};

use std::time::Duration;

use anyhow::Result;

use crate::kernel::ai::{ModelCost, RequestConfig, ThinkingLevel, WireApi};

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
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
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
    /// 生成紧凑元信息摘要（默认中文，用于 `/connect` 模型预览列表）。
    pub fn metadata_badge(&self) -> String {
        self.metadata_badge_for_lang(false)
    }

    /// 按界面语言生成紧凑元信息摘要（避免英文模式下出现中文标签残留）。
    ///
    /// 参数:
    /// - `en`: 为 `true` 时输出纯英文标签，为 `false` 时输出中文标签
    ///
    /// 返回:
    /// - 拼接后的元信息摘要字符串
    pub fn metadata_badge_for_lang(&self, en: bool) -> String {
        let mut parts = vec![
            format!("{}k ctx", self.context_window / 1000),
            format!("{}k out", self.max_tokens / 1000),
        ];
        if self.reasoning {
            if !self.thinking_levels.is_empty() {
                let list: Vec<&str> = self.thinking_levels.iter().map(|t| t.as_str()).collect();
                parts.push(if en {
                    format!("reason({})", list.join("/"))
                } else {
                    format!("思考({})", list.join("/"))
                });
            } else {
                parts.push(if en { "reason".into() } else { "思考".into() });
            }
        }
        if self.supports_images {
            parts.push(if en { "vision".into() } else { "图片".into() });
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
            parts.push(if en {
                "non-chat".into()
            } else {
                "非对话".into()
            });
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
    fetch_provider_models_detailed(provider_id, base_url, api_key, protocol)
        .await
        .map_err(|failure| anyhow::anyhow!("{}", failure.message))
}

/// 【供应商接入】【带结构化失败分类的模型拉取】除完整补全模型列表外，区分认证/网络/需手工填模型 ID 阶段，
/// 便于 TUI 在目标中转站关闭 `/models` 时自动展开模型 ID 输入框并提供「仍然保存」兜底路径。
///
/// 参数:
/// - `provider_id`: 用户填写的供应商 ID（为空时按 Base URL 自动推导）
/// - `base_url`: 用户填写的 Base URL
/// - `api_key`: 用户填写的 API Key（支持 `$ENV_VAR`）
/// - `protocol`: 协议模式（支持 `Auto` 自动识别）
///
/// 返回:
/// - 成功返回 [`DiscoveredProviderResult`]；失败返回带阶段的 [`ProbeFailure`]
pub async fn fetch_provider_models_detailed(
    provider_id: &str,
    base_url: &str,
    api_key: &str,
    protocol: ProtocolChoice,
) -> std::result::Result<DiscoveredProviderResult, ProbeFailure> {
    fetch_provider_models_with_request(
        provider_id,
        base_url,
        api_key,
        protocol,
        &Default::default(),
    )
    .await
}

/// 【供应商接入】【配置探测】按 provider_id、base_url、api_key 和 protocol 探测模型，只用供应商级 request，返回补全结果或失败阶段。
pub async fn fetch_provider_models_with_request(
    provider_id: &str,
    base_url: &str,
    api_key: &str,
    protocol: ProtocolChoice,
    request: &RequestConfig,
) -> Result<DiscoveredProviderResult, ProbeFailure> {
    fetch_model_list(
        provider_id,
        base_url,
        &resolve_key_for_probe(api_key),
        protocol,
        request,
        true,
    )
    .await
}

/// 【模型选择】【刷新列表】根据供应商标识、地址、凭据、协议和自定义请求头返回模型，省略公共目录查询。
pub async fn refresh_provider_models(
    provider_id: &str,
    base_url: &str,
    api_key: &str,
    api: WireApi,
    request: &RequestConfig,
) -> std::result::Result<DiscoveredProviderResult, ProbeFailure> {
    fetch_model_list(
        provider_id,
        base_url,
        api_key,
        ProtocolChoice::from_wire_api(api),
        request,
        false,
    )
    .await
}

/// 【供应商接入】【发送探测】按配置 request 为 req 设置请求头、单次时限和重试次数，返回原始响应供错误分类。
async fn send_probe(
    req: reqwest::RequestBuilder,
    request: &RequestConfig,
) -> Result<reqwest::Response, ProbeFailure> {
    use crate::kernel::ai::retry::{RetryPolicy, RetryResponse, send_raw};

    let headers = request.header_map().map_err(|message| ProbeFailure {
        stage: ProbeFailureStage::Config,
        message: message.to_owned(),
        need_model: false,
    })?;
    let req = request.apply_timeout(req.headers(headers));
    let policy = request.retry_policy(RetryPolicy {
        max_attempts: 1,
        ..Default::default()
    });
    let (_tx, mut cancel) = tokio::sync::watch::channel(false);
    let message = match send_raw(policy, &mut cancel, req).await {
        RetryResponse::Ok(resp) => return Ok(resp),
        RetryResponse::Err(message) => message,
        RetryResponse::Aborted => "已取消探测".into(),
    };
    Err(ProbeFailure {
        stage: ProbeFailureStage::Network,
        message,
        need_model: false,
    })
}

/// 【供应商接入】【请求列表】使用连接参数和请求头发现模型，按 enrich 决定是否补全公共目录，返回候选或失败阶段。
async fn fetch_model_list(
    provider_id: &str,
    base_url: &str,
    api_key: &str,
    protocol: ProtocolChoice,
    request: &RequestConfig,
    enrich: bool,
) -> std::result::Result<DiscoveredProviderResult, ProbeFailure> {
    let norm_url = normalize_base_url(base_url);
    if !norm_url.starts_with("http://") && !norm_url.starts_with("https://") {
        return Err(ProbeFailure {
            stage: ProbeFailureStage::Config,
            message: "Base URL must start with http:// or https://".into(),
            need_model: false,
        });
    }
    let eff_provider_id = if provider_id.trim().is_empty() {
        derive_provider_id_from_url(&norm_url)
    } else {
        provider_id.trim().to_string()
    };
    let resolved_api = protocol.resolve(&norm_url, &eff_provider_id);
    let probe_key = api_key;
    let client = reqwest::Client::builder();
    let client = if enrich && request.headers.is_empty() {
        client
    } else {
        client.redirect(reqwest::redirect::Policy::none())
    };
    let http = client
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(18))
        .build()
        .map_err(|e| ProbeFailure {
            stage: ProbeFailureStage::Network,
            message: format!("HTTP client error: {e}"),
            need_model: false,
        })?;

    // 1. 依次探测目标供应商候选模型列表接口并记录精确失败阶段
    let mut parsed = None;
    let mut last_failure: Option<ProbeFailure> = None;
    for url in candidate_model_urls(&norm_url, resolved_api) {
        let mut req = http
            .get(&url)
            .header("Accept", "application/json")
            .header("User-Agent", concat!("sai/", env!("CARGO_PKG_VERSION")));
        if resolved_api == WireApi::AnthropicMessages {
            req = req.header("anthropic-version", "2023-06-01");
        }
        if !probe_key.is_empty() {
            match resolved_api {
                WireApi::AnthropicMessages => {
                    req = req.header("x-api-key", probe_key).bearer_auth(probe_key);
                }
                WireApi::GoogleGenerativeAi => {
                    req = req.header("x-goog-api-key", probe_key);
                }
                WireApi::OpenAiCompletions | WireApi::OpenAiResponses => {
                    req = req.bearer_auth(probe_key);
                }
            }
        }
        match send_probe(req, request).await {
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
                            last_failure = Some(ProbeFailure {
                                stage: ProbeFailureStage::NeedModel,
                                message: format!("{url} returned an empty model list"),
                                need_model: true,
                            });
                        }
                        Err(err) => {
                            last_failure = Some(ProbeFailure {
                                stage: ProbeFailureStage::NeedModel,
                                message: format!("Failed to parse {url}: {err}"),
                                need_model: true,
                            });
                        }
                    }
                } else {
                    let code = status.as_u16();
                    let brief: String = body.trim().chars().take(180).collect();
                    let (stage, need_model) = match code {
                        401 => (ProbeFailureStage::Auth, false),
                        403 => (ProbeFailureStage::Auth, false),
                        404 | 405 | 501 => (ProbeFailureStage::NeedModel, true),
                        _ => (ProbeFailureStage::Http, false),
                    };
                    last_failure = Some(ProbeFailure {
                        stage,
                        message: format!("HTTP {code} ({url}): {brief}"),
                        need_model,
                    });
                    if code != 404 {
                        break;
                    }
                }
            }
            Err(err) => {
                last_failure = Some(err);
                break;
            }
        }
    }

    let mut raw = match parsed {
        Some(r) => r,
        None => {
            return Err(last_failure.unwrap_or_else(|| ProbeFailure {
                stage: ProbeFailureStage::NeedModel,
                message: "Could not fetch model list from provider".into(),
                need_model: true,
            }));
        }
    };

    // 2. 并发从 models.dev / OpenRouter / LiteLLM 公开目录补全缺失上下文、最大输出、思考变体与单价
    let enriched_count = if enrich {
        enrich_from_public_catalogs(&http, &raw.ids, &mut raw.metadata).await
    } else {
        0
    };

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
    models.sort_by(|a, b| {
        a.is_non_chat
            .cmp(&b.is_non_chat)
            .then_with(|| a.id.cmp(&b.id))
    });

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
