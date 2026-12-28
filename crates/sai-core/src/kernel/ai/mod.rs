//! 【内置内核】【AI 模型层客户端入口】提供多协议流式客户端抽象、公共端点判定与请求头装配。

pub mod anthropic;
mod background;
pub mod gemini;
pub mod openai_chat;
pub mod openai_resp;
pub mod request;
pub(crate) mod request_snapshot;
#[cfg(test)]
mod request_tests;
pub mod retry;
pub mod sse;
mod tool_images;
pub mod transform;
#[cfg(test)]
mod transform_tests;
pub mod types;

pub use request::{RequestConfig, RequestError, RequestField};
pub use types::*;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::sync::{mpsc, watch};

/// 异步流式返回 Future 别名（免去引入 `async-trait` 依赖）。
pub type StreamFuture<'a> = Pin<Box<dyn Future<Output = AssistantMessage> + Send + 'a>>;

/// 统一 LLM 流式调用客户端抽象（生产使用 HTTP 实现，单测可无网注入桩实现）。
pub trait LlmClient: Send + Sync {
    /// 发起一次流式补全调用，实时发送增量片段并在结束时返回完整 `AssistantMessage`。
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a>;

    /// 【内置内核】【移交请求】消费独占的 context，按 model、options 发送，向 delta_tx 回传增量，监听 cancel 并返回助手消息任务。
    fn stream_owned<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        Box::pin(async move {
            self.stream(model, &context, options, delta_tx, cancel)
                .await
        })
    }
}

/// 生产环境基于 `reqwest` 连接池的多协议 HTTP 流式客户端。
#[derive(Clone)]
pub struct HttpLlmClient {
    http: reqwest::Client,
    configured_http: Arc<OnceLock<reqwest::Result<reqwest::Client>>>,
    retry: retry::RetryPolicy,
    background: background::compat::Compatibility,
}

impl Default for HttpLlmClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpLlmClient {
    /// 创建共享底层 TLS 与连接池的多协议 HTTP 客户端。
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            configured_http: Default::default(),
            retry: retry::RetryPolicy::default(),
            background: Default::default(),
        }
    }

    /// 【模型协议】【请求分发】按 model 使用 context、options 和 api_key 发起请求，向 delta_tx 转发增量，响应 cancel 并返回助手消息。
    async fn stream_once(
        &self,
        model: &ModelSpec,
        context: impl std::borrow::Borrow<LlmContext>,
        options: &StreamOptions,
        api_key: &str,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        cancel: watch::Receiver<bool>,
    ) -> AssistantMessage {
        // 【模型请求】【连接池选择】按需复用限制跨站跳转的客户端，未配置时沿用原连接池
        let http = if model.request.has_custom_payload() {
            let client = self.configured_http.get_or_init(|| {
                model
                    .request
                    .http_builder()
                    .connect_timeout(Duration::from_secs(20))
                    .build()
            });
            match client {
                Ok(client) => client,
                Err(err) => return AssistantMessage::failure(model, err.to_string(), false),
            }
        } else {
            &self.http
        };
        match model.api {
            WireApi::OpenAiCompletions => {
                openai_chat::stream_openai_chat(
                    http, self.retry, model, context, options, api_key, delta_tx, cancel,
                )
                .await
            }
            WireApi::OpenAiResponses => {
                openai_resp::stream_openai_responses(
                    http, self.retry, model, context, options, api_key, delta_tx, cancel,
                )
                .await
            }
            WireApi::AnthropicMessages => {
                anthropic::stream_anthropic_messages(
                    http, self.retry, model, context, options, api_key, delta_tx, cancel,
                )
                .await
            }
            WireApi::GoogleGenerativeAi => {
                gemini::stream_gemini(
                    http, self.retry, model, context, options, api_key, delta_tx, cancel,
                )
                .await
            }
        }
    }
}

