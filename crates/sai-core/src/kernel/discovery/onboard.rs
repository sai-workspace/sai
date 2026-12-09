//! 【供应商接入】【常用精选供应商、环境变量检测与本机服务探测】借鉴 `miyu` 的接入体验设计：
//! 提供国内外分列常用供应商清单、环境变量静默检测（仅判存在不读值）、不冲突供应商 ID 推导
//! 与本机推理服务并发探测。

use std::time::Duration;

use super::match_score::derive_provider_id_from_url;
use super::response::parse_models_response;
use super::{ProtocolChoice, normalize_base_url};

/// 常用精选供应商规格定义（内置，无网络即可秒开）。
#[derive(Debug, Clone, Copy)]
pub struct FeaturedProviderSpec {
    pub id: &'static str,
    pub label_zh: &'static str,
    pub label_en: &'static str,
    pub detail_zh: &'static str,
    pub detail_en: &'static str,
    pub badge_zh: &'static str,
    pub badge_en: &'static str,
    pub base_url: &'static str,
    pub protocol: ProtocolChoice,
    pub env_vars: &'static [&'static str],
}

/// 探测到的本机运行中推理服务摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedLocalService {
    pub id: String,
    pub label: String,
    pub base_url: String,
    pub protocol: ProtocolChoice,
    pub model_count: usize,
}

