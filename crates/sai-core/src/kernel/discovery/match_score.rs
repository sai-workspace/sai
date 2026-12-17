//! 【供应商接入】【模型匹配与启发式推断】参考 `sai` 实现跨目录候选 ID 匹配打分、
//! 官方供应商加权、思考变体归一化排序以及离线环境下的模型能力启发式补全。

use serde_json::Value;

use crate::kernel::ai::{ModelCost, ThinkingLevel, WireApi};

/// 单个模型合并过程中的中间元数据快照。
#[derive(Debug, Clone, Default)]
pub struct ModelMetadataPatch {
    pub display_name: Option<String>,
    pub provider_family: String,
    pub api: Option<WireApi>,
    pub base_url: Option<String>,
    pub is_non_chat: Option<bool>,
    pub context_window: Option<u64>,
    pub max_tokens: Option<u32>,
    pub reasoning: Option<bool>,
    pub thinking_levels: Vec<ThinkingLevel>,
    pub supports_images: Option<bool>,
    pub supports_tools: Option<bool>,
    pub cost: Option<ModelCost>,
}

/// 生成用于跨目录匹配的去重小写候选模型 ID 列表。
///
/// 参数:
/// - `model`: 原始模型 ID
///
/// 返回:
/// - 去重排序后的候选列表
pub fn model_id_candidates(model: &str) -> Vec<String> {
    let trimmed = model.trim().to_ascii_lowercase();
    let mut candidates = vec![trimmed.clone()];
    if let Some((_, bare)) = trimmed.split_once('/')
        && !bare.is_empty()
    {
        candidates.push(bare.to_string());
    }
    if let Some((bare, _)) = trimmed.rsplit_once(':')
        && !bare.is_empty()
    {
        candidates.push(bare.to_string());
    }
    candidates.sort();
    candidates.dedup();
    candidates
}

/// 计算本地候选 ID 集与公开目录远端模型 ID 的匹配分值（越高越优先）。
///
/// 参数:
/// - `candidates`: 本地候选 ID 切片
/// - `remote`: 公开目录中的模型 ID
///
/// 返回:
/// - 命中时返回匹配分值，未命中返回 `None`
pub fn match_score(candidates: &[String], remote: &str) -> Option<usize> {
    let remote = remote.trim().to_ascii_lowercase();
    if remote.is_empty() {
        return None;
    }
    let remote_bare = remote
        .rsplit_once('/')
        .map(|(_, bare)| bare)
        .unwrap_or(remote.as_str());
    let mut best = 0usize;
    for candidate in candidates {
        if candidate == &remote {
            best = best.max(300);
            continue;
        }
        if candidate == remote_bare {
            best = best.max(250);
            continue;
        }
        if remote.ends_with(&format!("/{candidate}")) {
            best = best.max(220);
            continue;
        }
        if candidate.ends_with(&format!("/{remote_bare}")) {
            best = best.max(200);
            continue;
        }
        if (remote_bare.starts_with(candidate) || candidate.starts_with(remote_bare))
            && candidate.len() >= 8
            && remote_bare.len() >= 8
        {
            best = best.max(120);
        }
    }
    (best > 0).then_some(best)
}

/// 在匹配分数相同时优先官方模型族供应商条目，避免聚合代理数据覆盖官方定义。
pub fn rank_catalog_match(score: usize, provider: &str) -> usize {
    score.saturating_mul(10) + official_provider_bonus(provider)
}

fn official_provider_bonus(provider: &str) -> usize {
    match provider.trim().to_ascii_lowercase().as_str() {
        "openai" | "anthropic" | "google" | "google-vertex" | "deepseek" | "alibaba"
        | "alibaba-cn" | "qwen" | "dashscope" | "zhipuai" | "moonshotai" | "moonshot"
        | "mistral" | "meta" | "xai" | "cohere" | "perplexity" | "minimax" | "bytedance"
        | "tencent" | "baidu" | "stepfun" | "groq" | "togetherai" | "fireworks-ai" => 9,
        "alibaba-token-plan"
        | "alibaba-token-plan-cn"
        | "alibaba-coding-plan"
        | "alibaba-coding-plan-cn" => 7,
        "openrouter" | "llmgateway" | "helicone" | "nano-gpt" | "poe" | "cloudflare-ai-gateway" => {
            2
        }
        _ => 4,
    }
}

/// 将外部目录/供应商枚举的思考强度字符串映射为统一 `ThinkingLevel`。
pub fn map_catalog_thinking_level(raw: &str) -> Option<ThinkingLevel> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "none" | "disabled" => Some(ThinkingLevel::Off),
        "minimal" | "min" => Some(ThinkingLevel::Minimal),
        "low" => Some(ThinkingLevel::Low),
        "medium" | "med" | "default" => Some(ThinkingLevel::Medium),
        "high" => Some(ThinkingLevel::High),
        "xhigh" | "extra_high" | "extra-high" => Some(ThinkingLevel::XHigh),
        "max" => Some(ThinkingLevel::Max),
        _ => None,
    }
}

