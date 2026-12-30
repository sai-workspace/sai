//! 【内置内核】【Keenable 独立搜索索引供应商适配器】对接 Keenable 官方 REST 接口：
//! 1. `POST {base_url}/v1/search` 与 `POST {base_url}/v1/fetch`（携带 `X-API-Key`）；
//! 2. 未配置 API Key 时自动切换到免密钥 `/v1/search/public` 与 `/v1/fetch/public`，并附带 `X-Keenable-Title`；
//! 3. 支持 `mode`、`snippet_max_length`、`moderation`、`disable_cards`、`max_age_hours` 等配置项；
//! 4. 遵循官方重试规范：优先依据错误体 `retryable` / `retry_after_seconds` 决定有限次指数退避，支持实时取消。

use std::collections::HashMap;
use std::time::Duration;

use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use crate::kernel::tools::BoxFuture;

use super::config::{DEFAULT_KEENABLE_WEB_BASE_URL, WebProviderEntry};
use super::provider::{
    WebErrorKind, WebFetchProvider, WebFetchRequest, WebFetchResponse, WebProviderError,
    WebSearchItem, WebSearchProvider, WebSearchRequest, WebSearchResponse,
};
use super::url_guard::validate_fetch_url;

/// Keenable 单次搜索最大返回条数（官方硬限）。
const MAX_KEENABLE_RESULT_COUNT: u32 = 50;

/// Keenable `objective` 字段最大 Unicode 字符数。
const MAX_KEENABLE_OBJECTIVE_CHARS: usize = 1_000;

/// 针对可重试错误的最大重试次数（不含首次请求）。
const MAX_RETRY_ATTEMPTS: usize = 2;

/// 单次退避等待上限，避免服务端返回过长 `Retry-After` 时长时间阻塞会话。
const MAX_RETRY_WAIT: Duration = Duration::from_secs(10);

/// Keenable 供应商运行期配置项（由 `web.providers.keenable` 解析而来）。
#[derive(Debug, Clone)]
pub struct KeenableProviderConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    pub app_title: String,
    pub mode: Option<String>,
    pub snippet_max_length: Option<u32>,
    pub moderation: Option<String>,
    pub disable_cards: bool,
    pub fetch_max_age_hours: Option<f64>,
}

impl Default for KeenableProviderConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_KEENABLE_WEB_BASE_URL.to_string(),
            api_key: None,
            app_title: "sai".to_string(),
            mode: None,
            snippet_max_length: None,
            moderation: None,
            disable_cards: false,
            fetch_max_age_hours: None,
        }
    }
}

impl KeenableProviderConfig {
    /// 从持久化供应商条目解析 Keenable 配置（支持 camelCase 与 snake_case 扩展参数）。
    pub fn from_entry(entry: Option<&WebProviderEntry>, api_key: Option<String>) -> Self {
        let mut cfg = Self {
            api_key,
            ..Self::default()
        };
        let Some(entry) = entry else {
            return cfg;
        };
        if let Some(base) = entry
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.base_url = base.trim_end_matches('/').to_string();
        }
        let extra = &entry.extra;
        if let Some(mode) = extra_str(extra, &["mode"])
            && matches!(mode.as_str(), "pro" | "realtime")
        {
            cfg.mode = Some(mode);
        }
        if let Some(len) = extra_u64(extra, &["snippetMaxLength", "snippet_max_length"])
            && (180..=10_000).contains(&len)
        {
            cfg.snippet_max_length = Some(len as u32);
        }
        if let Some(moderation) = extra_str(extra, &["moderation"])
            && matches!(moderation.as_str(), "moderate" | "strict")
        {
            cfg.moderation = Some(moderation);
        }
        if let Some(cards) = extra_bool(extra, &["disableCards", "disable_cards"]) {
            cfg.disable_cards = cards;
        }
        if let Some(title) = extra_str(extra, &["appTitle", "app_title"]) {
            cfg.app_title = title;
        }
        if let Some(age) = extra_f64(
            extra,
            &["fetchMaxAgeHours", "fetch_max_age_hours", "maxAgeHours"],
        ) && age > 0.0
        {
            cfg.fetch_max_age_hours = Some(age);
        }
        cfg
    }
}

