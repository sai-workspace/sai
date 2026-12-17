//! 【内置内核】【DeepSeek 官方 Search & Fetch 供应商适配器】完整对接 DeepSeek 官方 REST 接口：
//! 1. `POST {base_url}/v1/tools/search`（默认 `https://api.deepseek.com`，支持运算符拼装与 128 字符校验）；
//! 2. `POST {base_url}/v1/tools/fetch`（返回页面标题与 Markdown 正文）；
//! 3. 遵循官方只读重试规范：仅对 HTTP 408 / 429 / 5xx 执行有限次指数退避重试并支持实时取消。

use std::collections::HashMap;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use crate::kernel::tools::BoxFuture;

use super::config::DEFAULT_DEEPSEEK_WEB_BASE_URL;
use super::provider::{
    WebErrorKind, WebFetchProvider, WebFetchRequest, WebFetchResponse, WebProviderError,
    WebSearchItem, WebSearchProvider, WebSearchRequest, WebSearchResponse,
};
use super::url_guard::validate_fetch_url;

/// DeepSeek Search API 单条查询最大 Unicode 字符数（官方硬限）。
const MAX_DEEPSEEK_QUERY_CHARS: usize = 128;

/// DeepSeek Search API 单次最大返回结果条数（官方硬限）。
const MAX_DEEPSEEK_RESULT_COUNT: u32 = 50;

/// 针对 408 / 429 / 5xx 瞬时错误的最大重试次数（不含首次请求）。
const MAX_RETRY_ATTEMPTS: usize = 2;

/// DeepSeek 官方 Search & Fetch REST 客户端适配器。
pub struct DeepSeekWebProvider {
    id: String,
    base_url: String,
    api_key: Option<String>,
    extra_headers: HashMap<String, String>,
    timeout: Duration,
    client: reqwest::Client,
}

