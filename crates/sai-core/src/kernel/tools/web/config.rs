//! 【内置内核】【网络搜索与抓取配置】定义 `agent.json -> web` 的多供应商配置结构：
//! 支持默认搜索/抓取供应商选择、有序回退链、自定义供应商扩展槽（含任意扩展参数 `extra`）以及环境变量 `$VAR` 密钥解析。

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// DeepSeek 官方默认接口基址。
pub const DEFAULT_DEEPSEEK_WEB_BASE_URL: &str = "https://api.deepseek.com";

/// Keenable 官方默认接口基址。
pub const DEFAULT_KEENABLE_WEB_BASE_URL: &str = "https://api.keenable.ai";

/// 内置 DeepSeek 供应商默认注册 ID。
pub const DEEPSEEK_PROVIDER_ID: &str = "deepseek";

/// 内置 Keenable 供应商默认注册 ID。
pub const KEENABLE_PROVIDER_ID: &str = "keenable";

/// 内置直连 HTTP 抓取供应商默认注册 ID。
pub const DIRECT_HTTP_PROVIDER_ID: &str = "direct_http";

/// 单次网络搜索/抓取默认超时时长（秒）。
pub const DEFAULT_WEB_TIMEOUT_SECS: u64 = 30;

/// 网络请求允许配置的最小与最大超时秒数。
pub const MIN_WEB_TIMEOUT_SECS: u64 = 3;
pub const MAX_WEB_TIMEOUT_SECS: u64 = 120;

/// 搜索/抓取供应商协议类型（预留 `custom` 以承载第三方/自定义工厂扩展）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebProviderKind {
    /// DeepSeek 官方 `/v1/tools/search` 与 `/v1/tools/fetch`
    Deepseek,
    /// Keenable 独立索引搜索与网页抓取（`/v1/search` & `/v1/fetch`）
    Keenable,
    /// 内置零凭据 SSRF 安全直连 HTTP 抓取
    DirectHttp,
    /// 通过 `WebProviderFactory` 挂载的第三方或自定义协议类型
    #[serde(untagged)]
    Custom(String),
}

impl WebProviderKind {
    /// 返回规范化后的小写协议标识字符串。
    pub fn as_str(&self) -> &str {
        match self {
            Self::Deepseek => DEEPSEEK_PROVIDER_ID,
            Self::Keenable => KEENABLE_PROVIDER_ID,
            Self::DirectHttp => DIRECT_HTTP_PROVIDER_ID,
            Self::Custom(other) => other.as_str(),
        }
    }
}

/// 单个搜索/抓取供应商的持久化配置项（支持任意供应商私有参数 `extra`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WebProviderEntry {
    /// 供应商协议类型（未显式填写时自动根据配置键名推断，例如键 `deepseek` 推断为 `WebProviderKind::Deepseek`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<WebProviderKind>,
    /// 是否启用该供应商（默认 `true`）
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 可选接口基址覆写（例如自建代理或私有网关）
    #[serde(default, alias = "base_url", skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// 可选 API 密钥（支持明文或 `$ENV_VAR` 环境变量引用）
    #[serde(default, alias = "api_key", skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// 可选额外 HTTP 请求头
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    /// 可选单供应商超时时长覆写（秒）
    #[serde(
        default,
        alias = "timeout_secs",
        skip_serializing_if = "Option::is_none"
    )]
    pub timeout_secs: Option<u64>,
    /// 面向不同搜索供应商的可扩展自定义字段（例如引擎档位、地区码、自定义路由参数等）
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

impl Default for WebProviderEntry {
    fn default() -> Self {
        Self {
            kind: None,
            enabled: true,
            base_url: None,
            api_key: None,
            headers: HashMap::new(),
            timeout_secs: None,
            extra: BTreeMap::new(),
        }
    }
}