/// Keenable 官方搜索与抓取 REST 客户端适配器。
pub struct KeenableWebProvider {
    id: String,
    config: KeenableProviderConfig,
    extra_headers: HashMap<String, String>,
    timeout: Duration,
    client: reqwest::Client,
}

impl KeenableWebProvider {
    /// 构造默认配置的 Keenable 供应商实例。
    pub fn new(
        id: impl Into<String>,
        base_url: Option<&str>,
        api_key: Option<String>,
        timeout: Duration,
    ) -> Self {
        let mut cfg = KeenableProviderConfig::default();
        if let Some(base) = base_url.map(str::trim).filter(|s| !s.is_empty()) {
            cfg.base_url = base.trim_end_matches('/').to_string();
        }
        cfg.api_key = api_key;
        Self::with_config(id, cfg, HashMap::new(), timeout)
    }

    /// 按完整解析后的配置构造 Keenable 供应商实例。
    pub fn with_config(
        id: impl Into<String>,
        config: KeenableProviderConfig,
        extra_headers: HashMap<String, String>,
        timeout: Duration,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            id: id.into(),
            config,
            extra_headers,
            timeout,
            client,
        }
    }

    /// 按供应商标识与配置条目构造实例。
    pub fn from_entry(
        id: impl Into<String>,
        entry: &WebProviderEntry,
        api_key: Option<String>,
        timeout: Duration,
    ) -> Self {
        let config = KeenableProviderConfig::from_entry(Some(entry), api_key);
        Self::with_config(id, config, entry.headers.clone(), timeout)
    }

    fn endpoint(&self, keyed: &str, keyless: &str) -> String {
        if self.config.api_key.is_some() {
            keyed.to_string()
        } else {
            keyless.to_string()
        }
    }

    fn build_headers(&self) -> Result<HeaderMap, WebProviderError> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        match self.config.api_key.as_deref() {
            Some(key) => {
                let val = HeaderValue::from_str(key).map_err(|e| {
                    WebProviderError::new(
                        &self.id,
                        WebErrorKind::Auth,
                        None,
                        format!("Keenable API Key 包含非法请求头字符: {e}"),
                    )
                })?;
                headers.insert(HeaderName::from_static("x-api-key"), val);
            }
            None => {
                let title = self.config.app_title.trim();
                let title = if title.is_empty() { "sai" } else { title };
                let val = HeaderValue::from_str(title).map_err(|e| {
                    WebProviderError::new(
                        &self.id,
                        WebErrorKind::InvalidRequest,
                        None,
                        format!("Keenable X-Keenable-Title 非法: {e}"),
                    )
                })?;
                headers.insert(HeaderName::from_static("x-keenable-title"), val);
            }
        }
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

    /// 带 Retry-After 感知与取消响应的 JSON POST 执行器。
    async fn post_json<B: Serialize + Sync, R: for<'de> Deserialize<'de>>(
        &self,
        endpoint: &str,
        body: &B,
        mut cancel: watch::Receiver<bool>,
        allow_default_5xx_retry: bool,
    ) -> Result<R, WebProviderError> {
        let headers = self.build_headers()?;
        let url = format!("{}{endpoint}", self.config.base_url);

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
                        format!("请求 Keenable 接口失败: {err}"),
                    );
                    if attempt < MAX_RETRY_ATTEMPTS {
                        sleep_backoff(attempt, None, &self.id, &mut cancel).await?;
                        continue;
                    }
                    return Err(mapped);
                }
            };

            let status = resp.status().as_u16();
            let retry_after = parse_retry_after_header(&resp);
            let raw_text = resp.text().await.unwrap_or_default();
            if (200..300).contains(&status) {
                return serde_json::from_str::<R>(&raw_text).map_err(|e| {
                    WebProviderError::new(
                        &self.id,
                        WebErrorKind::Upstream,
                        Some(status),
                        format!("解析 Keenable 响应 JSON 失败: {e}"),
                    )
                });
            }

            let classified = classify_keenable_http_error(&self.id, status, &raw_text);
            let retryable = classified.retryable.unwrap_or_else(|| {
                status == 408
                    || status == 429
                    || (allow_default_5xx_retry && (500..=599).contains(&status))
            });
            if attempt < MAX_RETRY_ATTEMPTS && retryable && status != 402 {
                let wait = retry_after.or(classified.retry_after_secs);
                if wait.is_some_and(|s| Duration::from_secs(s) > MAX_RETRY_WAIT) {
                    return Err(classified.error);
                }
                sleep_backoff(attempt, wait, &self.id, &mut cancel).await?;
                continue;
            }
            return Err(classified.error);
        }

        Err(WebProviderError::new(
            &self.id,
            WebErrorKind::Upstream,
            None,
            "Keenable 接口重试耗尽",
        ))
    }
}

