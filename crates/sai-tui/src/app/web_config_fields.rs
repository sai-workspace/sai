//! 【知识与能力管理】【Web 网络搜索配置字段元数据与校验规则】定义 `models.json -> web` 全部可配置字段：
//! 默认搜索/抓取供应商、回退链、全局超时，以及 DeepSeek 与 Keenable 的密钥、接口地址和扩展参数。
//! 每个字段提供双语标签、说明、脱敏展示值、原始编辑文本与文本回填/步进/重置逻辑，供 TUI 与测试统一复用。

use serde_json::{Value, json};

use crate::i18n::{UiLang, t};
use crate::kernel::tools::web::config::{
    DEEPSEEK_PROVIDER_ID, DEFAULT_DEEPSEEK_WEB_BASE_URL, DEFAULT_KEENABLE_WEB_BASE_URL,
    DEFAULT_WEB_TIMEOUT_SECS, KEENABLE_PROVIDER_ID, MAX_WEB_TIMEOUT_SECS, MIN_WEB_TIMEOUT_SECS,
    WebConfig, WebProviderEntry,
};

/// Web 配置项的交互类型（决定 `Space` / `←→` / `Enter` 行为与渲染控件）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebFieldKind {
    /// 普通文本（接口地址、供应商名称等）
    Text,
    /// 密钥文本（界面脱敏展示）
    Secret,
    /// 数值输入与步进微调
    Number,
    /// 布尔开关
    Bool,
    /// 可选枚举（左右循环切换）
    Choice,
}

/// `[Web]` 标签页全部可配置字段清单（按全局路由 -> 供应商连接顺序排列）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WebSettingField {
    SearchProvider,
    FetchProvider,
    FallbackSearch,
    FallbackFetch,
    FallbackToDirectFetch,
    TimeoutSecs,
    DeepseekApiKey,
    DeepseekBaseUrl,
    KeenableApiKey,
    KeenableBaseUrl,
    KeenableMode,
    KeenableSnippetMaxLength,
    KeenableModeration,
    KeenableDisableCards,
    KeenableAppTitle,
    KeenableFetchMaxAgeHours,
}

impl WebSettingField {
    /// 左侧列表固定展示顺序。
    pub const ALL: [Self; 16] = [
        Self::SearchProvider,
        Self::FetchProvider,
        Self::FallbackSearch,
        Self::FallbackFetch,
        Self::FallbackToDirectFetch,
        Self::TimeoutSecs,
        Self::DeepseekApiKey,
        Self::DeepseekBaseUrl,
        Self::KeenableApiKey,
        Self::KeenableBaseUrl,
        Self::KeenableMode,
        Self::KeenableSnippetMaxLength,
        Self::KeenableModeration,
        Self::KeenableDisableCards,
        Self::KeenableAppTitle,
        Self::KeenableFetchMaxAgeHours,
    ];

    /// 字段交互类型。
    pub const fn kind(self) -> WebFieldKind {
        match self {
            Self::SearchProvider | Self::FetchProvider | Self::KeenableMode | Self::KeenableModeration => {
                WebFieldKind::Choice
            }
            Self::FallbackToDirectFetch | Self::KeenableDisableCards => WebFieldKind::Bool,
            Self::TimeoutSecs
            | Self::KeenableSnippetMaxLength
            | Self::KeenableFetchMaxAgeHours => WebFieldKind::Number,
            Self::DeepseekApiKey | Self::KeenableApiKey => WebFieldKind::Secret,
            _ => WebFieldKind::Text,
        }
    }