impl WebProviderEntry {
    /// 解析生效的供应商协议类型（缺省时依据配置键名自动推断）。
    ///
    /// 参数:
    /// - `id`: 配置映射中的供应商 ID
    ///
    /// 返回:
    /// - 生效的 [`WebProviderKind`]
    pub fn effective_kind(&self, id: &str) -> WebProviderKind {
        if let Some(kind) = &self.kind {
            return kind.clone();
        }
        match id.trim().to_ascii_lowercase().as_str() {
            "deepseek" => WebProviderKind::Deepseek,
            "keenable" => WebProviderKind::Keenable,
            "direct_http" | "direct-http" | "http" => WebProviderKind::DirectHttp,
            other => WebProviderKind::Custom(other.to_string()),
        }
    }

    /// 解析该条目的 API Key（支持 `$ENV_VAR` 引用展开）。
    ///
    /// 返回:
    /// - 解析出非空密钥时返回 `Some(String)`
    pub fn resolve_api_key(&self) -> Option<String> {
        let raw = self.api_key.as_deref()?.trim();
        resolve_secret_value(raw)
    }
}

/// 持久化于 `agent.json -> web` 的网络搜索与抓取总配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WebConfig {
    /// 默认搜索供应商 ID（默认 `"deepseek"`）
    #[serde(default = "default_search_provider", alias = "search_provider")]
    pub search_provider: String,
    /// 默认网页抓取供应商 ID（默认 `"deepseek"`）
    #[serde(default = "default_fetch_provider", alias = "fetch_provider")]
    pub fetch_provider: String,
    /// 有序搜索回退供应商列表（主供应商失败或未配置时按顺序尝试）
    #[serde(
        default,
        alias = "fallback_search_providers",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub fallback_search_providers: Vec<String>,
    /// 有序抓取回退供应商列表
    #[serde(
        default,
        alias = "fallback_fetch_providers",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub fallback_fetch_providers: Vec<String>,
    /// 当主抓取供应商未配置或不可用时，是否自动回退内置 `direct_http` 抓取（默认 `true`）
    #[serde(default = "default_true", alias = "fallback_to_direct_fetch")]
    pub fallback_to_direct_fetch: bool,
    /// 全局默认请求超时秒数（默认 30s，夹紧在 3..=120s）
    #[serde(default = "default_timeout_secs", alias = "timeout_secs")]
    pub timeout_secs: u64,
    /// 按供应商 ID 组织的多供应商配置表（可自由新增自定义搜索供应商条目）
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, WebProviderEntry>,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            search_provider: default_search_provider(),
            fetch_provider: default_fetch_provider(),
            fallback_search_providers: Vec::new(),
            fallback_fetch_providers: Vec::new(),
            fallback_to_direct_fetch: true,
            timeout_secs: default_timeout_secs(),
            providers: BTreeMap::new(),
        }
    }
}

impl WebConfig {
    /// 返回夹紧到安全区间的全局请求超时时长（秒）。
    pub const fn effective_timeout_secs(&self) -> u64 {
        if self.timeout_secs == 0 {
            DEFAULT_WEB_TIMEOUT_SECS
        } else if self.timeout_secs < MIN_WEB_TIMEOUT_SECS {
            MIN_WEB_TIMEOUT_SECS
        } else if self.timeout_secs > MAX_WEB_TIMEOUT_SECS {
            MAX_WEB_TIMEOUT_SECS
        } else {
            self.timeout_secs
        }
    }

    /// 返回可供 `web_search` 选择的全部搜索供应商 ID（内置与已配置自定义项，保持稳定顺序）。
    pub fn available_search_providers(&self) -> Vec<String> {
        let mut ids = vec![
            DEEPSEEK_PROVIDER_ID.to_string(),
            KEENABLE_PROVIDER_ID.to_string(),
        ];
        for (id, entry) in &self.providers {
            if !entry.enabled {
                continue;
            }
            if matches!(entry.effective_kind(id), WebProviderKind::DirectHttp) {
                continue;
            }
            if !ids.iter().any(|existing| existing == id) {
                ids.push(id.clone());
            }
        }
        ids
    }

    /// 返回可供 `web_fetch` 选择的全部抓取供应商 ID（含内置 `direct_http`）。
    pub fn available_fetch_providers(&self) -> Vec<String> {
        let mut ids = vec![
            DEEPSEEK_PROVIDER_ID.to_string(),
            KEENABLE_PROVIDER_ID.to_string(),
            DIRECT_HTTP_PROVIDER_ID.to_string(),
        ];
        for (id, entry) in &self.providers {
            if !entry.enabled {
                continue;
            }
            if !ids.iter().any(|existing| existing == id) {
                ids.push(id.clone());
            }
        }
        ids
    }