impl WebSearchProvider for KeenableWebProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        "Keenable Web Search"
    }

    fn search<'a>(
        &'a self,
        req: &'a WebSearchRequest,
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<WebSearchResponse, WebProviderError>> {
        Box::pin(async move {
            let composed = compose_keenable_query(req).map_err(|msg| {
                WebProviderError::new(&self.id, WebErrorKind::InvalidRequest, None, msg)
            })?;
            let objective = req
                .ori_question
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    s.chars()
                        .take(MAX_KEENABLE_OBJECTIVE_CHARS)
                        .collect::<String>()
                });
            let body = KeenableSearchBody {
                query: composed.query.clone(),
                max_results: req.count.clamp(1, MAX_KEENABLE_RESULT_COUNT),
                mode: self.config.mode.clone(),
                site: composed.site,
                exclude_domains: composed.exclude_domains,
                published_after: non_empty(req.after.as_deref()),
                published_before: non_empty(req.before.as_deref()),
                snippet_max_length: self.config.snippet_max_length,
                disable_cards: self.config.disable_cards.then_some(true),
                moderation: self.config.moderation.clone(),
                objective,
            };
            let endpoint = self.endpoint("/v1/search", "/v1/search/public");
            let payload: KeenableSearchPayload =
                self.post_json(&endpoint, &body, cancel, true).await?;
            let results = payload
                .results
                .into_iter()
                .map(|item| WebSearchItem {
                    site_name: host_from_url(&item.url),
                    title: item.title,
                    url: item.url,
                    snippet: item.snippet,
                    summary: None,
                    content: None,
                    published_at: item.published_at.filter(|s| !s.trim().is_empty()),
                    score: None,
                    authority: None,
                })
                .collect();
            Ok(WebSearchResponse {
                provider: self.id.clone(),
                query: composed.query,
                results,
            })
        })
    }
}

impl WebFetchProvider for KeenableWebProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        "Keenable Page Fetch"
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
            let body = KeenableFetchBody {
                urls: vec![validated.to_string()],
                content: KeenableFetchContent {
                    max_chars: req.max_chars.max(1),
                },
                retrieval: self
                    .config
                    .fetch_max_age_hours
                    .map(|max_age_hours| KeenableRetrieval { max_age_hours }),
            };
            let endpoint = self.endpoint("/v1/fetch", "/v1/fetch/public");
            let payload: KeenableFetchPayload =
                self.post_json(&endpoint, &body, cancel, false).await?;
            let item = payload.results.into_iter().next().ok_or_else(|| {
                WebProviderError::new(
                    &self.id,
                    WebErrorKind::Upstream,
                    None,
                    "Keenable 抓取响应缺少 results 条目",
                )
            })?;
            if let Some(err) = item.error {
                let code = err.code.unwrap_or_default();
                let msg = err.message.unwrap_or_else(|| "目标网页无法读取".into());
                let kind = match err.status {
                    Some(400) => WebErrorKind::InvalidRequest,
                    Some(401) => WebErrorKind::Auth,
                    Some(402) => WebErrorKind::InsufficientBalance,
                    Some(403) => WebErrorKind::Forbidden,
                    _ if code.contains("timeout") => WebErrorKind::Timeout,
                    _ => WebErrorKind::NotFound,
                };
                return Err(WebProviderError::new(
                    &self.id,
                    kind,
                    err.status,
                    format!("Keenable 抓取失败（{code}）：{msg}"),
                ));
            }
            let raw_content = item.content.unwrap_or_default();
            let (content, clipped) = truncate_utf8_chars(&raw_content, req.max_chars);
            Ok(WebFetchResponse {
                provider: self.id.clone(),
                url: item.url.unwrap_or_else(|| validated.to_string()),
                title: item.title.unwrap_or_default(),
                content,
                content_type: Some("text/markdown".into()),
                truncated: item.truncated.unwrap_or(false) || clipped,
            })
        })
    }
}