impl DeepSeekWebProvider {
    /// 构造 DeepSeek Search & Fetch 供应商实例。
    ///
    /// 参数:
    /// - `id`: 供应商注册 ID（默认 `"deepseek"`）
    /// - `base_url`: 接口基址（空或未设置时回落 `https://api.deepseek.com`）
    /// - `api_key`: 已解析的 Bearer API Key（缺省时调用时返回 `NotConfigured` 触发清晰提示或回退）
    /// - `extra_headers`: 可选附加请求头
    /// - `timeout`: 单次 HTTP 请求超时时长
    ///
    /// 返回:
    /// - 初始化完成的 [`DeepSeekWebProvider`]
    pub fn new(
        id: impl Into<String>,
        base_url: Option<&str>,
        api_key: Option<String>,
        extra_headers: HashMap<String, String>,
        timeout: Duration,
    ) -> Self {
        let normalized_base = base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_DEEPSEEK_WEB_BASE_URL)
            .trim_end_matches('/')
            .to_string();
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            id: id.into(),
            base_url: normalized_base,
            api_key: api_key
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty()),
            extra_headers,
            timeout,
            client,
        }
    }

    fn build_headers(&self) -> Result<HeaderMap, WebProviderError> {
        let Some(api_key) = self.api_key.as_deref() else {
            return Err(WebProviderError::new(
                &self.id,
                WebErrorKind::NotConfigured,
                None,
                "未配置 DeepSeek API Key。请设置环境变量 `DEEPSEEK_API_KEY`（或 `DEEPSEEK_SEARCH_API_KEY`），或在 `models.json` 中配置 `providers.deepseek.apiKey`，或在 `agent.json` 中配置 `web.providers.deepseek.apiKey`。",
            ));
        };
        let mut headers = HeaderMap::new();
        let auth = HeaderValue::from_str(&format!("Bearer {api_key}")).map_err(|e| {
            WebProviderError::new(
                &self.id,
                WebErrorKind::Auth,
                None,
                format!("DeepSeek API Key 包含非法请求头字符: {e}"),
            )
        })?;
        headers.insert(AUTHORIZATION, auth);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        for (k, v) in &self.extra_headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                headers.insert(name, val);
            }
        }
        Ok(headers)
    }

    /// 带有限次指数退避重试与取消感知的 JSON POST 执行器。
    async fn post_json<B: Serialize + Sync, R: for<'de> Deserialize<'de>>(
        &self,
        endpoint: &str,
        body: &B,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<R, WebProviderError> {
        let headers = self.build_headers()?;
        let url = format!("{}{endpoint}", self.base_url);

        for attempt in 0..=MAX_RETRY_ATTEMPTS {
            if *cancel.borrow() {
                return Err(WebProviderError::new(
                    &self.id,
                    WebErrorKind::Cancelled,
                    None,
                    "网络请求已取消",
                ));
            }

            let req_fut = self
                .client
                .post(&url)
                .headers(headers.clone())
                .timeout(self.timeout)
                .json(body)
                .send();

            let resp_res = tokio::select! {
                biased;
                _ = wait_cancelled(&mut cancel) => {
                    return Err(WebProviderError::new(
                        &self.id,
                        WebErrorKind::Cancelled,
                        None,
                        "网络请求已取消",
                    ));
                }
                res = req_fut => res,
            };

            let resp = match resp_res {
                Ok(r) => r,
                Err(err) => {
                    let kind = if err.is_timeout() {
                        WebErrorKind::Timeout
                    } else {
                        WebErrorKind::Network
                    };
                    let mapped = WebProviderError::new(
                        &self.id,
                        kind,
                        None,
                        format!("请求 DeepSeek 接口失败: {err}"),
                    );
                    if attempt < MAX_RETRY_ATTEMPTS && mapped.is_retryable() {
                        sleep_backoff(attempt, &mut cancel).await?;
                        continue;
                    }
                    return Err(mapped);
                }
            };

            let status = resp.status().as_u16();
            let raw_text = resp.text().await.unwrap_or_default();
            if (200..300).contains(&status) {
                return serde_json::from_str::<R>(&raw_text).map_err(|e| {
                    WebProviderError::new(
                        &self.id,
                        WebErrorKind::Upstream,
                        Some(status),
                        format!("解析 DeepSeek 响应 JSON 失败: {e}"),
                    )
                });
            }

            let err = classify_deepseek_http_error(&self.id, status, &raw_text);
            if attempt < MAX_RETRY_ATTEMPTS && err.is_retryable() {
                sleep_backoff(attempt, &mut cancel).await?;
                continue;
            }
            return Err(err);
        }

        Err(WebProviderError::new(
            &self.id,
            WebErrorKind::Upstream,
            None,
            "DeepSeek 接口重试耗尽",
        ))
    }
}

/// 【内置内核】【拼装 DeepSeek 查询运算符】将结构化域名、语言与日期过滤参数合并进 `query` 并校验 128 字符上限。
///
/// 参数:
/// - `req`: 归一化搜索请求
///
/// 返回:
/// - 满足 DeepSeek Search API 规范的最终查询字符串
pub fn compose_deepseek_query(req: &WebSearchRequest) -> Result<String, String> {
    let mut parts: Vec<String> = Vec::new();
    let base = req.query.trim();
    if base.is_empty() {
        return Err("搜索关键词 query 不能为空".into());
    }
    parts.push(base.to_string());

    // 1. 站点白名单（多站点用 `OR` 连接，遵循 DeepSeek 官方 `site:a OR site:b` 语法）
    let inc: Vec<String> = req
        .include_domains
        .iter()
        .map(|d| {
            d.trim()
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .trim_end_matches('/')
        })
        .filter(|d| !d.is_empty())
        .map(|d| format!("site:{d}"))
        .collect();
    if !inc.is_empty() {
        parts.push(inc.join(" OR "));
    }

    // 2. 站点黑名单（`-site:example.com`）
    for d in &req.exclude_domains {
        let clean = d
            .trim()
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_end_matches('/');
        if !clean.is_empty() {
            parts.push(format!("-site:{clean}"));
        }
    }

    // 3. 语言与发布日期过滤（`lang:zh,en` / `after:2025-01-01` / `before:2026-06-01`）
    let langs: Vec<&str> = req
        .languages
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !langs.is_empty() {
        parts.push(format!("lang:{}", langs.join(",")));
    }
    if let Some(after) = req
        .after
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("after:{after}"));
    }
    if let Some(before) = req
        .before
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("before:{before}"));
    }

    let composed = parts.join(" ");
    let char_count = composed.chars().count();
    if char_count > MAX_DEEPSEEK_QUERY_CHARS {
        return Err(format!(
            "组合后的 DeepSeek 搜索查询长度为 {char_count} 字符，超过官方上限 {MAX_DEEPSEEK_QUERY_CHARS} 字符，请精简关键词或域名过滤条件"
        ));
    }
    Ok(composed)
}