    /// 返回配置项 JSON 路径标识。
    pub const fn json_path(self) -> &'static str {
        match self {
            Self::SearchProvider => "web.searchProvider",
            Self::FetchProvider => "web.fetchProvider",
            Self::FallbackSearch => "web.fallbackSearchProviders",
            Self::FallbackFetch => "web.fallbackFetchProviders",
            Self::FallbackToDirectFetch => "web.fallbackToDirectFetch",
            Self::TimeoutSecs => "web.timeoutSecs",
            Self::DeepseekApiKey => "web.providers.deepseek.apiKey",
            Self::DeepseekBaseUrl => "web.providers.deepseek.baseUrl",
            Self::KeenableApiKey => "web.providers.keenable.apiKey",
            Self::KeenableBaseUrl => "web.providers.keenable.baseUrl",
            Self::KeenableMode => "web.providers.keenable.extra.mode",
            Self::KeenableSnippetMaxLength => "web.providers.keenable.extra.snippetMaxLength",
            Self::KeenableModeration => "web.providers.keenable.extra.moderation",
            Self::KeenableDisableCards => "web.providers.keenable.extra.disableCards",
            Self::KeenableAppTitle => "web.providers.keenable.extra.appTitle",
            Self::KeenableFetchMaxAgeHours => "web.providers.keenable.extra.fetchMaxAgeHours",
        }
    }

    /// 按当前界面语言返回字段标题。
    pub const fn label_styled(self, lang: UiLang) -> &'static str {
        match self {
            Self::SearchProvider => t(lang, "默认搜索供应商", "Default Search Provider"),
            Self::FetchProvider => t(lang, "默认抓取供应商", "Default Fetch Provider"),
            Self::FallbackSearch => t(lang, "搜索回退链", "Search Fallback Chain"),
            Self::FallbackFetch => t(lang, "抓取回退链", "Fetch Fallback Chain"),
            Self::FallbackToDirectFetch => t(lang, "抓取失败回退直连", "Fallback to Direct Fetch"),
            Self::TimeoutSecs => t(lang, "全局超时 (秒)", "Global Timeout (s)"),
            Self::DeepseekApiKey => t(lang, "DeepSeek API Key", "DeepSeek API Key"),
            Self::DeepseekBaseUrl => t(lang, "DeepSeek 接口地址", "DeepSeek Base URL"),
            Self::KeenableApiKey => t(lang, "Keenable API Key", "Keenable API Key"),
            Self::KeenableBaseUrl => t(lang, "Keenable 接口地址", "Keenable Base URL"),
            Self::KeenableMode => t(lang, "Keenable 搜索模式", "Keenable Search Mode"),
            Self::KeenableSnippetMaxLength => {
                t(lang, "Keenable 摘要上限", "Keenable Snippet Max Length")
            }
            Self::KeenableModeration => t(lang, "Keenable 内容过滤", "Keenable Moderation"),
            Self::KeenableDisableCards => t(lang, "Keenable 禁用卡片", "Keenable Disable Cards"),
            Self::KeenableAppTitle => t(lang, "Keenable 免密应用名", "Keenable App Title"),
            Self::KeenableFetchMaxAgeHours => {
                t(lang, "Keenable 抓取缓存时限 (小时)", "Keenable Fetch Max Age (h)")
            }
        }
    }

    /// 按当前界面语言返回分组短标。
    pub const fn group_label_styled(self, lang: UiLang) -> &'static str {
        match self {
            Self::SearchProvider
            | Self::FetchProvider
            | Self::FallbackSearch
            | Self::FallbackFetch
            | Self::FallbackToDirectFetch
            | Self::TimeoutSecs => t(lang, "路由", "Route"),
            Self::DeepseekApiKey | Self::DeepseekBaseUrl => "DeepSeek",
            _ => "Keenable",
        }
    }

    /// 按当前界面语言返回字段说明文案。
    pub const fn description_styled(self, lang: UiLang) -> &'static str {
        match self {
            Self::SearchProvider => t(
                lang,
                "web_search 默认使用的搜索供应商 ID（如 deepseek、keenable 或自定义供应商），可在工具参数中通过 provider 临时覆盖。",
                "Default search provider id for web_search (e.g. deepseek, keenable or a custom provider); can be overridden per call via the provider argument.",
            ),
            Self::FetchProvider => t(
                lang,
                "web_fetch 默认使用的网页抓取供应商 ID（如 deepseek、keenable、direct_http）。",
                "Default fetch provider id for web_fetch (e.g. deepseek, keenable, direct_http).",
            ),
            Self::FallbackSearch => t(
                lang,
                "主搜索供应商失败或未配置时按顺序尝试的回退供应商列表，以逗号分隔（例如 keenable,deepseek）。",
                "Ordered fallback search provider ids separated by commas (e.g. keenable,deepseek), tried when the primary provider fails.",
            ),
            Self::FallbackFetch => t(
                lang,
                "主抓取供应商失败时依次尝试的抓取回退供应商列表，以逗号分隔。",
                "Ordered fallback fetch provider ids separated by commas.",
            ),
            Self::FallbackToDirectFetch => t(
                lang,
                "开启后当所有抓取供应商不可用时自动回退内置零凭据 direct_http 抓取（含 SSRF 防护）。",
                "Automatically fall back to the built-in keyless direct_http fetch (SSRF guarded) when configured fetch providers fail.",
            ),
            Self::TimeoutSecs => t(
                lang,
                "网络搜索与抓取请求的默认超时秒数（范围 3..=120，默认 30）。",
                "Default timeout in seconds for web search/fetch requests (3..=120, default 30).",
            ),
            Self::DeepseekApiKey => t(
                lang,
                "DeepSeek Search/Fetch 密钥，支持明文或 $DEEPSEEK_API_KEY 环境变量引用；留空时回退环境变量与模型供应商密钥。",
                "DeepSeek Search/Fetch API key; supports plain text or $DEEPSEEK_API_KEY. Empty falls back to env and model provider key.",
            ),
            Self::DeepseekBaseUrl => t(
                lang,
                "DeepSeek 接口基址，默认 https://api.deepseek.com。",
                "DeepSeek API base URL, default https://api.deepseek.com.",
            ),
            Self::KeenableApiKey => t(
                lang,
                "Keenable API Key，支持明文或 $KEENABLE_API_KEY 环境变量引用（X-API-Key 认证）；留空自动切换免密钥 /public 端点。",
                "Keenable API key (X-API-Key); supports plain text or $KEENABLE_API_KEY. Empty automatically uses the keyless /public endpoints.",
            ),
            Self::KeenableBaseUrl => t(
                lang,
                "Keenable 接口基址，默认 https://api.keenable.ai。",
                "Keenable API base URL, default https://api.keenable.ai.",
            ),
            Self::KeenableMode => t(
                lang,
                "Keenable 搜索模式：pro（深度检索，默认）或 realtime（低延迟）。",
                "Keenable search mode: pro (deeper retrieval, default) or realtime (low latency).",
            ),
            Self::KeenableSnippetMaxLength => t(
                lang,
                "Keenable 每条结果摘要的最大字符数（180..=10000），留空使用服务端默认长度。",
                "Maximum characters per Keenable result snippet (180..=10000); empty uses the server default.",
            ),
            Self::KeenableModeration => t(
                lang,
                "Keenable 安全过滤级别：留空不过滤、moderate 或 strict。",
                "Keenable moderation level: empty for none, moderate or strict.",
            ),
            Self::KeenableDisableCards => t(
                lang,
                "开启后禁止 Keenable 返回自生成卡片结果，改由普通网页结果替代。",
                "Disable Keenable self-generated cards and replace them with ordinary web pages.",
            ),
            Self::KeenableAppTitle => t(
                lang,
                "免密钥调用 Keenable /public 端点时通过 X-Keenable-Title 发送的应用名称，默认 sai。",
                "App name sent as X-Keenable-Title when calling Keenable keyless /public endpoints; default sai.",
            ),
            Self::KeenableFetchMaxAgeHours => t(
                lang,
                "Keenable 抓取允许使用索引缓存的最大小时数，留空表示不限制缓存年龄。",
                "Maximum age in hours of Keenable indexed page copies for fetch; empty allows any age.",
            ),
        }
    }

    /// 判断字段是否偏离默认配置（用于展示 `*` 定制标记与重置按钮）。
    pub fn is_customized(self, cfg: &WebConfig) -> bool {
        match self {
            Self::SearchProvider => cfg.search_provider != DEEPSEEK_PROVIDER_ID,
            Self::FetchProvider => cfg.fetch_provider != DEEPSEEK_PROVIDER_ID,
            Self::FallbackSearch => !cfg.fallback_search_providers.is_empty(),
            Self::FallbackFetch => !cfg.fallback_fetch_providers.is_empty(),
            Self::FallbackToDirectFetch => !cfg.fallback_to_direct_fetch,
            Self::TimeoutSecs => cfg.timeout_secs != DEFAULT_WEB_TIMEOUT_SECS,
            Self::DeepseekApiKey => cfg
                .provider_entry(DEEPSEEK_PROVIDER_ID)
                .api_key
                .is_some(),
            Self::DeepseekBaseUrl => cfg
                .provider_entry(DEEPSEEK_PROVIDER_ID)
                .base_url
                .as_deref()
                .is_some_and(|u| u != DEFAULT_DEEPSEEK_WEB_BASE_URL),
            Self::KeenableApiKey => cfg.provider_entry(KEENABLE_PROVIDER_ID).api_key.is_some(),
            Self::KeenableBaseUrl => cfg
                .provider_entry(KEENABLE_PROVIDER_ID)
                .base_url
                .as_deref()
                .is_some_and(|u| u != DEFAULT_KEENABLE_WEB_BASE_URL),
            Self::KeenableMode => keenable_extra(cfg, "mode").is_some(),
            Self::KeenableSnippetMaxLength => keenable_extra(cfg, "snippetMaxLength").is_some(),
            Self::KeenableModeration => keenable_extra(cfg, "moderation").is_some(),
            Self::KeenableDisableCards => {
                keenable_extra(cfg, "disableCards").and_then(Value::as_bool) == Some(true)
            }
            Self::KeenableAppTitle => keenable_extra(cfg, "appTitle").is_some(),
            Self::KeenableFetchMaxAgeHours => keenable_extra(cfg, "fetchMaxAgeHours").is_some(),
        }
    }

    /// 返回当前值的紧凑展示文案（密钥已脱敏）。
    pub fn short_value_styled(self, cfg: &WebConfig, lang: UiLang) -> String {
        match self {
            Self::SearchProvider => cfg.search_provider.clone(),
            Self::FetchProvider => cfg.fetch_provider.clone(),
            Self::FallbackSearch => join_or_none(&cfg.fallback_search_providers, lang),
            Self::FallbackFetch => join_or_none(&cfg.fallback_fetch_providers, lang),
            Self::FallbackToDirectFetch => bool_label(cfg.fallback_to_direct_fetch, lang),
            Self::TimeoutSecs => format!("{}s", cfg.effective_timeout_secs()),
            Self::DeepseekApiKey => {
                mask_secret(cfg.provider_entry(DEEPSEEK_PROVIDER_ID).api_key.as_deref(), lang, false)
            }
            Self::DeepseekBaseUrl => cfg
                .provider_entry(DEEPSEEK_PROVIDER_ID)
                .base_url
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_DEEPSEEK_WEB_BASE_URL.to_string()),
            Self::KeenableApiKey => {
                mask_secret(cfg.provider_entry(KEENABLE_PROVIDER_ID).api_key.as_deref(), lang, true)
            }
            Self::KeenableBaseUrl => cfg
                .provider_entry(KEENABLE_PROVIDER_ID)
                .base_url
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_KEENABLE_WEB_BASE_URL.to_string()),
            Self::KeenableMode => {
                keenable_extra(cfg, "mode")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| t(lang, "默认(pro)", "Default (pro)").to_string())
            }
            Self::KeenableSnippetMaxLength => {
                keenable_extra(cfg, "snippetMaxLength")
                    .and_then(Value::as_u64)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| t(lang, "默认", "Default").to_string())
            }
            Self::KeenableModeration => keenable_extra(cfg, "moderation")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| t(lang, "关闭", "Off").to_string()),
            Self::KeenableDisableCards => bool_label(
                keenable_extra(cfg, "disableCards").and_then(Value::as_bool) == Some(true),
                lang,
            ),
            Self::KeenableAppTitle => keenable_extra(cfg, "appTitle")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| "sai".to_string()),
            Self::KeenableFetchMaxAgeHours => {
                keenable_extra(cfg, "fetchMaxAgeHours")
                    .and_then(|v| v.as_f64())
                    .map(|v| format!("{v}h"))
                    .unwrap_or_else(|| t(lang, "不限制", "Unlimited").to_string())
            }
        }
    }

    /// 供内联编辑框回填的原始字符串。
    pub fn raw_edit_text(self, cfg: &WebConfig) -> String {
        match self {
            Self::SearchProvider => cfg.search_provider.clone(),
            Self::FetchProvider => cfg.fetch_provider.clone(),
            Self::FallbackSearch => cfg.fallback_search_providers.join(","),
            Self::FallbackFetch => cfg.fallback_fetch_providers.join(","),
            Self::FallbackToDirectFetch => cfg.fallback_to_direct_fetch.to_string(),
            Self::TimeoutSecs => cfg.timeout_secs.to_string(),
            Self::DeepseekApiKey => cfg
                .provider_entry(DEEPSEEK_PROVIDER_ID)
                .api_key
                .unwrap_or_default(),
            Self::DeepseekBaseUrl => cfg
                .provider_entry(DEEPSEEK_PROVIDER_ID)
                .base_url
                .unwrap_or_default(),
            Self::KeenableApiKey => cfg
                .provider_entry(KEENABLE_PROVIDER_ID)
                .api_key
                .unwrap_or_default(),
            Self::KeenableBaseUrl => cfg
                .provider_entry(KEENABLE_PROVIDER_ID)
                .base_url
                .unwrap_or_default(),
            Self::KeenableMode => extra_string(cfg, "mode").unwrap_or_default(),
            Self::KeenableSnippetMaxLength => extra_string(cfg, "snippetMaxLength").unwrap_or_default(),
            Self::KeenableModeration => extra_string(cfg, "moderation").unwrap_or_default(),
            Self::KeenableDisableCards => {
                (keenable_extra(cfg, "disableCards").and_then(Value::as_bool) == Some(true)).to_string()
            }
            Self::KeenableAppTitle => extra_string(cfg, "appTitle").unwrap_or_default(),
            Self::KeenableFetchMaxAgeHours => {
                extra_string(cfg, "fetchMaxAgeHours").unwrap_or_default()
            }
        }
    }

    /// 将内联编辑框文本解析并写回 `WebConfig`（不落盘）。
    pub fn apply_text(self, cfg: &mut WebConfig, raw: &str) -> Result<(), String> {
        let text = raw.trim();
        match self {
            Self::SearchProvider => {
                if text.is_empty() {
                    return Err("搜索供应商 ID 不能为空".into());
                }
                cfg.search_provider = text.to_string();
            }
            Self::FetchProvider => {
                if text.is_empty() {
                    return Err("抓取供应商 ID 不能为空".into());
                }
                cfg.fetch_provider = text.to_string();
            }
            Self::FallbackSearch => {
                cfg.fallback_search_providers = parse_id_list(text);
            }
            Self::FallbackFetch => {
                cfg.fallback_fetch_providers = parse_id_list(text);
            }
            Self::FallbackToDirectFetch => {
                cfg.fallback_to_direct_fetch = parse_bool_text(text).unwrap_or(false);
            }
            Self::TimeoutSecs => {
                let parsed = if text.is_empty() {
                    DEFAULT_WEB_TIMEOUT_SECS
                } else {
                    text.parse::<u64>()
                        .map_err(|_| "请输入整数秒数（3..=120）".to_string())?
                };
                if parsed != 0 && !(MIN_WEB_TIMEOUT_SECS..=MAX_WEB_TIMEOUT_SECS).contains(&parsed) {
                    return Err(format!(
                        "全局超时需在 {MIN_WEB_TIMEOUT_SECS}..={MAX_WEB_TIMEOUT_SECS} 秒范围内"
                    ));
                }
                cfg.timeout_secs = parsed;
            }
            Self::DeepseekApiKey => set_entry_api_key(cfg, DEEPSEEK_PROVIDER_ID, text),
            Self::DeepseekBaseUrl => set_entry_base_url(cfg, DEEPSEEK_PROVIDER_ID, text)?,
            Self::KeenableApiKey => set_entry_api_key(cfg, KEENABLE_PROVIDER_ID, text),
            Self::KeenableBaseUrl => set_entry_base_url(cfg, KEENABLE_PROVIDER_ID, text)?,
            Self::KeenableMode => {
                let lower = text.to_ascii_lowercase();
                if lower.is_empty() {
                    set_keenable_extra(cfg, "mode", None);
                } else if matches!(lower.as_str(), "pro" | "realtime") {
                    set_keenable_extra(cfg, "mode", Some(Value::String(lower)));
                } else {
                    return Err("可选值：pro / realtime，留空恢复默认".into());
                }
            }
            Self::KeenableSnippetMaxLength => {
                if text.is_empty() || text == "0" {
                    set_keenable_extra(cfg, "snippetMaxLength", None);
                } else {
                    let parsed = text
                        .parse::<u64>()
                        .map_err(|_| "请输入 180..=10000 的整数".to_string())?;
                    if !(180..=10_000).contains(&parsed) {
                        return Err("摘要上限需在 180..=10000 字符范围内".into());
                    }
                    set_keenable_extra(cfg, "snippetMaxLength", Some(json!(parsed)));
                }
            }
            Self::KeenableModeration => {
                let lower = text.to_ascii_lowercase();
                if lower.is_empty() {
                    set_keenable_extra(cfg, "moderation", None);
                } else if matches!(lower.as_str(), "moderate" | "strict") {
                    set_keenable_extra(cfg, "moderation", Some(Value::String(lower)));
                } else {
                    return Err("可选值：moderate / strict，留空关闭".into());
                }
            }
            Self::KeenableDisableCards => {
                let val = parse_bool_text(text).unwrap_or(false);
                set_keenable_extra(cfg, "disableCards", val.then_some(Value::Bool(true)));
            }
            Self::KeenableAppTitle => {
                if text.is_empty() {
                    set_keenable_extra(cfg, "appTitle", None);
                } else {
                    set_keenable_extra(cfg, "appTitle", Some(Value::String(text.to_string())));
                }
            }
            Self::KeenableFetchMaxAgeHours => {
                if text.is_empty() || text == "0" {
                    set_keenable_extra(cfg, "fetchMaxAgeHours", None);
                } else {
                    let parsed = text
                        .parse::<f64>()
                        .map_err(|_| "请输入正数小时（如 24 或 0.5）".to_string())?;
                    if parsed <= 0.0 || !parsed.is_finite() {
                        return Err("缓存时限必须为正数".into());
                    }
                    set_keenable_extra(cfg, "fetchMaxAgeHours", Some(json!(parsed)));
                }
            }
        }
        cfg.validate()
    }

    /// 对布尔/枚举/数值字段执行切换或步进微调（文本与密钥字段返回错误由调用方打开编辑框）。
    pub fn step_adjust(self, cfg: &mut WebConfig, delta: i32, lang: UiLang) -> Result<(), String> {
        match self.kind() {
            WebFieldKind::Bool => {
                let next = match self {
                    Self::FallbackToDirectFetch => {
                        cfg.fallback_to_direct_fetch = !cfg.fallback_to_direct_fetch;
                        cfg.fallback_to_direct_fetch
                    }
                    Self::KeenableDisableCards => {
                        let cur =
                            keenable_extra(cfg, "disableCards").and_then(Value::as_bool) == Some(true);
                        let next = !cur;
                        set_keenable_extra(cfg, "disableCards", next.then_some(Value::Bool(true)));
                        next
                    }
                    _ => false,
                };
                let _ = next;
            }
            WebFieldKind::Choice => match self {
                Self::SearchProvider => {
                    cfg.search_provider =
                        cycle_choice(&cfg.available_search_providers(), &cfg.search_provider, delta);
                }
                Self::FetchProvider => {
                    cfg.fetch_provider =
                        cycle_choice(&cfg.available_fetch_providers(), &cfg.fetch_provider, delta);
                }
                Self::KeenableMode => {
                    let cur = extra_string(cfg, "mode").unwrap_or_else(|| "pro".into());
                    let next = cycle_choice(
                        &["pro".to_string(), "realtime".to_string()],
                        &cur,
                        delta,
                    );
                    set_keenable_extra(cfg, "mode", Some(Value::String(next)));
                }
                Self::KeenableModeration => {
                    let choices = [
                        String::new(),
                        "moderate".to_string(),
                        "strict".to_string(),
                    ];
                    let cur = extra_string(cfg, "moderation").unwrap_or_default();
                    let next = cycle_choice(&choices, &cur, delta);
                    if next.is_empty() {
                        set_keenable_extra(cfg, "moderation", None);
                    } else {
                        set_keenable_extra(cfg, "moderation", Some(Value::String(next)));
                    }
                }
                _ => {}
            },
            WebFieldKind::Number => match self {
                Self::TimeoutSecs => {
                    let cur = cfg.effective_timeout_secs() as i64;
                    let step = if delta.abs() >= 2 { 10 } else { 5 };
                    let next = (cur + i64::from(delta) * step)
                        .clamp(MIN_WEB_TIMEOUT_SECS as i64, MAX_WEB_TIMEOUT_SECS as i64)
                        as u64;
                    cfg.timeout_secs = next;
                }
                Self::KeenableSnippetMaxLength => {
                    let cur = keenable_extra(cfg, "snippetMaxLength")
                        .and_then(Value::as_u64)
                        .unwrap_or(1000) as i64;
                    let next = (cur + i64::from(delta) * 100).clamp(180, 10_000) as u64;
                    set_keenable_extra(cfg, "snippetMaxLength", Some(json!(next)));
                }
                Self::KeenableFetchMaxAgeHours => {
                    let cur = keenable_extra(cfg, "fetchMaxAgeHours")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0);
                    let next = (cur + f64::from(delta)).clamp(0.0, 24.0 * 365.0);
                    if next <= 0.0 {
                        set_keenable_extra(cfg, "fetchMaxAgeHours", None);
                    } else {
                        set_keenable_extra(cfg, "fetchMaxAgeHours", Some(json!(next)));
                    }
                }
                _ => {}
            },
            WebFieldKind::Text | WebFieldKind::Secret => {
                let _ = lang;
            }
        }
        cfg.validate()
    }

    /// 将单个字段恢复为默认值。
    pub fn reset_to_default(self, cfg: &mut WebConfig) {
        match self {
            Self::SearchProvider => cfg.search_provider = DEEPSEEK_PROVIDER_ID.to_string(),
            Self::FetchProvider => cfg.fetch_provider = DEEPSEEK_PROVIDER_ID.to_string(),
            Self::FallbackSearch => cfg.fallback_search_providers.clear(),
            Self::FallbackFetch => cfg.fallback_fetch_providers.clear(),
            Self::FallbackToDirectFetch => cfg.fallback_to_direct_fetch = true,
            Self::TimeoutSecs => cfg.timeout_secs = DEFAULT_WEB_TIMEOUT_SECS,
            Self::DeepseekApiKey => set_entry_api_key(cfg, DEEPSEEK_PROVIDER_ID, ""),
            Self::DeepseekBaseUrl => {
                let _ = set_entry_base_url(cfg, DEEPSEEK_PROVIDER_ID, "");
            }
            Self::KeenableApiKey => set_entry_api_key(cfg, KEENABLE_PROVIDER_ID, ""),
            Self::KeenableBaseUrl => {
                let _ = set_entry_base_url(cfg, KEENABLE_PROVIDER_ID, "");
            }
            Self::KeenableMode => set_keenable_extra(cfg, "mode", None),
            Self::KeenableSnippetMaxLength => set_keenable_extra(cfg, "snippetMaxLength", None),
            Self::KeenableModeration => set_keenable_extra(cfg, "moderation", None),
            Self::KeenableDisableCards => set_keenable_extra(cfg, "disableCards", None),
            Self::KeenableAppTitle => set_keenable_extra(cfg, "appTitle", None),
            Self::KeenableFetchMaxAgeHours => set_keenable_extra(cfg, "fetchMaxAgeHours", None),
        }
    }
}