    /// 读取指定供应商配置条目；不存在时返回默认空条目。
    pub fn provider_entry(&self, id: &str) -> WebProviderEntry {
        self.providers.get(id).cloned().unwrap_or_default()
    }

    /// 写入指定供应商配置条目（空默认条目会被移除，保持配置精简）。
    pub fn set_provider_entry(&mut self, id: impl Into<String>, entry: WebProviderEntry) {
        let id = id.into();
        if entry == WebProviderEntry::default() {
            self.providers.remove(&id);
        } else {
            self.providers.insert(id, entry);
        }
    }

    /// 规范化默认字段并校验超时区间合法性。
    ///
    /// 返回:
    /// - 合法返回 `Ok(())`，非法返回可读中文错误信息
    pub fn validate(&self) -> Result<(), String> {
        if self.timeout_secs != 0
            && !(MIN_WEB_TIMEOUT_SECS..=MAX_WEB_TIMEOUT_SECS).contains(&self.timeout_secs)
        {
            return Err(format!(
                "web.timeoutSecs 需在 {MIN_WEB_TIMEOUT_SECS}..={MAX_WEB_TIMEOUT_SECS} 秒范围内，当前为 {}",
                self.timeout_secs
            ));
        }
        for (id, entry) in &self.providers {
            if let Some(t) = entry.timeout_secs
                && !(MIN_WEB_TIMEOUT_SECS..=MAX_WEB_TIMEOUT_SECS).contains(&t)
            {
                return Err(format!(
                    "web.providers.{id}.timeoutSecs 需在 {MIN_WEB_TIMEOUT_SECS}..={MAX_WEB_TIMEOUT_SECS} 秒范围内，当前为 {t}"
                ));
            }
        }
        Ok(())
    }
}

/// 展开可选 `$ENV_VAR` 环境变量引用的密钥值。
///
/// 参数:
/// - `raw`: 配置原始字符串
///
/// 返回:
/// - 非空实际密钥字符串，未配置或环境变量缺失返回 `None`
pub fn resolve_secret_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(var_name) = trimmed.strip_prefix('$') {
        let name = var_name.trim_matches(|c| c == '{' || c == '}').trim();
        if name.is_empty() {
            return None;
        }
        return std::env::var(name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
    }
    Some(trimmed.to_string())
}

fn default_true() -> bool {
    true
}

fn default_search_provider() -> String {
    DEEPSEEK_PROVIDER_ID.to_string()
}

fn default_fetch_provider() -> String {
    DEEPSEEK_PROVIDER_ID.to_string()
}

fn default_timeout_secs() -> u64 {
    DEFAULT_WEB_TIMEOUT_SECS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_and_custom_provider_entries_cleanly() {
        let raw = r#"{
            "searchProvider": "deepseek",
            "fetchProvider": "deepseek",
            "fallbackSearchProviders": ["tavily_custom"],
            "timeoutSecs": 45,
            "providers": {
                "deepseek": {
                    "baseUrl": "https://api.deepseek.com",
                    "apiKey": "sk-test"
                },
                "tavily_custom": {
                    "kind": "tavily",
                    "baseUrl": "https://api.tavily.com",
                    "extra": { "search_depth": "advanced" }
                }
            }
        }"#;
        let cfg: WebConfig = serde_json::from_str(raw).unwrap();
        assert!(cfg.validate().is_ok());
        assert_eq!(cfg.effective_timeout_secs(), 45);
        assert_eq!(
            cfg.providers["deepseek"].effective_kind("deepseek"),
            WebProviderKind::Deepseek
        );
        assert_eq!(
            cfg.providers["tavily_custom"].effective_kind("tavily_custom"),
            WebProviderKind::Custom("tavily".into())
        );
        assert_eq!(
            cfg.providers["tavily_custom"].extra["search_depth"],
            Value::String("advanced".into())
        );
    }
}
