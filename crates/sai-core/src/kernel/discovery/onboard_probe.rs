//! 【供应商接入】【全目录检索与单模型连通性验证】承载 `models.dev` 公开供应商目录解析、
//! 离线基线目录兜底、结构化失败阶段分类（`ProbeFailure`）与单模型最小耗时连通性探测。

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::kernel::ai::{RequestConfig, WireApi};

use super::catalog::get_models_dev_catalog;
use super::match_score::derive_provider_id_from_url;
use super::onboard::featured_providers;
use super::{
    DiscoveredModel, ProtocolChoice, build_manual_model_entry, normalize_base_url,
    resolve_key_for_probe,
};

/// 公开全目录中的单家供应商摘要（供「更多供应商…」浮窗搜索）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogProviderEntry {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub protocol: ProtocolChoice,
    pub env_var: Option<String>,
    pub model_count: usize,
}

/// 供应商探测失败阶段分类（用于界面明确告知失败原因及是否可转入填模型名重试）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeFailureStage {
    /// 参数或配置无效
    Config,
    /// 网络连接、DNS 或超时失败
    Network,
    /// 认证鉴权失败（HTTP 401 / 403）
    Auth,
    /// 接口未开放 `/models` 或返回空列表，需用户提供单个模型 ID
    NeedModel,
    /// 目标返回其余非 2xx HTTP 状态或无法解析
    Http,
}

impl ProbeFailureStage {
    /// 返回按界面语言本地化的阶段短标签。
    pub const fn label(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::Config, true) => "Config",
            (Self::Config, false) => "参数",
            (Self::Network, true) => "Network",
            (Self::Network, false) => "网络",
            (Self::Auth, true) => "Auth",
            (Self::Auth, false) => "认证",
            (Self::NeedModel, true) => "List Models",
            (Self::NeedModel, false) => "拉取模型",
            (Self::Http, true) => "Response",
            (Self::Http, false) => "响应",
        }
    }
}

/// 结构化探测失败信息。
#[derive(Debug, Clone)]
pub struct ProbeFailure {
    pub stage: ProbeFailureStage,
    pub message: String,
    pub need_model: bool,
}

impl ProbeFailure {
    /// 按界面语言拼接带阶段前缀的可读错误摘要。
    pub fn display_line(&self, en: bool) -> String {
        format!("[{}] {}", self.stage.label(en), self.message)
    }
}

/// 单模型轻量连通性验证成功结果。
#[derive(Debug, Clone)]
pub struct SingleModelProbeResult {
    pub provider_id: String,
    pub base_url: String,
    pub api: WireApi,
    pub model: DiscoveredModel,
    pub latency_ms: u64,
}

/// 【供应商接入】【离线基线全目录】在无网或 `models.dev` 拉取前即可立即展示的常用与主流供应商集合。
pub fn offline_provider_catalog() -> Vec<CatalogProviderEntry> {
    let mut map: BTreeMap<String, CatalogProviderEntry> = BTreeMap::new();
    for spec in featured_providers() {
        map.insert(
            spec.id.to_string(),
            CatalogProviderEntry {
                id: spec.id.to_string(),
                name: spec.label_en.to_string(),
                base_url: spec.base_url.to_string(),
                protocol: spec.protocol,
                env_var: spec.env_vars.first().map(|s| (*s).to_string()),
                model_count: 0,
            },
        );
    }
    const EXTRAS: &[(&str, &str, &str, ProtocolChoice, Option<&str>)] = &[
        (
            "groq",
            "Groq",
            "https://api.groq.com/openai/v1",
            ProtocolChoice::OpenAiCompletions,
            Some("GROQ_API_KEY"),
        ),
        (
            "xai",
            "xAI (Grok)",
            "https://api.x.ai/v1",
            ProtocolChoice::OpenAiCompletions,
            Some("XAI_API_KEY"),
        ),
        (
            "mistral",
            "Mistral AI",
            "https://api.mistral.ai/v1",
            ProtocolChoice::OpenAiCompletions,
            Some("MISTRAL_API_KEY"),
        ),
        (
            "togetherai",
            "Together AI",
            "https://api.together.xyz/v1",
            ProtocolChoice::OpenAiCompletions,
            Some("TOGETHER_API_KEY"),
        ),
        (
            "fireworks-ai",
            "Fireworks AI",
            "https://api.fireworks.ai/inference/v1",
            ProtocolChoice::OpenAiCompletions,
            Some("FIREWORKS_API_KEY"),
        ),
        (
            "siliconflow",
            "SiliconFlow",
            "https://api.siliconflow.cn/v1",
            ProtocolChoice::OpenAiCompletions,
            Some("SILICONFLOW_API_KEY"),
        ),
        (
            "volcengine",
            "Volcengine Ark",
            "https://ark.cn-beijing.volces.com/api/v3",
            ProtocolChoice::OpenAiCompletions,
            Some("ARK_API_KEY"),
        ),
        (
            "perplexity",
            "Perplexity",
            "https://api.perplexity.ai",
            ProtocolChoice::OpenAiCompletions,
            Some("PERPLEXITY_API_KEY"),
        ),
        (
            "cerebras",
            "Cerebras",
            "https://api.cerebras.ai/v1",
            ProtocolChoice::OpenAiCompletions,
            Some("CEREBRAS_API_KEY"),
        ),
        (
            "ollama",
            "Ollama (Local)",
            "http://127.0.0.1:11434/v1",
            ProtocolChoice::OpenAiCompletions,
            None,
        ),
        (
            "lmstudio",
            "LM Studio (Local)",
            "http://127.0.0.1:1234/v1",
            ProtocolChoice::OpenAiCompletions,
            None,
        ),
    ];
    for &(id, name, base_url, protocol, env_var) in EXTRAS {
        map.entry(id.to_string())
            .or_insert_with(|| CatalogProviderEntry {
                id: id.to_string(),
                name: name.to_string(),
                base_url: base_url.to_string(),
                protocol,
                env_var: env_var.map(ToOwned::to_owned),
                model_count: 0,
            });
    }
    let mut list: Vec<CatalogProviderEntry> = map.into_values().collect();
    list.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    list
}

