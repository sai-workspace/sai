//! 【内置内核】【多供应商网络路由注册表与运行期控制面】统一管理搜索与抓取供应商实例、
//! 自定义 `WebProviderFactory` 扩展、有序回退链与 `models.json` 热重载感知。

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::watch;

use crate::kernel::agent::runtime_config::SharedRuntimeConfig;

use super::config::{
    DEEPSEEK_PROVIDER_ID, DIRECT_HTTP_PROVIDER_ID, KEENABLE_PROVIDER_ID, WebConfig,
    WebProviderEntry, WebProviderKind,
};
use super::deepseek::DeepSeekWebProvider;
use super::direct_http::DirectHttpFetchProvider;
use super::keenable::KeenableWebProvider;
use super::provider::{
    WebErrorKind, WebFetchProvider, WebFetchRequest, WebFetchResponse, WebProviderError,
    WebProviderFactory, WebSearchProvider, WebSearchRequest, WebSearchResponse,
};

/// 单次供应商尝试记录（用于多供应商回退观测与失败诊断）。
#[derive(Debug, Clone, Serialize)]
pub struct WebAttemptRecord {
    pub provider: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 附带路由尝试轨迹的搜索结果。
#[derive(Debug, Clone)]
pub struct RoutedSearchResult {
    pub response: WebSearchResponse,
    pub attempts: Vec<WebAttemptRecord>,
    pub fallback_used: bool,
}

/// 附带路由尝试轨迹的抓取结果。
#[derive(Debug, Clone)]
pub struct RoutedFetchResult {
    pub response: WebFetchResponse,
    pub attempts: Vec<WebAttemptRecord>,
    pub fallback_used: bool,
}

/// 可扩展多供应商注册表（支持运行时注册新搜索/抓取供应商及工厂）。
#[derive(Clone, Default)]
pub struct WebProviderRegistry {
    config: WebConfig,
    search_providers: BTreeMap<String, Arc<dyn WebSearchProvider>>,
    fetch_providers: BTreeMap<String, Arc<dyn WebFetchProvider>>,
    factories: BTreeMap<String, Arc<dyn WebProviderFactory>>,
}

impl WebProviderRegistry {
    /// 根据 `WebConfig`、可选 `models.json` 既有 DeepSeek 密钥与自定义工厂表构建完整注册表。
    ///
    /// 参数:
    /// - `config`: 生效的 `WebConfig`
    /// - `deepseek_fallback_key`: 来自 `providers.deepseek` 的兜底密钥（未单独配置 `web.providers.deepseek.apiKey` 时自动复用）
    /// - `factories`: 外部注册的自定义 `WebProviderKind::Custom(...)` 工厂映射
    ///
    /// 返回:
    /// - 初始化完成的 [`WebProviderRegistry`]
    pub fn from_config(
        config: WebConfig,
        deepseek_fallback_key: Option<String>,
        factories: BTreeMap<String, Arc<dyn WebProviderFactory>>,
    ) -> Self {
        let mut reg = Self {
            config: config.clone(),
            search_providers: BTreeMap::new(),
            fetch_providers: BTreeMap::new(),
            factories,
        };
        let default_timeout = Duration::from_secs(config.effective_timeout_secs());

        // 1. 注册内置零凭据 `direct_http` 抓取供应商（供显式调用或作为自动回退兜底）
        reg.register_fetch_provider(Arc::new(DirectHttpFetchProvider::new(
            DIRECT_HTTP_PROVIDER_ID,
            default_timeout,
        )));

        // 2. 遍历用户配置的所有供应商条目，按协议类型或自定义工厂动态实例化
        let mut saw_deepseek = false;
        let mut saw_keenable = false;
        for (id, entry) in &config.providers {
            if !entry.enabled {
                continue;
            }
            let timeout = Duration::from_secs(
                entry
                    .timeout_secs
                    .unwrap_or_else(|| config.effective_timeout_secs()),
            );
            match entry.effective_kind(id) {
                WebProviderKind::Deepseek => {
                    if id == DEEPSEEK_PROVIDER_ID {
                        saw_deepseek = true;
                    }
                    let api_key =
                        resolve_deepseek_api_key(Some(entry), deepseek_fallback_key.as_deref());
                    let provider = Arc::new(DeepSeekWebProvider::new(
                        id.clone(),
                        entry.base_url.as_deref(),
                        api_key,
                        entry.headers.clone(),
                        timeout,
                    ));
                    reg.register_search_provider(provider.clone());
                    reg.register_fetch_provider(provider);
                }
                WebProviderKind::Keenable => {
                    if id == KEENABLE_PROVIDER_ID {
                        saw_keenable = true;
                    }
                    if !entry.enabled {
                        continue;
                    }
                    let api_key = resolve_keenable_api_key(Some(entry));
                    let provider = Arc::new(KeenableWebProvider::from_entry(
                        id.clone(),
                        entry,
                        api_key,
                        timeout,
                    ));
                    reg.register_search_provider(provider.clone());
                    reg.register_fetch_provider(provider);
                }
                WebProviderKind::DirectHttp => {
                    reg.register_fetch_provider(Arc::new(DirectHttpFetchProvider::new(
                        id.clone(),
                        timeout,
                    )));
                }
                WebProviderKind::Custom(kind_name) => {
                    if let Some(factory) = reg.factories.get(&kind_name).cloned()
                        && let Ok(built) = factory.build(id, entry, config.effective_timeout_secs())
                    {
                        if let Some(s) = built.search {
                            reg.register_search_provider(s);
                        }
                        if let Some(f) = built.fetch {
                            reg.register_fetch_provider(f);
                        }
                    }
                }
            }
        }

        // 3. 若用户未在 `web.providers` 中显式声明 `deepseek`，默认注册内置 DeepSeek 适配器（自动复用环境变量或模型配置密钥）
        if !saw_deepseek
            && !config
                .providers
                .get(DEEPSEEK_PROVIDER_ID)
                .is_some_and(|e| !e.enabled)
        {
            let api_key = resolve_deepseek_api_key(None, deepseek_fallback_key.as_deref());
            let provider = Arc::new(DeepSeekWebProvider::new(
                DEEPSEEK_PROVIDER_ID,
                None,
                api_key,
                Default::default(),
                default_timeout,
            ));
            reg.register_search_provider(provider.clone());
            reg.register_fetch_provider(provider);
        }

        // 4. 若用户未显式声明 `keenable`，默认注册内置适配器（支持 KEENABLE_API_KEY 或免密钥模式）
        if !saw_keenable
            && !config
                .providers
                .get(KEENABLE_PROVIDER_ID)
                .is_some_and(|e| !e.enabled)
        {
            let api_key = resolve_keenable_api_key(None);
            let provider = Arc::new(KeenableWebProvider::new(
                KEENABLE_PROVIDER_ID,
                None,
                api_key,
                default_timeout,
            ));
            reg.register_search_provider(provider.clone());
            reg.register_fetch_provider(provider);
        }

        reg
    }