impl LlmClient for HttpLlmClient {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        Box::pin(async move {
            self.stream_owned(model, context.clone(), options, delta_tx, cancel)
                .await
        })
    }

    /// 【内置内核】【移交请求】按 model 和 options 原地清洗 context，向 delta_tx 回传增量并监听 cancel，返回助手消息任务。
    fn stream_owned<'a>(
        &'a self,
        model: &'a ModelSpec,
        mut context: LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        Box::pin(async move {
            // 1. 解析 API Key，缺失时直接返回清晰可操作错误而不发起无效网络调用
            let api_key = options
                .api_key
                .clone()
                .or_else(|| model.resolve_api_key())
                .unwrap_or_default();
            if api_key.is_empty()
                && model.request.headers.is_empty()
                && !is_local_base_url(&model.base_url)
            {
                let hint = model
                    .api_key_env
                    .as_deref()
                    .map(|k| format!("请设置环境变量 {k} 或在 models.json 中配置 apiKey"))
                    .unwrap_or_else(|| "请在 models.json 中为该供应商配置 apiKey".into());
                return AssistantMessage::failure(
                    model,
                    format!("未找到模型 {} 的 API Key：{hint}", model.full_key()),
                    false,
                );
            }

            // 2. 【内置内核】【消息清洗】只修改本次请求的消息，不改动会话树或借用方的原文
            context.messages =
                transform::transform_owned(context.messages, &model.provider, model.api);

            // 3. 【后台任务】【兼容探测】只有角色可能被拒绝时才保留请求上下文供回退使用
            let Some(route) = self.background.prepare(model, &mut context) else {
                return self
                    .stream_once(model, context, options, &api_key, delta_tx, cancel)
                    .await;
            };
            let reply = self
                .stream_once(
                    model,
                    &context,
                    options,
                    &api_key,
                    delta_tx.clone(),
                    cancel.clone(),
                )
                .await;
            if !route.rejected(&reply) || *cancel.borrow() {
                return reply;
            }

            // 4. 【后台任务】【单次回退】只重建当前请求，不重新执行命令或向会话追加消息
            background::compat::use_user_role(&mut context);
            let fallback = self
                .stream_once(model, context, options, &api_key, delta_tx, cancel)
                .await;
            self.background.remember(route, &fallback);
            fallback
        })
    }
}

/// 判断目标基础地址是否为 OpenCode 托管推理端点（需附带每会话稳定的 `x-opencode-session`）。
pub(crate) fn is_opencode_endpoint(base_url: &str) -> bool {
    let lower = base_url.to_ascii_lowercase();
    lower.contains("://opencode.ai/")
        || lower.ends_with("://opencode.ai")
        || lower.contains(".opencode.ai/")
        || lower.ends_with(".opencode.ai")
}

/// 判断目标模型是否指向 OpenAI 官方或 OpenAI 兼容缓存路由端点（支持 `prompt_cache_key`）。
pub(crate) fn supports_openai_prompt_cache_key(model: &ModelSpec) -> bool {
    let base_lower = model.base_url.to_ascii_lowercase();
    model.provider.eq_ignore_ascii_case("openai")
        || base_lower.contains("api.openai.com")
        || is_opencode_endpoint(&model.base_url)
}

/// 判断目标模型是否指向 OpenAI 官方端点（支持 `prompt_cache_retention: "24h"`）。
pub(crate) fn is_official_openai_endpoint(model: &ModelSpec) -> bool {
    let base_lower = model.base_url.to_ascii_lowercase();
    base_lower.contains("api.openai.com")
}

/// 判断目标模型是否经由 OpenRouter 访问支持 `cache_control` 的上游模型（如 Anthropic Claude / Gemini）。
pub(crate) fn supports_openrouter_cache_control(model: &ModelSpec) -> bool {
    let base_lower = model.base_url.to_ascii_lowercase();
    let is_openrouter =
        model.provider.eq_ignore_ascii_case("openrouter") || base_lower.contains("openrouter.ai");
    if !is_openrouter {
        return false;
    }
    let id_lower = model.id.to_ascii_lowercase();
    id_lower.starts_with("anthropic/")
        || id_lower.contains("claude")
        || id_lower.starts_with("google/")
        || id_lower.contains("gemini")
}

/// 合并 Anthropic 扩展缓存 TTL beta 头与用户自定义 `anthropic-beta` 头（自动去重，避免重复 Header）。
pub fn merged_anthropic_beta_header(
    model: &ModelSpec,
    retention: CacheRetention,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for (k, v) in &model.request.headers {
        if k.eq_ignore_ascii_case("anthropic-beta") {
            for item in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if !parts.iter().any(|p| p.eq_ignore_ascii_case(item)) {
                    parts.push(item.to_string());
                }
            }
        }
    }
    if retention == CacheRetention::Long {
        const EXTENDED_CACHE_BETA: &str = "extended-cache-ttl-2025-04-11";
        if !parts
            .iter()
            .any(|p| p.eq_ignore_ascii_case(EXTENDED_CACHE_BETA))
        {
            parts.push(EXTENDED_CACHE_BETA.to_string());
        }
    }
    (!parts.is_empty()).then(|| parts.join(","))
}

