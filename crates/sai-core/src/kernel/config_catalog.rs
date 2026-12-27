//! 【内置内核】【内置模型基线目录】维护主流供应商开箱即用的模型规格与默认定价，
//! 独立拆出以保持 `config.rs` 精简清晰。

use super::ai::{CacheRetention, ModelCost, ModelSpec, ThinkingLevel, WireApi};

/// 按供应商与线协议推导默认基础请求地址（优先读取对应环境变量）。
///
/// 参数:
/// - `provider`: 供应商标识
/// - `api`: 目标线协议
///
/// 返回:
/// - 规范化后的默认 `base_url`
pub(super) fn default_base_url_for(provider: &str, api: WireApi) -> String {
    match (provider.to_ascii_lowercase().as_str(), api) {
        ("anthropic", _) | (_, WireApi::AnthropicMessages) => std::env::var("ANTHROPIC_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "https://api.anthropic.com".into()),
        ("google" | "gemini", _) | (_, WireApi::GoogleGenerativeAi) => {
            std::env::var("GEMINI_BASE_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "https://generativelanguage.googleapis.com".into())
        }
        ("deepseek", _) => "https://api.deepseek.com/v1".into(),
        ("openrouter", _) => "https://openrouter.ai/api/v1".into(),
        _ => std::env::var("OPENAI_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "https://api.openai.com/v1".into()),
    }
}

/// 内置主流模型基线目录（环境变量就绪即可零配置调用，亦可由 `models.json` 任意扩充）。
pub(super) fn builtin_catalog() -> Vec<ModelSpec> {
    let anthropic_url = default_base_url_for("anthropic", WireApi::AnthropicMessages);
    let openai_url = default_base_url_for("openai", WireApi::OpenAiResponses);
    let gemini_url = default_base_url_for("google", WireApi::GoogleGenerativeAi);
    let deepseek_url = default_base_url_for("deepseek", WireApi::OpenAiCompletions);
    let openrouter_url = default_base_url_for("openrouter", WireApi::OpenAiCompletions);

    vec![
        ModelSpec {
            id: "claude-sonnet-4-6".into(),
            name: "Claude Sonnet 4.6".into(),
            provider: "anthropic".into(),
            api: WireApi::AnthropicMessages,
            base_url: anthropic_url.clone(),
            api_key_env: Some("ANTHROPIC_API_KEY".into()),
            api_key_literal: None,
            request: Default::default(),
            reasoning: true,
            thinking_levels: vec![
                ThinkingLevel::Off,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
                ThinkingLevel::Max,
            ],
            supports_images: true,
            context_window: 200_000,
            context_limit: None,
            max_tokens: 16_384,
            cost: ModelCost {
                input: 3.0,
                output: 15.0,
                cache_read: 0.3,
                cache_write: 3.75,
            },
            cache_retention: CacheRetention::Short,
        },
        ModelSpec {
            id: "claude-opus-4-6".into(),
            name: "Claude Opus 4.6".into(),
            provider: "anthropic".into(),
            api: WireApi::AnthropicMessages,
            base_url: anthropic_url,
            api_key_env: Some("ANTHROPIC_API_KEY".into()),
            api_key_literal: None,
            request: Default::default(),
            reasoning: true,
            thinking_levels: vec![
                ThinkingLevel::Off,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
                ThinkingLevel::Max,
            ],
            supports_images: true,
            context_window: 200_000,
            context_limit: None,
            max_tokens: 16_384,
            cost: ModelCost {
                input: 15.0,
                output: 75.0,
                cache_read: 1.5,
                cache_write: 18.75,
            },
            cache_retention: CacheRetention::Short,
        },
        ModelSpec {
            id: "gpt-5".into(),
            name: "GPT-5".into(),
            provider: "openai".into(),
            api: WireApi::OpenAiResponses,
            base_url: openai_url.clone(),
            api_key_env: Some("OPENAI_API_KEY".into()),
            api_key_literal: None,
            request: Default::default(),
            reasoning: true,
            thinking_levels: vec![
                ThinkingLevel::Off,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
                ThinkingLevel::Max,
            ],
            supports_images: true,
            context_window: 256_000,
            context_limit: None,
            max_tokens: 16_384,
            cost: ModelCost {
                input: 1.25,
                output: 10.0,
                cache_read: 0.125,
                cache_write: 0.0,
            },
            cache_retention: CacheRetention::Short,
        },
        ModelSpec {
            id: "gpt-4.1".into(),
            name: "GPT-4.1".into(),
            provider: "openai".into(),
            api: WireApi::OpenAiCompletions,
            base_url: openai_url,
            api_key_env: Some("OPENAI_API_KEY".into()),
            api_key_literal: None,
            request: Default::default(),
            reasoning: false,
            thinking_levels: Vec::new(),
            supports_images: true,
            context_window: 1_000_000,
            context_limit: None,
            max_tokens: 16_384,
            cost: ModelCost {
                input: 2.0,
                output: 8.0,
                cache_read: 0.5,
                cache_write: 0.0,
            },
            cache_retention: CacheRetention::Short,
        },
        ModelSpec {
            id: "gemini-2.5-pro".into(),
            name: "Gemini 2.5 Pro".into(),
            provider: "google".into(),
            api: WireApi::GoogleGenerativeAi,
            base_url: gemini_url.clone(),
            api_key_env: Some("GEMINI_API_KEY".into()),
            api_key_literal: None,
            request: Default::default(),
            reasoning: true,
            thinking_levels: vec![
                ThinkingLevel::Off,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
                ThinkingLevel::Max,
            ],
            supports_images: true,
            context_window: 1_000_000,
            context_limit: None,
            max_tokens: 16_384,
            cost: ModelCost {
                input: 1.25,
                output: 10.0,
                cache_read: 0.31,
                cache_write: 0.0,
            },
            cache_retention: CacheRetention::Short,
        },
        ModelSpec {
            id: "gemini-2.5-flash".into(),
            name: "Gemini 2.5 Flash".into(),
            provider: "google".into(),
            api: WireApi::GoogleGenerativeAi,
            base_url: gemini_url,
            api_key_env: Some("GEMINI_API_KEY".into()),
            api_key_literal: None,
            request: Default::default(),
            reasoning: true,
            thinking_levels: vec![
                ThinkingLevel::Off,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
                ThinkingLevel::Max,
            ],
            supports_images: true,
            context_window: 1_000_000,
            context_limit: None,
            max_tokens: 16_384,
            cost: ModelCost {
                input: 0.15,
                output: 0.6,
                cache_read: 0.0375,
                cache_write: 0.0,
            },
            cache_retention: CacheRetention::Short,
        },
        ModelSpec {
            id: "deepseek-reasoner".into(),
            name: "DeepSeek Reasoner".into(),
            provider: "deepseek".into(),
            api: WireApi::OpenAiCompletions,
            base_url: deepseek_url.clone(),
            api_key_env: Some("DEEPSEEK_API_KEY".into()),
            api_key_literal: None,
            request: Default::default(),
            reasoning: true,
            thinking_levels: vec![
                ThinkingLevel::Off,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
            ],
            supports_images: false,
            context_window: 128_000,
            context_limit: None,
            max_tokens: 8_192,
            cost: ModelCost {
                input: 0.55,
                output: 2.19,
                cache_read: 0.14,
                cache_write: 0.0,
            },
            cache_retention: CacheRetention::Short,
        },
        ModelSpec {
            id: "deepseek-chat".into(),
            name: "DeepSeek Chat".into(),
            provider: "deepseek".into(),
            api: WireApi::OpenAiCompletions,
            base_url: deepseek_url,
            api_key_env: Some("DEEPSEEK_API_KEY".into()),
            api_key_literal: None,
            request: Default::default(),
            reasoning: false,
            thinking_levels: Vec::new(),
            supports_images: false,
            context_window: 128_000,
            context_limit: None,
            max_tokens: 8_192,
            cost: ModelCost {
                input: 0.27,
                output: 1.1,
                cache_read: 0.07,
                cache_write: 0.0,
            },
            cache_retention: CacheRetention::Short,
        },
        ModelSpec {
            id: "anthropic/claude-sonnet-4.6".into(),
            name: "OpenRouter Claude Sonnet 4.6".into(),
            provider: "openrouter".into(),
            api: WireApi::OpenAiCompletions,
            base_url: openrouter_url,
            api_key_env: Some("OPENROUTER_API_KEY".into()),
            api_key_literal: None,
            request: Default::default(),
            reasoning: true,
            thinking_levels: vec![
                ThinkingLevel::Off,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
                ThinkingLevel::Max,
            ],
            supports_images: true,
            context_window: 200_000,
            context_limit: None,
            max_tokens: 16_384,
            cost: ModelCost {
                input: 3.0,
                output: 15.0,
                cache_read: 0.3,
                cache_write: 3.75,
            },
            cache_retention: CacheRetention::Short,
        },
    ]
}
