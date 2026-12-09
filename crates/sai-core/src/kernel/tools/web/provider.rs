//! 【内置内核】【网络搜索与抓取供应商抽象契约】定义供应商无关的请求/响应数据模型、错误分类、
//! `WebSearchProvider` / `WebFetchProvider` trait 以及面向未来第三方搜索供应商的 `WebProviderFactory` 扩展点。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use crate::kernel::tools::BoxFuture;

use super::config::WebProviderEntry;

/// 归一化网络搜索请求（屏蔽各搜索供应商差异，由具体适配器翻译为对应协议）。
#[derive(Debug, Clone)]
pub struct WebSearchRequest {
    /// 核心检索词（支持具体供应商支持的运算符）
    pub query: String,
    /// 返回结果条数上限
    pub count: u32,
    /// 可选触发本次搜索的用户原始问题（提升 DeepSeek 等引擎的意图理解）
    pub ori_question: Option<String>,
    /// 可选地区定位信息（例如 IP 地址）
    pub localization: Option<String>,
    /// 是否要求同步返回页面正文内容
    pub need_content: bool,
    /// 可选仅限检索的域名白名单
    pub include_domains: Vec<String>,
    /// 可选排除检索的域名黑名单
    pub exclude_domains: Vec<String>,
    /// 可选语言过滤列表（例如 `["zh", "en"]`）
    pub languages: Vec<String>,
    /// 可选起始发布日期过滤（`YYYY` 或 `YYYY-MM-DD`）
    pub after: Option<String>,
    /// 可选截止发布日期过滤（`YYYY` 或 `YYYY-MM-DD`）
    pub before: Option<String>,
    /// 预留给特定供应商的透传扩展参数
    pub extra: BTreeMap<String, Value>,
}

/// 归一化单条搜索命中结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WebSearchItem {
    pub title: String,
    pub url: String,
    pub snippet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<i32>,
}

/// 归一化搜索响应载荷。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebSearchResponse {
    pub provider: String,
    pub query: String,
    pub results: Vec<WebSearchItem>,
}

/// 归一化单页网页抓取请求。
#[derive(Debug, Clone)]
pub struct WebFetchRequest {
    /// 规范校验后的 HTTP/HTTPS 目标 URL
    pub url: String,
    /// 返回正文的最大字符上限
    pub max_chars: usize,
}

/// 归一化单页抓取结果（正文统一为 Markdown 或纯文本）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebFetchResponse {
    pub provider: String,
    pub url: String,
    pub title: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub truncated: bool,
}

/// 供应商错误语义分类（用于区分可重试、可切换回退供应商与不可重试参数错误）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebErrorKind {
    InvalidRequest,
    NotConfigured,
    Auth,
    InsufficientBalance,
    Forbidden,
    NotFound,
    RateLimited,
    Timeout,
    Network,
    Cancelled,
    Upstream,
}

/// 统一供应商调用错误。
#[derive(Debug, Clone)]
pub struct WebProviderError {
    pub provider: String,
    pub kind: WebErrorKind,
    pub status: Option<u16>,
    pub message: String,
}

impl WebProviderError {
    /// 构造一条结构化供应商错误。
    pub fn new(
        provider: impl Into<String>,
        kind: WebErrorKind,
        status: Option<u16>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            kind,
            status,
            message: message.into(),
        }
    }

    /// 该错误是否属于短暂故障，允许同一供应商执行有限次指数退避重试。
    pub const fn is_retryable(&self) -> bool {
        matches!(
            self.kind,
            WebErrorKind::RateLimited
                | WebErrorKind::Timeout
                | WebErrorKind::Network
                | WebErrorKind::Upstream
        )
    }

    /// 该错误是否允许自动切换到回退链中的下一个供应商。
    pub const fn allows_fallback(&self) -> bool {
        !matches!(
            self.kind,
            WebErrorKind::InvalidRequest | WebErrorKind::Cancelled
        )
    }
}

impl fmt::Display for WebProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(code) = self.status {
            write!(f, "[{} HTTP {}] {}", self.provider, code, self.message)
        } else {
            write!(f, "[{}] {}", self.provider, self.message)
        }
    }
}

impl std::error::Error for WebProviderError {}

/// 【扩展接口】【网络搜索供应商】任何第三方搜索引擎（如 DeepSeek、Tavily、Exa、Brave、Zhipu、SearXNG）
/// 实现本 trait 即可无缝接入 `web_search` 与回退路由。
pub trait WebSearchProvider: Send + Sync {
    /// 供应商唯一注册 ID（如 `"deepseek"`、`"tavily"`）
    fn id(&self) -> &str;

    /// 面向日志与响应展示的人类可读名称
    fn display_name(&self) -> &str;

    /// 执行一次网络搜索请求并响应取消信号
    fn search<'a>(
        &'a self,
        req: &'a WebSearchRequest,
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<WebSearchResponse, WebProviderError>>;
}

/// 【扩展接口】【网页抓取供应商】任何网页抓取/正文抽取后端（如 DeepSeek Fetch、Direct HTTP、Tavily Extract、Firecrawl、Jina）
/// 实现本 trait 即可无缝接入 `web_fetch` 与回退路由。
pub trait WebFetchProvider: Send + Sync {
    /// 供应商唯一注册 ID（如 `"deepseek"`、`"direct_http"`）
    fn id(&self) -> &str;

    /// 面向日志与响应展示的人类可读名称
    fn display_name(&self) -> &str;

    /// 抓取单个 URL 并返回 Markdown/纯文本正文
    fn fetch<'a>(
        &'a self,
        req: &'a WebFetchRequest,
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<WebFetchResponse, WebProviderError>>;
}

/// 工厂构建结果（单个供应商可仅提供搜索、仅提供抓取，或同时提供二者）。
#[derive(Default)]
pub struct BuiltWebProvider {
    pub search: Option<Arc<dyn WebSearchProvider>>,
    pub fetch: Option<Arc<dyn WebFetchProvider>>,
}

/// 【扩展接口】【供应商工厂】供宿主或外部插件按 `WebProviderKind::Custom(kind)` 从 `models.json -> web.providers`
/// 动态实例化自定义搜索/抓取供应商，无需修改内核工具实现。
pub trait WebProviderFactory: Send + Sync {
    /// 根据配置条目与全局默认超时秒数构造供应商实例。
    ///
    /// 参数:
    /// - `id`: 配置中声明的供应商 ID
    /// - `entry`: 对应的持久化配置条目（含 `base_url`、`api_key`、`headers`、`extra`）
    /// - `default_timeout_secs`: 全局默认超时秒数
    ///
    /// 返回:
    /// - 构造出的搜索/抓取能力集合或配置错误
    fn build(
        &self,
        id: &str,
        entry: &WebProviderEntry,
        default_timeout_secs: u64,
    ) -> Result<BuiltWebProvider, String>;
}