/// 按强度升序对思考变体列表去重排序。
pub fn sort_thinking_levels(mut levels: Vec<ThinkingLevel>) -> Vec<ThinkingLevel> {
    let order = ThinkingLevel::all();
    levels.sort_by_key(|lvl| order.iter().position(|o| o == lvl).unwrap_or(usize::MAX));
    levels.dedup();
    levels
}

/// 参考 `sai` 从 `models.dev` 的 `reasoning_options` 数组解析支持的思考变体集合。
pub fn thinking_levels_from_reasoning_options(options: &Value) -> Vec<ThinkingLevel> {
    let Some(items) = options.as_array() else {
        return Vec::new();
    };
    let mut levels: Vec<ThinkingLevel> = Vec::new();
    for item in items {
        match item.get("type").and_then(Value::as_str) {
            // 按预算 Token 自由调节的模型开放全部档位（返回空表示不作截断限制）
            Some("budget_tokens") => return Vec::new(),
            Some("toggle") => levels.push(ThinkingLevel::Off),
            _ => {
                if let Some(values) = item.get("values").and_then(Value::as_array) {
                    for val in values {
                        if let Some(lvl) = val.as_str().and_then(map_catalog_thinking_level) {
                            levels.push(lvl);
                        }
                    }
                }
            }
        }
    }
    sort_thinking_levels(levels)
}

/// 根据 Base URL 与供应商标识自动推断最合适的线协议。
///
/// 参数:
/// - `base_url`: 规范化后的基础地址
/// - `provider_id`: 供应商标识
///
/// 返回:
/// - 推断出的 `WireApi`
pub fn infer_wire_api(base_url: &str, provider_id: &str) -> WireApi {
    let url = base_url.to_ascii_lowercase();
    let prov = provider_id.to_ascii_lowercase();
    if url.contains("anthropic.com") || prov == "anthropic" || prov.contains("claude") {
        return WireApi::AnthropicMessages;
    }
    if url.contains("generativelanguage.googleapis.com") || prov == "google" || prov == "gemini" {
        return WireApi::GoogleGenerativeAi;
    }
    if url.contains("api.openai.com") || prov == "openai" {
        return WireApi::OpenAiResponses;
    }
    WireApi::OpenAiCompletions
}

/// 从 URL 主机名推导默认的简洁供应商 ID（如 `api.deepseek.com` -> `deepseek`）。
pub fn derive_provider_id_from_url(base_url: &str) -> String {
    let trimmed = base_url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host_port = without_scheme.split('/').next().unwrap_or("");
    let host = host_port
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if host.is_empty() {
        return "custom".into();
    }
    if host == "localhost" || host == "127.0.0.1" {
        return "local".into();
    }
    let lower_full = trimmed.to_ascii_lowercase();
    if (host == "opencode.ai" || host.ends_with(".opencode.ai"))
        && (lower_full.contains("/go/") || lower_full.ends_with("/go"))
    {
        return "opencode-go".into();
    }
    let parts: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    let core = match parts.as_slice() {
        ["api", mid, ..] | ["llm", mid, ..] | ["ai", mid, ..] => *mid,
        [first, _tld] => *first,
        [_, mid, _tld] => *mid,
        [first, ..] => *first,
        [] => "custom",
    };
    let clean: String = core
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if clean.is_empty() {
        "custom".into()
    } else {
        clean
    }
}