#[derive(Serialize)]
struct DeepSeekSearchBody {
    query: String,
    count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    ori_question: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    localization: Option<String>,
    need_content: bool,
}

#[derive(Deserialize)]
struct DeepSeekSearchPayload {
    #[serde(default)]
    results: Vec<DeepSeekSearchItem>,
}

#[derive(Deserialize)]
struct DeepSeekSearchItem {
    #[serde(default)]
    rerank_score: Option<f64>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    snippet: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    site_name: Option<String>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    authority: Option<i32>,
}

#[derive(Serialize)]
struct DeepSeekFetchBody {
    url: String,
}

#[derive(Deserialize)]
struct DeepSeekFetchPayload {
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: String,
}

impl WebSearchProvider for DeepSeekWebProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        "DeepSeek Search API"
    }

    fn search<'a>(
        &'a self,
        req: &'a WebSearchRequest,
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<WebSearchResponse, WebProviderError>> {
        Box::pin(async move {
            let query = compose_deepseek_query(req).map_err(|msg| {
                WebProviderError::new(&self.id, WebErrorKind::InvalidRequest, None, msg)
            })?;
            let count = req.count.clamp(1, MAX_DEEPSEEK_RESULT_COUNT);
            let ori_question = req
                .ori_question
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(MAX_DEEPSEEK_QUERY_CHARS).collect::<String>());
            let localization = req
                .localization
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);

            let body = DeepSeekSearchBody {
                query: query.clone(),
                count,
                ori_question,
                localization,
                need_content: req.need_content,
            };

            let payload: DeepSeekSearchPayload =
                self.post_json("/v1/tools/search", &body, cancel).await?;
            let results = payload
                .results
                .into_iter()
                .map(|item| WebSearchItem {
                    title: item.title,
                    url: item.url,
                    snippet: item.snippet,
                    summary: (!item.summary.trim().is_empty()).then_some(item.summary),
                    content: (!item.content.trim().is_empty()).then_some(item.content),
                    site_name: item.site_name.filter(|s| !s.trim().is_empty()),
                    published_at: item.date.filter(|s| !s.trim().is_empty()),
                    score: item.rerank_score,
                    authority: item.authority,
                })
                .collect();

            Ok(WebSearchResponse {
                provider: self.id.clone(),
                query,
                results,
            })
        })
    }
}

impl WebFetchProvider for DeepSeekWebProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        "DeepSeek Fetch API"
    }

    fn fetch<'a>(
        &'a self,
        req: &'a WebFetchRequest,
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<WebFetchResponse, WebProviderError>> {
        Box::pin(async move {
            let validated = validate_fetch_url(&req.url).map_err(|msg| {
                WebProviderError::new(&self.id, WebErrorKind::InvalidRequest, None, msg)
            })?;
            let body = DeepSeekFetchBody {
                url: validated.to_string(),
            };
            let payload: DeepSeekFetchPayload =
                self.post_json("/v1/tools/fetch", &body, cancel).await?;
            let (content, truncated) = truncate_utf8_chars(&payload.content, req.max_chars);

            Ok(WebFetchResponse {
                provider: self.id.clone(),
                url: validated.to_string(),
                title: payload.title,
                content,
                content_type: Some("text/markdown".into()),
                truncated,
            })
        })
    }
}