/// 将密钥脱敏为可展示摘要：`$ENV` 原样展示，明文仅保留首尾少量字符。
pub fn mask_secret(raw: Option<&str>, lang: UiLang, keyless_hint: bool) -> String {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return if keyless_hint {
            t(lang, "免密/环境变量", "Keyless/Env").to_string()
        } else {
            t(lang, "未配置", "Unset").to_string()
        };
    };
    if raw.starts_with('$') {
        return raw.to_string();
    }
    let chars: Vec<char> = raw.chars().collect();
    if chars.len() <= 8 {
        return "*".repeat(chars.len().max(3));
    }
    let head: String = chars.iter().take(4).collect();
    let tail: String = chars.iter().skip(chars.len() - 4).collect();
    format!("{head}…{tail}")
}

fn bool_label(value: bool, lang: UiLang) -> String {
    if value {
        t(lang, "开启", "On").to_string()
    } else {
        t(lang, "关闭", "Off").to_string()
    }
}

fn join_or_none(items: &[String], lang: UiLang) -> String {
    if items.is_empty() {
        t(lang, "无", "None").to_string()
    } else {
        items.join(",")
    }
}

fn parse_id_list(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in text.split([',', '，', ' ', '\n', '\t']) {
        let clean = part.trim();
        if !clean.is_empty() && !out.iter().any(|existing| existing == clean) {
            out.push(clean.to_string());
        }
    }
    out
}