/// 判断模型 ID 是否明显属于非对话/编码用途（用于接入列表默认不勾选）。
pub fn is_non_chat_model(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    [
        "embedding",
        "embed-",
        "whisper",
        "tts-",
        "dall-e",
        "moderation",
        "rerank",
        "text-moderation",
        "omni-moderation",
        "babbage",
        "davinci",
        "transcribe",
        "realtime",
        "image-generation",
        "imagen",
        "veo-",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

/// 当供应商未返回且公开目录均未命中（或离线）时，按常见模型族提供保守的启发式默认值。
pub fn infer_heuristic_metadata(model_id: &str) -> ModelMetadataPatch {
    let lower = model_id.to_ascii_lowercase();
    let bare = lower.rsplit_once('/').map(|(_, b)| b).unwrap_or(&lower);

    if bare.contains("claude") {
        let reasoning = bare.contains("3-7")
            || bare.contains("3.7")
            || bare.contains("claude-4")
            || bare.contains("sonnet-4")
            || bare.contains("opus-4")
            || bare.contains("haiku-4");
        let thinking_levels = if reasoning {
            vec![
                ThinkingLevel::Off,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
                ThinkingLevel::Max,
            ]
        } else {
            Vec::new()
        };
        return ModelMetadataPatch {
            provider_family: "anthropic".into(),
            context_window: Some(200_000),
            max_tokens: Some(16_384),
            reasoning: Some(reasoning),
            thinking_levels,
            supports_images: Some(true),
            supports_tools: Some(true),
            ..ModelMetadataPatch::default()
        };
    }

    if bare.contains("gpt-5")
        || bare.starts_with("o1")
        || bare.starts_with("o3")
        || bare.starts_with("o4")
        || bare.contains("-o1")
        || bare.contains("-o3")
        || bare.contains("-o4")
    {
        return ModelMetadataPatch {
            provider_family: "openai".into(),
            context_window: Some(if bare.contains("gpt-5") {
                256_000
            } else {
                200_000
            }),
            max_tokens: Some(16_384),
            reasoning: Some(true),
            thinking_levels: vec![
                ThinkingLevel::Off,
                ThinkingLevel::Minimal,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
            ],
            supports_images: Some(true),
            supports_tools: Some(true),
            ..ModelMetadataPatch::default()
        };
    }

    if bare.starts_with("gpt-4.1") {
        return ModelMetadataPatch {
            provider_family: "openai".into(),
            context_window: Some(1_000_000),
            max_tokens: Some(16_384),
            reasoning: Some(false),
            supports_images: Some(true),
            supports_tools: Some(true),
            ..ModelMetadataPatch::default()
        };
    }

    if bare.starts_with("gpt-4o") || bare.starts_with("gpt-4") {
        return ModelMetadataPatch {
            provider_family: "openai".into(),
            context_window: Some(128_000),
            max_tokens: Some(16_384),
            reasoning: Some(false),
            supports_images: Some(true),
            supports_tools: Some(true),
            ..ModelMetadataPatch::default()
        };
    }

    if bare.contains("gemini") {
        let reasoning = bare.contains("2.5") || bare.contains("3") || bare.contains("thinking");
        let thinking_levels = if reasoning {
            vec![
                ThinkingLevel::Off,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
                ThinkingLevel::Max,
            ]
        } else {
            Vec::new()
        };
        return ModelMetadataPatch {
            provider_family: "google".into(),
            context_window: Some(1_000_000),
            max_tokens: Some(16_384),
            reasoning: Some(reasoning),
            thinking_levels,
            supports_images: Some(true),
            supports_tools: Some(true),
            ..ModelMetadataPatch::default()
        };
    }

    if bare.contains("deepseek") {
        let reasoning = bare.contains("reasoner")
            || bare.contains("r1")
            || bare.contains("v3.1")
            || bare.contains("v3.2")
            || bare.contains("v4");
        let thinking_levels = if reasoning {
            vec![
                ThinkingLevel::Off,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
            ]
        } else {
            Vec::new()
        };
        return ModelMetadataPatch {
            provider_family: "deepseek".into(),
            context_window: Some(128_000),
            max_tokens: Some(8_192),
            reasoning: Some(reasoning),
            thinking_levels,
            supports_images: Some(false),
            supports_tools: Some(true),
            ..ModelMetadataPatch::default()
        };
    }

    if bare.contains("qwen") || bare.contains("qwq") {
        let reasoning = bare.contains("qwq") || bare.contains("thinking") || bare.contains("qwen3");
        let thinking_levels = if reasoning {
            vec![
                ThinkingLevel::Off,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
            ]
        } else {
            Vec::new()
        };
        return ModelMetadataPatch {
            provider_family: "qwen".into(),
            context_window: Some(131_072),
            max_tokens: Some(8_192),
            reasoning: Some(reasoning),
            thinking_levels,
            supports_images: Some(bare.contains("vl") || bare.contains("omni")),
            supports_tools: Some(true),
            ..ModelMetadataPatch::default()
        };
    }

    if bare.contains("glm-") || bare.contains("kimi") || bare.contains("minimax") {
        let reasoning = bare.contains("thinking")
            || bare.contains("m1")
            || bare.contains("m2")
            || bare.contains("glm-4.5")
            || bare.contains("glm-5")
            || bare.contains("k2");
        return ModelMetadataPatch {
            provider_family: String::new(),
            context_window: Some(128_000),
            max_tokens: Some(8_192),
            reasoning: Some(reasoning),
            thinking_levels: if reasoning {
                vec![
                    ThinkingLevel::Off,
                    ThinkingLevel::Medium,
                    ThinkingLevel::High,
                ]
            } else {
                Vec::new()
            },
            supports_images: Some(bare.contains("v") && !bare.contains("v3")),
            supports_tools: Some(true),
            ..ModelMetadataPatch::default()
        };
    }

    ModelMetadataPatch::default()
}