/// 从 `models.dev` JSON 快照解析全部带有效 Base URL 的供应商目录条目并叠加离线精选配置。
///
/// 参数:
/// - `catalog`: `models.dev/api.json` 根 JSON 对象
///
/// 返回:
/// - 按名称排序的完整供应商目录列表
pub fn parse_models_dev_providers(catalog: &Value) -> Vec<CatalogProviderEntry> {
    let mut map: BTreeMap<String, CatalogProviderEntry> = offline_provider_catalog()
        .into_iter()
        .map(|entry| (entry.id.clone(), entry))
        .collect();

    if let Some(root) = catalog.as_object() {
        for (id, val) in root {
            let api_url = val
                .get("api")
                .and_then(Value::as_str)
                .map(normalize_base_url)
                .filter(|u| u.starts_with("http://") || u.starts_with("https://"));
            let model_count = val
                .get("models")
                .and_then(Value::as_object)
                .map_or(0, serde_json::Map::len);

            if let Some(existing) = map.get_mut(id) {
                if existing.model_count == 0 {
                    existing.model_count = model_count;
                }
                continue;
            }
            let Some(base_url) = api_url else {
                continue;
            };
            let name = val
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id.as_str())
                .to_string();
            let npm = val.get("npm").and_then(Value::as_str).unwrap_or("");
            let protocol = infer_catalog_protocol(id, &base_url, npm);
            let env_var = val
                .get("env")
                .and_then(Value::as_array)
                .and_then(|arr| (arr.len() == 1).then(|| arr[0].as_str()).flatten())
                .map(ToOwned::to_owned);
            map.insert(
                id.clone(),
                CatalogProviderEntry {
                    id: id.clone(),
                    name,
                    base_url,
                    protocol,
                    env_var,
                    model_count,
                },
            );
        }
    }

    let mut list: Vec<CatalogProviderEntry> = map.into_values().collect();
    list.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    list
}

/// 【供应商接入】【加载完整供应商目录】复用 `models.dev` 进程级缓存，离线或超时时自动降级为内置基线目录。
pub async fn fetch_public_provider_catalog() -> Vec<CatalogProviderEntry> {
    let Ok(http) = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(7))
        .build()
    else {
        return offline_provider_catalog();
    };
    match get_models_dev_catalog(&http).await {
        Some(cat) => parse_models_dev_providers(cat),
        None => offline_provider_catalog(),
    }
}

fn infer_catalog_protocol(id: &str, base_url: &str, npm: &str) -> ProtocolChoice {
    let npm_l = npm.to_ascii_lowercase();
    let url_l = base_url.to_ascii_lowercase();
    let id_l = id.to_ascii_lowercase();
    if npm_l.contains("anthropic") || url_l.contains("anthropic.com") || id_l == "anthropic" {
        return ProtocolChoice::AnthropicMessages;
    }
    if npm_l.contains("google")
        || url_l.contains("generativelanguage.googleapis.com")
        || id_l == "google"
    {
        return ProtocolChoice::GoogleGenerativeAi;
    }
    if id_l == "openai" || url_l.contains("api.openai.com") {
        return ProtocolChoice::OpenAiResponses;
    }
    ProtocolChoice::OpenAiCompletions
}