/// 返回按国内外清晰分列的常用精选供应商清单（借鉴 `miyu` `featured.toml` 并保留 Gemini 原生协议）。
pub const fn featured_providers() -> &'static [FeaturedProviderSpec] {
    &[
        FeaturedProviderSpec {
            id: "openai",
            label_zh: "OpenAI 官方",
            label_en: "OpenAI",
            detail_zh: "https://api.openai.com/v1 · Responses 协议",
            detail_en: "https://api.openai.com/v1 · Responses API",
            badge_zh: "官方",
            badge_en: "Official",
            base_url: "https://api.openai.com/v1",
            protocol: ProtocolChoice::OpenAiResponses,
            env_vars: &["OPENAI_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "anthropic",
            label_zh: "Anthropic Claude",
            label_en: "Anthropic Claude",
            detail_zh: "https://api.anthropic.com · Messages 协议（思考与缓存）",
            detail_en: "https://api.anthropic.com · Messages API (thinking & caching)",
            badge_zh: "官方",
            badge_en: "Official",
            base_url: "https://api.anthropic.com",
            protocol: ProtocolChoice::AnthropicMessages,
            env_vars: &["ANTHROPIC_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "google",
            label_zh: "Google Gemini",
            label_en: "Google Gemini",
            detail_zh: "https://generativelanguage.googleapis.com · Gemini 原生协议",
            detail_en: "https://generativelanguage.googleapis.com · Gemini Native API",
            badge_zh: "官方",
            badge_en: "Official",
            base_url: "https://generativelanguage.googleapis.com",
            protocol: ProtocolChoice::GoogleGenerativeAi,
            env_vars: &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "deepseek",
            label_zh: "DeepSeek",
            label_en: "DeepSeek",
            detail_zh: "https://api.deepseek.com/v1 · Chat Completions",
            detail_en: "https://api.deepseek.com/v1 · Chat Completions",
            badge_zh: "官方",
            badge_en: "Official",
            base_url: "https://api.deepseek.com/v1",
            protocol: ProtocolChoice::OpenAiCompletions,
            env_vars: &["DEEPSEEK_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "openrouter",
            label_zh: "OpenRouter",
            label_en: "OpenRouter",
            detail_zh: "https://openrouter.ai/api/v1 · 聚合多模型与思考档位",
            detail_en: "https://openrouter.ai/api/v1 · Multi-model router & reasoning",
            badge_zh: "聚合",
            badge_en: "Router",
            base_url: "https://openrouter.ai/api/v1",
            protocol: ProtocolChoice::OpenAiCompletions,
            env_vars: &["OPENROUTER_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "opencode",
            label_zh: "OpenCode Zen",
            label_en: "OpenCode Zen",
            detail_zh: "https://opencode.ai/zen/v1 · 多协议自动路由",
            detail_en: "https://opencode.ai/zen/v1 · Multi-protocol auto routing",
            badge_zh: "订阅",
            badge_en: "Plan",
            base_url: "https://opencode.ai/zen/v1",
            protocol: ProtocolChoice::Auto,
            env_vars: &["OPENCODE_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "opencode-go",
            label_zh: "OpenCode Go",
            label_en: "OpenCode Go",
            detail_zh: "https://opencode.ai/zen/go/v1 · 多协议自动路由",
            detail_en: "https://opencode.ai/zen/go/v1 · Multi-protocol auto routing",
            badge_zh: "订阅",
            badge_en: "Plan",
            base_url: "https://opencode.ai/zen/go/v1",
            protocol: ProtocolChoice::Auto,
            env_vars: &["OPENCODE_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "moonshotai-cn",
            label_zh: "Moonshot / Kimi 国内版",
            label_en: "Moonshot (China)",
            detail_zh: "https://api.moonshot.cn/v1 · OpenAI 兼容",
            detail_en: "https://api.moonshot.cn/v1 · OpenAI-compatible",
            badge_zh: "国内",
            badge_en: "CN",
            base_url: "https://api.moonshot.cn/v1",
            protocol: ProtocolChoice::OpenAiCompletions,
            env_vars: &["MOONSHOT_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "moonshotai",
            label_zh: "Moonshot / Kimi 国际版",
            label_en: "Moonshot (Global)",
            detail_zh: "https://api.moonshot.ai/v1 · OpenAI 兼容",
            detail_en: "https://api.moonshot.ai/v1 · OpenAI-compatible",
            badge_zh: "国际",
            badge_en: "Global",
            base_url: "https://api.moonshot.ai/v1",
            protocol: ProtocolChoice::OpenAiCompletions,
            env_vars: &["MOONSHOT_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "zhipuai",
            label_zh: "智谱 GLM 国内版",
            label_en: "Zhipu GLM (China)",
            detail_zh: "https://open.bigmodel.cn/api/paas/v4 · OpenAI 兼容",
            detail_en: "https://open.bigmodel.cn/api/paas/v4 · OpenAI-compatible",
            badge_zh: "国内",
            badge_en: "CN",
            base_url: "https://open.bigmodel.cn/api/paas/v4",
            protocol: ProtocolChoice::OpenAiCompletions,
            env_vars: &["ZHIPU_API_KEY", "ZHIPUAI_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "zai",
            label_zh: "Z.AI 国际版",
            label_en: "Z.AI (Global)",
            detail_zh: "https://api.z.ai/api/paas/v4 · OpenAI 兼容",
            detail_en: "https://api.z.ai/api/paas/v4 · OpenAI-compatible",
            badge_zh: "国际",
            badge_en: "Global",
            base_url: "https://api.z.ai/api/paas/v4",
            protocol: ProtocolChoice::OpenAiCompletions,
            env_vars: &["ZAI_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "alibaba-cn",
            label_zh: "通义千问 国内版",
            label_en: "Qwen (China)",
            detail_zh: "https://dashscope.aliyuncs.com/compatible-mode/v1 · OpenAI 兼容",
            detail_en: "https://dashscope.aliyuncs.com/compatible-mode/v1 · OpenAI-compatible",
            badge_zh: "国内",
            badge_en: "CN",
            base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
            protocol: ProtocolChoice::OpenAiCompletions,
            env_vars: &["DASHSCOPE_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "alibaba",
            label_zh: "通义千问 国际版",
            label_en: "Qwen (Global)",
            detail_zh: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1 · OpenAI 兼容",
            detail_en: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1 · OpenAI-compatible",
            badge_zh: "国际",
            badge_en: "Global",
            base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
            protocol: ProtocolChoice::OpenAiCompletions,
            env_vars: &["DASHSCOPE_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "minimax-cn",
            label_zh: "MiniMax 国内版",
            label_en: "MiniMax (China)",
            detail_zh: "https://api.minimaxi.com/v1 · OpenAI 兼容",
            detail_en: "https://api.minimaxi.com/v1 · OpenAI-compatible",
            badge_zh: "国内",
            badge_en: "CN",
            base_url: "https://api.minimaxi.com/v1",
            protocol: ProtocolChoice::OpenAiCompletions,
            env_vars: &["MINIMAX_API_KEY"],
        },
        FeaturedProviderSpec {
            id: "minimax",
            label_zh: "MiniMax 国际版",
            label_en: "MiniMax (Global)",
            detail_zh: "https://api.minimax.io/v1 · OpenAI 兼容",
            detail_en: "https://api.minimax.io/v1 · OpenAI-compatible",
            badge_zh: "国际",
            badge_en: "Global",
            base_url: "https://api.minimax.io/v1",
            protocol: ProtocolChoice::OpenAiCompletions,
            env_vars: &["MINIMAX_API_KEY"],
        },
    ]
}

/// 静默检查一组环境变量中首个已设置且非空的变量名（绝不返回或记录密钥明文）。
///
/// 参数:
/// - `candidates`: 候选环境变量名列表
///
/// 返回:
/// - 首个已设置的环境变量名；均未设置返回 `None`
pub fn detect_env_key(candidates: &[&str]) -> Option<String> {
    for &name in candidates {
        if let Ok(val) = std::env::var(name)
            && !val.trim().is_empty()
        {
            return Some(name.to_string());
        }
    }
    None
}

/// 校验用户输入的供应商 ID 是否满足安全简洁命名规范（字母/数字开头，仅含 ASCII 字母数字与 `-`/`_`）。
pub fn is_valid_provider_id(id: &str) -> bool {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed.len() > 36 {
        return false;
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// 【供应商接入】【推导不冲突供应商 ID】参照 `miyu` `plan::config_id`：
/// 按 Base URL 主机名推导简洁编号，若与已配置供应商重名则自动追加 `-2`、`-3` 后缀。
///
/// 参数:
/// - `base_url`: 目标基础地址
/// - `existing_ids`: 已有供应商 ID 列表
///
/// 返回:
/// - 合法且不与 `existing_ids` 冲突的建议供应商 ID
pub fn suggest_unique_provider_id(base_url: &str, existing_ids: &[String]) -> String {
    let norm = normalize_base_url(base_url);
    let raw_slug = derive_provider_id_from_url(&norm);
    let base = sanitize_provider_slug(&raw_slug);
    if !existing_ids.iter().any(|e| e.eq_ignore_ascii_case(&base)) {
        return base;
    }
    for n in 2..=999usize {
        let candidate = format!("{base}-{n}");
        if !existing_ids
            .iter()
            .any(|e| e.eq_ignore_ascii_case(&candidate))
        {
            return candidate;
        }
    }
    format!("{base}-new")
}

/// 将任意候选标识清洗为合法供应商 ID（小写 ASCII 字母数字及 `-`）。
pub fn sanitize_provider_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if matches!(ch, '-' | '_' | '.') && !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "custom".to_string()
    } else if out.len() > 32 {
        out.truncate(32);
        out.trim_end_matches('-').to_string()
    } else {
        out
    }
}

/// 【供应商接入】【并发探测本机模型服务】仅访问 `127.0.0.1` 常见本地推理端口（不发外网请求），
/// 超时极短（450ms），发现运行中的 Ollama / LM Studio / vLLM / llama.cpp 时返回摘要。
pub async fn detect_local_services() -> Vec<DetectedLocalService> {
    const CANDIDATES: &[(&str, &str, &str)] = &[
        ("ollama", "Ollama", "http://127.0.0.1:11434/v1"),
        ("lmstudio", "LM Studio", "http://127.0.0.1:1234/v1"),
        ("vllm", "vLLM", "http://127.0.0.1:8000/v1"),
        ("llamacpp", "llama.cpp", "http://127.0.0.1:8080/v1"),
    ];
    let Ok(http) = reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(350))
        .timeout(Duration::from_millis(550))
        .no_proxy()
        .build()
    else {
        return Vec::new();
    };

    let (r0, r1, r2, r3) = tokio::join!(
        probe_local_candidate(&http, CANDIDATES[0]),
        probe_local_candidate(&http, CANDIDATES[1]),
        probe_local_candidate(&http, CANDIDATES[2]),
        probe_local_candidate(&http, CANDIDATES[3]),
    );
    [r0, r1, r2, r3].into_iter().flatten().collect()
}

async fn probe_local_candidate(
    http: &reqwest::Client,
    (id, label, base_url): (&str, &str, &str),
) -> Option<DetectedLocalService> {
    let url = format!("{base_url}/models");
    let resp = http
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = resp.text().await.unwrap_or_default();
    let count = parse_models_response(&body, id)
        .map(|parsed| parsed.ids.len())
        .unwrap_or(0);
    Some(DetectedLocalService {
        id: id.to_string(),
        label: label.to_string(),
        base_url: base_url.to_string(),
        protocol: ProtocolChoice::OpenAiCompletions,
        model_count: count,
    })
}