#[derive(Serialize)]
struct KeenableSearchBody {
    query: String,
    max_results: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    site: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    exclude_domains: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    published_after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    published_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snippet_max_length: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disable_cards: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    moderation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    objective: Option<String>,
}

#[derive(Deserialize)]
struct KeenableSearchPayload {
    #[serde(default)]
    results: Vec<KeenableSearchItem>,
}

#[derive(Deserialize)]
struct KeenableSearchItem {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    snippet: String,
    #[serde(default)]
    published_at: Option<String>,
}

#[derive(Serialize)]
struct KeenableFetchBody {
    urls: Vec<String>,
    content: KeenableFetchContent,
    #[serde(skip_serializing_if = "Option::is_none")]
    retrieval: Option<KeenableRetrieval>,
}

#[derive(Serialize)]
struct KeenableFetchContent {
    max_chars: usize,
}

#[derive(Serialize)]
struct KeenableRetrieval {
    max_age_hours: f64,
}

#[derive(Deserialize)]
struct KeenableFetchPayload {
    #[serde(default)]
    results: Vec<KeenableFetchItem>,
}

#[derive(Deserialize)]
struct KeenableFetchItem {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    truncated: Option<bool>,
    #[serde(default)]
    error: Option<KeenableFetchItemError>,
}

#[derive(Deserialize)]
struct KeenableFetchItemError {
    #[serde(default)]
    status: Option<u16>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// Keenable 搜索查询拼装结果：主查询、单站点参数与排除域名列表。
#[derive(Clone)]
struct ComposedKeenableQuery {
    query: String,
    site: Option<String>,
    exclude_domains: Vec<String>,
}

/// 【内置内核】【拼装 Keenable 查询参数】将域名过滤转换为 `site` / `exclude_domains`，
/// 多个包含域名按官方语法追加到 `query` 中。
fn compose_keenable_query(req: &WebSearchRequest) -> Result<ComposedKeenableQuery, String> {
    let mut query = req.query.trim().to_string();
    if query.is_empty() {
        return Err("搜索关键词 query 不能为空".into());
    }
    let include: Vec<String> = req
        .include_domains
        .iter()
        .map(|d| normalize_site_value(d))
        .filter(|d| !d.is_empty())
        .collect();
    let mut site = None;
    if include.len() == 1 {
        site = include.first().cloned();
    } else if include.len() > 1 {
        let expr = include
            .iter()
            .map(|d| format!("site:{d}"))
            .collect::<Vec<_>>()
            .join(" OR ");
        query.push(' ');
        query.push_str(&expr);
    }
    let exclude_domains = req
        .exclude_domains
        .iter()
        .map(|d| normalize_exclude_host(d))
        .filter(|d| !d.is_empty())
        .collect();
    Ok(ComposedKeenableQuery {
        query,
        site,
        exclude_domains,
    })
}

fn normalize_site_value(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    without_scheme
        .trim_end_matches('/')
        .trim_start_matches("www.")
        .to_string()
}

fn normalize_exclude_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host = without_scheme.split('/').next().unwrap_or("");
    host.trim_start_matches("*.")
        .trim_end_matches('/')
        .to_string()
}