fn classify_deepseek_http_error(provider: &str, status: u16, raw_body: &str) -> WebProviderError {
    let api_msg = extract_openai_error_message(raw_body);
    let (kind, fallback_hint) = match status {
        400 | 413 => (WebErrorKind::InvalidRequest, "请求参数无效或请求体过大"),
        401 => (WebErrorKind::Auth, "DeepSeek API Key 无效或缺失"),
        402 => (
            WebErrorKind::InsufficientBalance,
            "DeepSeek 账户余额不足，请先充值",
        ),
        403 => (WebErrorKind::Forbidden, "目标网页被安全策略拒绝抓取"),
        404 => (
            WebErrorKind::NotFound,
            "无法提取该网页有效 Markdown 正文（页面不可达、站点限制或不支持的内容类型）",
        ),
        408 => (WebErrorKind::Timeout, "服务端读取请求超时"),
        429 => (
            WebErrorKind::RateLimited,
            "触发 DeepSeek QPS 限流，请稍后重试",
        ),
        500..=599 => (WebErrorKind::Upstream, "DeepSeek 服务端暂时不可用"),
        _ => (WebErrorKind::Upstream, "DeepSeek 接口返回未知错误"),
    };
    let msg = match api_msg {
        Some(detail) => format!("{fallback_hint}: {detail}"),
        None => fallback_hint.to_string(),
    };
    WebProviderError::new(provider, kind, Some(status), msg)
}

fn extract_openai_error_message(raw_body: &str) -> Option<String> {
    let val: Value = serde_json::from_str(raw_body).ok()?;
    val.get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn truncate_utf8_chars(text: &str, max_chars: usize) -> (String, bool) {
    if text.chars().count() <= max_chars {
        return (text.to_string(), false);
    }
    let clipped: String = text.chars().take(max_chars).collect();
    (clipped, true)
}

async fn wait_cancelled(cancel: &mut watch::Receiver<bool>) {
    if *cancel.borrow() {
        return;
    }
    loop {
        if cancel.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
        if *cancel.borrow() {
            return;
        }
    }
}

async fn sleep_backoff(
    attempt: usize,
    cancel: &mut watch::Receiver<bool>,
) -> Result<(), WebProviderError> {
    let delay = Duration::from_millis(350 * (1u64 << attempt));
    tokio::select! {
        biased;
        _ = wait_cancelled(cancel) => Err(WebProviderError::new(
            "deepseek",
            WebErrorKind::Cancelled,
            None,
            "网络请求已取消",
        )),
        () = tokio::time::sleep(delay) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn composes_deepseek_query_operators_and_enforces_128_char_limit() {
        let req = WebSearchRequest {
            query: "DeepSeek V4".into(),
            count: 5,
            ori_question: None,
            localization: None,
            need_content: false,
            include_domains: vec!["github.com".into(), "https://huggingface.co/".into()],
            exclude_domains: vec!["spam.example".into()],
            languages: vec!["zh".into(), "en".into()],
            after: Some("2025-01-01".into()),
            before: Some("2026-12-31".into()),
            extra: BTreeMap::new(),
        };
        let q = compose_deepseek_query(&req).unwrap();
        assert_eq!(
            q,
            "DeepSeek V4 site:github.com OR site:huggingface.co -site:spam.example lang:zh,en after:2025-01-01 before:2026-12-31"
        );

        let too_long = WebSearchRequest {
            query: "超长查询词".repeat(30),
            ..req
        };
        assert!(compose_deepseek_query(&too_long).is_err());
    }
}