    /// 动态注册或覆盖单个搜索供应商实例。
    pub fn register_search_provider(&mut self, provider: Arc<dyn WebSearchProvider>) {
        self.search_providers
            .insert(provider.id().to_string(), provider);
    }

    /// 动态注册或覆盖单个抓取供应商实例。
    pub fn register_fetch_provider(&mut self, provider: Arc<dyn WebFetchProvider>) {
        self.fetch_providers
            .insert(provider.id().to_string(), provider);
    }

    /// 列出当前已注册的全部搜索供应商 ID。
    pub fn search_provider_ids(&self) -> Vec<String> {
        self.search_providers.keys().cloned().collect()
    }

    /// 列出当前已注册的全部抓取供应商 ID。
    pub fn fetch_provider_ids(&self) -> Vec<String> {
        self.fetch_providers.keys().cloned().collect()
    }

    /// 【内置内核】【路由执行网络搜索】支持显式指定供应商，未指定时按默认供应商与有序回退链依次尝试。
    ///
    /// 参数:
    /// - `req`: 归一化搜索请求
    /// - `explicit_provider`: 可选显式指定的供应商 ID（指定时仅调用该供应商，不隐式切换）
    /// - `cancel`: 取消信号监听端
    ///
    /// 返回:
    /// - 成功返回 [`RoutedSearchResult`]，全部失败返回汇总错误文本
    pub async fn search(
        &self,
        req: &WebSearchRequest,
        explicit_provider: Option<&str>,
        cancel: watch::Receiver<bool>,
    ) -> Result<RoutedSearchResult, String> {
        let candidates = self.build_search_candidates(explicit_provider)?;
        let mut attempts: Vec<WebAttemptRecord> = Vec::new();

        for (idx, provider_id) in candidates.iter().enumerate() {
            let Some(provider) = self.search_providers.get(provider_id) else {
                attempts.push(WebAttemptRecord {
                    provider: provider_id.clone(),
                    ok: false,
                    error: Some(format!("未注册搜索供应商 `{provider_id}`")),
                });
                continue;
            };
            match provider.search(req, cancel.clone()).await {
                Ok(response) => {
                    attempts.push(WebAttemptRecord {
                        provider: provider_id.clone(),
                        ok: true,
                        error: None,
                    });
                    return Ok(RoutedSearchResult {
                        response,
                        attempts,
                        fallback_used: idx > 0,
                    });
                }
                Err(err) => {
                    let allow_next = explicit_provider.is_none() && err.allows_fallback();
                    attempts.push(WebAttemptRecord {
                        provider: provider_id.clone(),
                        ok: false,
                        error: Some(err.to_string()),
                    });
                    if !allow_next {
                        return Err(format_attempt_errors(
                            "web_search",
                            &attempts,
                            &self.search_provider_ids(),
                        ));
                    }
                }
            }
        }

        Err(format_attempt_errors(
            "web_search",
            &attempts,
            &self.search_provider_ids(),
        ))
    }