fn parse_bool_text(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" | "" => Some(false),
        _ => None,
    }
}

fn cycle_choice(choices: &[String], current: &str, delta: i32) -> String {
    if choices.is_empty() {
        return current.to_string();
    }
    let idx = choices
        .iter()
        .position(|c| c == current)
        .map(|i| i as i32)
        .unwrap_or(0);
    let len = choices.len() as i32;
    let next = (idx + delta).rem_euclid(len) as usize;
    choices[next].clone()
}

fn keenable_extra<'a>(cfg: &'a WebConfig, key: &str) -> Option<&'a Value> {
    cfg.providers
        .get(KEENABLE_PROVIDER_ID)
        .and_then(|entry| entry.extra.get(key))
}

fn extra_string(cfg: &WebConfig, key: &str) -> Option<String> {
    keenable_extra(cfg, key).and_then(|v| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

fn set_keenable_extra(cfg: &mut WebConfig, key: &str, value: Option<Value>) {
    update_entry(cfg, KEENABLE_PROVIDER_ID, |entry| match value {
        Some(v) => {
            entry.extra.insert(key.to_string(), v);
        }
        None => {
            entry.extra.remove(key);
        }
    });
}

fn set_entry_api_key(cfg: &mut WebConfig, id: &str, raw: &str) {
    let text = raw.trim();
    let value = (!text.is_empty()).then(|| text.to_string());
    update_entry(cfg, id, |entry| entry.api_key = value);
}

fn set_entry_base_url(cfg: &mut WebConfig, id: &str, raw: &str) -> Result<(), String> {
    let text = raw.trim();
    if !text.is_empty() && !text.starts_with("http://") && !text.starts_with("https://") {
        return Err("接口地址必须以 http:// 或 https:// 开头，留空恢复默认".into());
    }
    let value = (!text.is_empty()).then(|| text.trim_end_matches('/').to_string());
    update_entry(cfg, id, |entry| entry.base_url = value);
    Ok(())
}

fn update_entry(cfg: &mut WebConfig, id: &str, f: impl FnOnce(&mut WebProviderEntry)) {
    let mut entry = cfg.provider_entry(id);
    f(&mut entry);
    cfg.set_provider_entry(id, entry);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_keenable_fields_and_masks_secret() {
        let mut cfg = WebConfig::default();
        WebSettingField::KeenableApiKey
            .apply_text(&mut cfg, "keen_secret_token_1234")
            .unwrap();
        assert_eq!(
            cfg.provider_entry(KEENABLE_PROVIDER_ID).api_key.as_deref(),
            Some("keen_secret_token_1234")
        );
        let masked = WebSettingField::KeenableApiKey.short_value_styled(&cfg, UiLang::Zh);
        assert_eq!(masked, "keen…1234");

        WebSettingField::KeenableMode
            .apply_text(&mut cfg, "realtime")
            .unwrap();
        assert_eq!(keenable_extra(&cfg, "mode"), Some(&json!("realtime")));
        WebSettingField::SearchProvider
            .apply_text(&mut cfg, "keenable")
            .unwrap();
        assert_eq!(cfg.search_provider, "keenable");
    }

    #[test]
    fn step_cycles_providers_and_moderation() {
        let mut cfg = WebConfig::default();
        WebSettingField::SearchProvider
            .step_adjust(&mut cfg, 1, UiLang::Zh)
            .unwrap();
        assert_eq!(cfg.search_provider, "keenable");
        WebSettingField::KeenableModeration
            .step_adjust(&mut cfg, 1, UiLang::Zh)
            .unwrap();
        assert_eq!(keenable_extra(&cfg, "moderation"), Some(&json!("moderate")));
        WebSettingField::KeenableModeration
            .step_adjust(&mut cfg, 1, UiLang::Zh)
            .unwrap();
        assert_eq!(keenable_extra(&cfg, "moderation"), Some(&json!("strict")));
        WebSettingField::KeenableModeration
            .step_adjust(&mut cfg, 1, UiLang::Zh)
            .unwrap();
        assert_eq!(keenable_extra(&cfg, "moderation"), None);
    }
}