/// 【供应商接入】【单模型轻量连通性验证】当目标中转站关闭 `/models` 时，按用户填写的模型 ID
/// 发送一次最小 1-token 非流式探测请求验证连通性并测算耗时，随后通过公开目录补全元信息。
///
/// 参数:
/// - `provider_id`: 供应商 ID（为空时按 Base URL 自动推导）
/// - `base_url`: 目标基础地址
/// - `api_key`: 原始 API Key（支持 `$ENV_VAR`）
/// - `protocol`: 协议模式
/// - `model_id`: 用户指定的目标模型 ID
///
/// 返回:
/// - 探测通过时返回含耗时与补全后元信息的 [`SingleModelProbeResult`]
pub async fn probe_single_model(
    provider_id: &str,
    base_url: &str,
    api_key: &str,
    protocol: ProtocolChoice,
    model_id: &str,
) -> std::result::Result<SingleModelProbeResult, ProbeFailure> {
    probe_single_model_with_request(
        provider_id,
        base_url,
        api_key,
        protocol,
        model_id,
        &Default::default(),
    )
    .await
}

/// 【供应商接入】【单模型请求】以 provider_id、base_url、api_key 和 protocol 探测 model_id，使用合并后的 request，返回模型信息或失败阶段。
pub async fn probe_single_model_with_request(
    provider_id: &str,
    base_url: &str,
    api_key: &str,
    protocol: ProtocolChoice,
    model_id: &str,
    request: &RequestConfig,
) -> Result<SingleModelProbeResult, ProbeFailure> {
    let norm_url = normalize_base_url(base_url);
    if !norm_url.starts_with("http://") && !norm_url.starts_with("https://") {
        return Err(ProbeFailure {
            stage: ProbeFailureStage::Config,
            message: "Base URL must start with http:// or https://".into(),
            need_model: false,
        });
    }
    let clean_model = model_id.trim().to_string();
    if clean_model.is_empty() {
        return Err(ProbeFailure {
            stage: ProbeFailureStage::NeedModel,
            message: "Model ID is required for direct request probe".into(),
            need_model: true,
        });
    }
    let eff_provider_id = if provider_id.trim().is_empty() {
        derive_provider_id_from_url(&norm_url)
    } else {
        provider_id.trim().to_string()
    };
    let resolved_api = protocol.resolve(&norm_url, &eff_provider_id);
    let probe_key = resolve_key_for_probe(api_key);
    let http = request
        .http_builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| ProbeFailure {
            stage: ProbeFailureStage::Network,
            message: format!("HTTP client error: {e}"),
            need_model: false,
        })?;

    // 1. 按线协议构造最小消耗的探测端点与请求体
    let (url, body) = match resolved_api {
        WireApi::OpenAiCompletions => (
            format!("{norm_url}/chat/completions"),
            json!({
                "model": clean_model,
                "messages": [{"role": "user", "content": "hi"}],
                "max_tokens": 1,
                "stream": false
            }),
        ),
        WireApi::OpenAiResponses => (
            format!("{norm_url}/responses"),
            json!({
                "model": clean_model,
                "input": "hi",
                "max_output_tokens": 16,
                "stream": false
            }),
        ),
        WireApi::AnthropicMessages => {
            let endpoint = if norm_url.ends_with("/v1") {
                format!("{norm_url}/messages")
            } else {
                format!("{norm_url}/v1/messages")
            };
            (
                endpoint,
                json!({
                    "model": clean_model,
                    "max_tokens": 1,
                    "messages": [{"role": "user", "content": "hi"}]
                }),
            )
        }
        WireApi::GoogleGenerativeAi => {
            let base = if norm_url.ends_with("/v1beta") {
                norm_url.clone()
            } else {
                format!("{norm_url}/v1beta")
            };
            (
                format!("{base}/models/{clean_model}:generateContent"),
                json!({
                    "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                    "generationConfig": {"maxOutputTokens": 1}
                }),
            )
        }
    };

    // 2. 注入对应协议的认证头并测量往返耗时
    let mut req = http
        .post(&url)
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("User-Agent", concat!("sai/", env!("CARGO_PKG_VERSION")))
        .json(&request.apply_body(body));
    if resolved_api == WireApi::AnthropicMessages {
        req = req.header("anthropic-version", "2023-06-01");
    }
    if !probe_key.is_empty() {
        req = match resolved_api {
            WireApi::AnthropicMessages => {
                req.header("x-api-key", &probe_key).bearer_auth(&probe_key)
            }
            WireApi::GoogleGenerativeAi => req.header("x-goog-api-key", &probe_key),
            WireApi::OpenAiCompletions | WireApi::OpenAiResponses => req.bearer_auth(&probe_key),
        };
    }

    let started = Instant::now();
    let resp = super::send_probe(req, request).await?;
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        let brief: String = text.trim().chars().take(180).collect();
        let stage = match status.as_u16() {
            401 | 403 => ProbeFailureStage::Auth,
            _ => ProbeFailureStage::Http,
        };
        return Err(ProbeFailure {
            stage,
            message: format!("HTTP {} ({url}): {brief}", status.as_u16()),
            need_model: false,
        });
    }

    // 3. 验证通过后叠加公开目录与启发式元数据
    let model = build_manual_model_entry(&clean_model).await;
    Ok(SingleModelProbeResult {
        provider_id: eff_provider_id,
        base_url: norm_url,
        api: resolved_api,
        model,
        latency_ms,
    })
}