    /// 【内置内核】【路由执行网页抓取】支持显式指定供应商，未指定时按主供应商 -> 回退链 -> `direct_http` 顺序尝试。
    ///
    /// 参数:
    /// - `req`: 归一化抓取请求
    /// - `explicit_provider`: 可选显式指定的抓取供应商 ID
    /// - `cancel`: 取消信号监听端
    ///
    /// 返回:
    /// - 成功返回 [`RoutedFetchResult`]，全部失败返回汇总错误文本
    pub async fn fetch(
        &self,
        req: &WebFetchRequest,
        explicit_provider: Option<&str>,
        cancel: watch::Receiver<bool>,
    ) -> Result<RoutedFetchResult, String> {
        let candidates = self.build_fetch_candidates(explicit_provider)?;
        let mut attempts: Vec<WebAttemptRecord> = Vec::new();

        for (idx, provider_id) in candidates.iter().enumerate() {
            let Some(provider) = self.fetch_providers.get(provider_id) else {
                attempts.push(WebAttemptRecord {
                    provider: provider_id.clone(),
                    ok: false,
                    error: Some(format!("未注册抓取供应商 `{provider_id}`")),
                });
                continue;
            };
            match provider.fetch(req, cancel.clone()).await {
                Ok(response) => {
                    attempts.push(WebAttemptRecord {
                        provider: provider_id.clone(),
                        ok: true,
                        error: None,
                    });
                    return Ok(RoutedFetchResult {
                        response,
                        attempts,
                        fallback_used: idx > 0,
                    });
                }
                Err(err) => {
                    let allow_next = explicit_provider.is_none() && err.allows_fallback();
                    attempts.push(WebAttemptRecord {
                        provider: provider_id.clone(),
                        ok: false,
                        error: Some(err.to_string()),
                    });
                    if !allow_next {
                        return Err(format_attempt_errors(
                            "web_fetch",
                            &attempts,
                            &self.fetch_provider_ids(),
                        ));
                    }
                }
            }
        }

        Err(format_attempt_errors(
            "web_fetch",
            &attempts,
            &self.fetch_provider_ids(),
        ))
    }