/// 为底层模型 HTTP 请求统一附加 `User-Agent`、OpenCode 会话亲和头，自定义请求头由发送入口统一覆盖。
///
/// 参数:
/// - `req`: 已填入鉴权与基础 Content-Type 的请求构造器
/// - `model`: 目标模型规格（含 `base_url` 与自定义 `headers`）
/// - `options`: 本次调用流式选项（含会话级 `session_id` 与 `cache_retention`）
///
/// 返回:
/// - 附加通用请求头后的 `RequestBuilder`
pub(crate) fn apply_common_headers(
    mut req: reqwest::RequestBuilder,
    model: &ModelSpec,
    options: &StreamOptions,
) -> reqwest::RequestBuilder {
    req = req.header("user-agent", concat!("sai/", env!("CARGO_PKG_VERSION")));
    if is_opencode_endpoint(&model.base_url) {
        let sid = options
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("sai-ephemeral");
        req = req.header("x-opencode-session", sid);
    }
    // 为 OpenAI 协议补充会话亲和头，使网关/上游尽量将同一会话路由到同一缓存分片：
    // OpenRouter 使用 `x-session-id`，其他 OpenAI 兼容端点对齐 pi 发送 `session_id`、
    // `x-client-request-id` 与 `x-session-affinity`；用户自定义同名 Header 优先。
    if options.cache_retention != CacheRetention::None
        && matches!(
            model.api,
            WireApi::OpenAiResponses | WireApi::OpenAiCompletions
        )
        && let Some(sid) = options
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let lower_base = model.base_url.to_ascii_lowercase();
        let is_openrouter = model.provider.eq_ignore_ascii_case("openrouter")
            || lower_base.contains("openrouter.ai");
        let affinity_headers: &[&str] = if is_openrouter {
            &["x-session-id"]
        } else {
            &["session_id", "x-client-request-id", "x-session-affinity"]
        };
        for header in affinity_headers {
            req = req.header(*header, sid);
        }
    }
    req
}

/// 【模型请求】【发送流式请求】为 req 补充协议头和两级配置，按 retry 重试并监听 cancel，返回响应或失败消息。
async fn send_model_request(
    req: reqwest::RequestBuilder,
    model: &ModelSpec,
    options: &StreamOptions,
    retry: retry::RetryPolicy,
    cancel: &mut watch::Receiver<bool>,
    body: serde_json::Value,
) -> Result<reqwest::Response, Box<AssistantMessage>> {
    // 1. 请求头使用覆盖语义，避免认证头在同一次请求中出现多个值
    let mut headers = model
        .request
        .header_map()
        .map_err(|e| AssistantMessage::failure(model, e.into(), false))?;
    if model.api == WireApi::AnthropicMessages
        && let Some(beta) = merged_anthropic_beta_header(model, options.cache_retention)
    {
        let mut value = reqwest::header::HeaderValue::from_str(&beta).map_err(|_| {
            AssistantMessage::failure(model, "Anthropic 扩展请求头无效".into(), false)
        })?;
        value.set_sensitive(true);
        headers.insert("anthropic-beta", value);
    }
    // 2. JSON 请求可重复发送，每次尝试独立计时
    let req = apply_common_headers(req, model, options)
        .headers(headers)
        .json(&body);
    // 3. 【模型请求】【释放请求体】重试只复用已序列化的请求字节，不在网络等待期间保留 JSON 树
    drop(body);
    let req = model.request.apply_timeout(req);
    match retry::send_with_retry(model.request.retry_policy(retry), cancel, req).await {
        retry::RetryResponse::Ok(r) => Ok(r),
        retry::RetryResponse::Aborted => Err(Box::new(AssistantMessage::failure(
            model,
            "已取消".into(),
            true,
        ))),
        retry::RetryResponse::Err(msg) => {
            Err(Box::new(AssistantMessage::failure(model, msg, false)))
        }
    }
}

/// 判断是否为本机回环推理地址（如 Ollama / vLLM / llama.cpp，允许无 API Key 访问）。
fn is_local_base_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("127.0.0.1") || lower.contains("localhost") || lower.contains("[::1]")
}