fn host_from_url(raw: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(raw.trim()).ok()?;
    let host = parsed.host_str()?;
    Some(host.trim_start_matches("www.").to_string())
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

struct ClassifiedKeenableError {
    error: WebProviderError,
    retryable: Option<bool>,
    retry_after_secs: Option<u64>,
}

fn classify_keenable_http_error(
    provider: &str,
    status: u16,
    raw_body: &str,
) -> ClassifiedKeenableError {
    let parsed: Option<Value> = serde_json::from_str(raw_body).ok();
    let code = parsed
        .as_ref()
        .and_then(|v| v.get("code"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let detail = parsed
        .as_ref()
        .and_then(|v| {
            v.get("message")
                .and_then(Value::as_str)
                .or_else(|| v.get("error").and_then(Value::as_str))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let retryable = parsed
        .as_ref()
        .and_then(|v| v.get("retryable"))
        .and_then(Value::as_bool);
    let retry_after_secs = parsed
        .as_ref()
        .and_then(|v| v.get("retry_after_seconds").or_else(|| v.get("retryAfter")))
        .and_then(Value::as_u64);

    let (kind, hint) = match status {
        400 | 413 => (WebErrorKind::InvalidRequest, "Keenable 请求参数无效"),
        401 => (WebErrorKind::Auth, "Keenable API Key 无效或缺失"),
        402 => (
            WebErrorKind::InsufficientBalance,
            "Keenable 账户余额不足，请先充值",
        ),
        403 => (WebErrorKind::Forbidden, "Keenable 拒绝访问该接口或目标网页"),
        404 => (WebErrorKind::NotFound, "Keenable 未找到请求的资源"),
        408 => (WebErrorKind::Timeout, "Keenable 服务端处理超时"),
        429 if code.as_deref() == Some("public_domain_requires_api_key") => (
            WebErrorKind::NotConfigured,
            "该站点需要通过 Keenable API Key 调用，请配置 apiKey 或环境变量 KEENABLE_API_KEY",
        ),
        429 => (WebErrorKind::RateLimited, "触发 Keenable 限流，请稍后重试"),
        500..=599 => (WebErrorKind::Upstream, "Keenable 服务端暂时不可用"),
        _ => (WebErrorKind::Upstream, "Keenable 接口返回未知错误"),
    };
    let mut message = hint.to_string();
    if let Some(code) = code.as_deref() {
        message.push_str(&format!("（{code}）"));
    }
    if let Some(detail) = detail {
        message.push_str(&format!(": {detail}"));
    }
    ClassifiedKeenableError {
        error: WebProviderError::new(provider, kind, Some(status), message),
        retryable,
        retry_after_secs,
    }
}

fn parse_retry_after_header(resp: &reqwest::Response) -> Option<u64> {
    resp.headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

fn truncate_utf8_chars(text: &str, max_chars: usize) -> (String, bool) {
    if text.chars().count() <= max_chars {
        return (text.to_string(), false);
    }
    let clipped: String = text.chars().take(max_chars).collect();
    (clipped, true)
}

fn extra_str(extra: &std::collections::BTreeMap<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        extra
            .get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    })
}

fn extra_u64(extra: &std::collections::BTreeMap<String, Value>, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| {
        extra.get(*k).and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
    })
}

fn extra_f64(extra: &std::collections::BTreeMap<String, Value>, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| {
        extra.get(*k).and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        })
    })
}

fn extra_bool(extra: &std::collections::BTreeMap<String, Value>, keys: &[&str]) -> Option<bool> {
    keys.iter().find_map(|k| {
        extra
            .get(*k)
            .and_then(|v| v.as_bool().or_else(|| v.as_str().and_then(parse_bool_str)))
    })
}

fn parse_bool_str(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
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
    retry_after_secs: Option<u64>,
    provider: &str,
    cancel: &mut watch::Receiver<bool>,
) -> Result<(), WebProviderError> {
    let delay = retry_after_secs
        .map(Duration::from_secs)
        .unwrap_or_else(|| Duration::from_millis(350 * (1u64 << attempt)));
    let delay = delay.min(MAX_RETRY_WAIT);
    tokio::select! {
        biased;
        _ = wait_cancelled(cancel) => Err(WebProviderError::new(
            provider,
            WebErrorKind::Cancelled,
            None,
            "网络请求已取消",
        )),
        () = tokio::time::sleep(delay) => Ok(()),
    }
}

#[cfg(test)]
#[path = "keenable_tests.rs"]
mod tests;