    fn build_search_candidates(&self, explicit: Option<&str>) -> Result<Vec<String>, String> {
        if let Some(id) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            if !self.search_providers.contains_key(id) {
                return Err(format!(
                    "未知搜索供应商 `{id}`，当前已注册搜索供应商: [{}]",
                    self.search_provider_ids().join(", ")
                ));
            }
            return Ok(vec![id.to_string()]);
        }
        let mut list = Vec::new();
        let mut seen = HashSet::new();
        for id in std::iter::once(self.config.search_provider.as_str()).chain(
            self.config
                .fallback_search_providers
                .iter()
                .map(String::as_str),
        ) {
            let clean = id.trim();
            if !clean.is_empty() && seen.insert(clean.to_string()) {
                list.push(clean.to_string());
            }
        }
        if list.is_empty() {
            return Err("未配置任何网络搜索供应商".into());
        }
        Ok(list)
    }

    fn build_fetch_candidates(&self, explicit: Option<&str>) -> Result<Vec<String>, String> {
        if let Some(id) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            if !self.fetch_providers.contains_key(id) {
                return Err(format!(
                    "未知抓取供应商 `{id}`，当前已注册抓取供应商: [{}]",
                    self.fetch_provider_ids().join(", ")
                ));
            }
            return Ok(vec![id.to_string()]);
        }
        let mut list = Vec::new();
        let mut seen = HashSet::new();
        for id in std::iter::once(self.config.fetch_provider.as_str()).chain(
            self.config
                .fallback_fetch_providers
                .iter()
                .map(String::as_str),
        ) {
            let clean = id.trim();
            if !clean.is_empty() && seen.insert(clean.to_string()) {
                list.push(clean.to_string());
            }
        }
        if self.config.fallback_to_direct_fetch && seen.insert(DIRECT_HTTP_PROVIDER_ID.to_string())
        {
            list.push(DIRECT_HTTP_PROVIDER_ID.to_string());
        }
        if list.is_empty() {
            return Err("未配置任何网页抓取供应商".into());
        }
        Ok(list)
    }
}

/// 绑定到 `ToolContext` 的运行期网络能力句柄：支持绑定 `SharedRuntimeConfig` 实现 `reload_config` 零重启热更新，
/// 同时支持宿主或测试动态注册自定义搜索/抓取供应商与扩展工厂。
#[derive(Clone)]
pub struct WebRuntime {
    inner: Arc<WebRuntimeInner>,
}

struct WebRuntimeInner {
    shared_config: Option<SharedRuntimeConfig>,
    static_registry: Option<WebProviderRegistry>,
    extra_search: RwLock<BTreeMap<String, Arc<dyn WebSearchProvider>>>,
    extra_fetch: RwLock<BTreeMap<String, Arc<dyn WebFetchProvider>>>,
    factories: RwLock<BTreeMap<String, Arc<dyn WebProviderFactory>>>,
}

impl WebRuntime {
    /// 绑定共享运行时配置构建热感知 `WebRuntime`（生产内核默认路径）。
    pub fn from_shared_config(shared_config: SharedRuntimeConfig) -> Self {
        Self {
            inner: Arc::new(WebRuntimeInner {
                shared_config: Some(shared_config),
                static_registry: None,
                extra_search: RwLock::new(BTreeMap::new()),
                extra_fetch: RwLock::new(BTreeMap::new()),
                factories: RwLock::new(BTreeMap::new()),
            }),
        }
    }

    /// 使用静态构建的 `WebProviderRegistry` 初始化（适用于单测或无共享配置的独立调用）。
    pub fn from_registry(registry: WebProviderRegistry) -> Self {
        Self {
            inner: Arc::new(WebRuntimeInner {
                shared_config: None,
                static_registry: Some(registry),
                extra_search: RwLock::new(BTreeMap::new()),
                extra_fetch: RwLock::new(BTreeMap::new()),
                factories: RwLock::new(BTreeMap::new()),
            }),
        }
    }

