//! 【内置内核】【可扩展网络搜索与网页抓取模块】提供多供应商搜索/抓取抽象接口、
//! DeepSeek 官方 `/v1/tools/search` & `/v1/tools/fetch` 适配器、零凭据 SSRF 安全 `direct_http` 抓取器、
//! 有序回退路由注册表以及 `web_search` / `web_fetch` 内置工具。

pub mod config;
pub mod deepseek;
pub mod direct_http;
pub mod keenable;
pub mod provider;
pub mod registry;
pub mod tools;
pub mod url_guard;

pub use config::{
    DEEPSEEK_PROVIDER_ID, DEFAULT_DEEPSEEK_WEB_BASE_URL, DEFAULT_KEENABLE_WEB_BASE_URL,
    DIRECT_HTTP_PROVIDER_ID, KEENABLE_PROVIDER_ID, WebConfig, WebProviderEntry, WebProviderKind,
};
pub use deepseek::DeepSeekWebProvider;
pub use direct_http::DirectHttpFetchProvider;
pub use keenable::{KeenableProviderConfig, KeenableWebProvider};
pub use provider::{
    BuiltWebProvider, WebErrorKind, WebFetchProvider, WebFetchRequest, WebFetchResponse,
    WebProviderError, WebProviderFactory, WebSearchItem, WebSearchProvider, WebSearchRequest,
    WebSearchResponse,
};
pub use registry::{
    RoutedFetchResult, RoutedSearchResult, WebAttemptRecord, WebProviderRegistry, WebRuntime,
};
pub use tools::{WEB_FETCH_TOOL_NAME, WEB_SEARCH_TOOL_NAME, WebFetchTool, WebSearchTool};