    /// 【扩展入口】【动态注册自定义搜索供应商】运行期追加新的搜索供应商（如 Tavily、Exa、Brave、SearXNG）。
    pub fn register_search_provider(&self, provider: Arc<dyn WebSearchProvider>) {
        self.inner
            .extra_search
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(provider.id().to_string(), provider);
    }

    /// 【扩展入口】【动态注册自定义抓取供应商】运行期追加新的网页抓取后端。
    pub fn register_fetch_provider(&self, provider: Arc<dyn WebFetchProvider>) {
        self.inner
            .extra_fetch
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(provider.id().to_string(), provider);
    }

    /// 【扩展入口】【注册自定义供应商工厂】按 `WebProviderKind::Custom(kind)` 动态解析 `models.json -> web.providers`。
    pub fn register_factory(&self, kind: impl Into<String>, factory: Arc<dyn WebProviderFactory>) {
        self.inner
            .factories
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(kind.into(), factory);
    }

    /// 按当前最新配置与扩展插件组装一次可用的 `WebProviderRegistry` 快照。
    pub fn resolve_registry(&self) -> WebProviderRegistry {
        let factories = self
            .inner
            .factories
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut reg = if let Some(shared) = &self.inner.shared_config {
            let cfg = shared.web_config();
            let deepseek_key = shared.with_registry(|r| r.provider_api_key(DEEPSEEK_PROVIDER_ID));
            WebProviderRegistry::from_config(cfg, deepseek_key, factories)
        } else if let Some(static_reg) = &self.inner.static_registry {
            static_reg.clone()
        } else {
            WebProviderRegistry::from_config(WebConfig::default(), None, factories)
        };

        for provider in self
            .inner
            .extra_search
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
        {
            reg.register_search_provider(Arc::clone(provider));
        }
        for provider in self
            .inner
            .extra_fetch
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
        {
            reg.register_fetch_provider(Arc::clone(provider));
        }
        reg
    }
}

/// 按优先级解析 Keenable 密钥：`web.providers.keenable.apiKey` > 环境变量 `KEENABLE_API_KEY`。
/// 返回 `None` 时适配器自动切换免密钥 `/public` 端点。
fn resolve_keenable_api_key(entry: Option<&WebProviderEntry>) -> Option<String> {
    if let Some(key) = entry.and_then(WebProviderEntry::resolve_api_key) {
        return Some(key);
    }
    std::env::var("KEENABLE_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 按优先级解析 DeepSeek Search/Fetch 密钥：
/// `web.providers.deepseek.apiKey` > `DEEPSEEK_SEARCH_API_KEY` > `models.json providers.deepseek.apiKey` > `DEEPSEEK_API_KEY`。
fn resolve_deepseek_api_key(
    entry: Option<&WebProviderEntry>,
    model_registry_key: Option<&str>,
) -> Option<String> {
    if let Some(key) = entry.and_then(WebProviderEntry::resolve_api_key) {
        return Some(key);
    }
    if let Ok(env_key) = std::env::var("DEEPSEEK_SEARCH_API_KEY")
        && !env_key.trim().is_empty()
    {
        return Some(env_key.trim().to_string());
    }
    if let Some(key) = model_registry_key.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(key.to_string());
    }
    std::env::var("DEEPSEEK_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn format_attempt_errors(
    tool_name: &str,
    attempts: &[WebAttemptRecord],
    available: &[String],
) -> String {
    if attempts.is_empty() {
        return format!(
            "{tool_name} 失败：无可用供应商（已注册: [{}]）",
            available.join(", ")
        );
    }
    let details: Vec<String> = attempts
        .iter()
        .filter_map(|a| a.error.as_deref().map(|e| format!("- {}: {e}", a.provider)))
        .collect();
    format!("{tool_name} 失败:\n{}", details.join("\n"))
}

/// 构造一条便捷的未配置错误，供自定义供应商工厂复用。
#[allow(dead_code)]
pub fn not_configured_error(provider: &str, hint: &str) -> WebProviderError {
    WebProviderError::new(provider, WebErrorKind::NotConfigured, None, hint)
}
