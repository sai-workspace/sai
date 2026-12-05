//! 【供应商接入】【多协议模型响应解析】兼容解析 OpenAI/OpenRouter `/models`、
//! Anthropic `/v1/models` 与 Google Gemini `/v1beta/models`，逐条容错并支持 `reasoning` 布尔/对象双形态。

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::Value;

use crate::kernel::ai::{ModelCost, ThinkingLevel};

use super::match_score::{
    ModelMetadataPatch, map_catalog_thinking_level, sort_thinking_levels,
};

/// 供应商 `/models` 接口直接解析出的模型 ID 与元数据集合。
#[derive(Debug, Default)]
pub struct ParsedProviderModels {
    pub ids: Vec<String>,
    pub metadata: BTreeMap<String, ModelMetadataPatch>,
}

/// 兼容 `reasoning: true/false` 与 OpenRouter `reasoning: { supported_efforts: [...] }` 双态写法。
#[derive(Deserialize)]
#[serde(untagged)]
enum ReasoningField {
    Flag(bool),
    Detail(ReasoningDetail),
}

#[derive(Deserialize)]
struct ReasoningDetail {
    #[serde(default)]
    supported_efforts: Vec<String>,
}

impl ReasoningField {
    fn supports_thinking(&self) -> bool {
        match self {
            Self::Flag(enabled) => *enabled,
            Self::Detail(_) => true,
        }
    }

    fn thinking_levels(&self) -> Vec<ThinkingLevel> {
        let Self::Detail(detail) = self else {
            return Vec::new();
        };
        let levels: Vec<ThinkingLevel> = detail
            .supported_efforts
            .iter()
            .filter_map(|s| map_catalog_thinking_level(s))
            .collect();
        sort_thinking_levels(levels)
    }
}

/// 兼容 `supported_reasoning_levels` 中的字符串或 `{ "effort": "high" }` 对象条目。
#[derive(Deserialize)]
#[serde(untagged)]
enum SupportedReasoningLevelEntry {
    Text(String),
    Object {
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        level: Option<String>,
        #[serde(default)]
        value: Option<String>,
    },
}

impl SupportedReasoningLevelEntry {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_str()),
            Self::Object {
                effort,
                level,
                value,
            } => effort
                .as_deref()
                .or(level.as_deref())
                .or(value.as_deref()),
        }
    }
}

#[derive(Deserialize)]
struct OpenAiModalities {
    #[serde(default)]
    input: Vec<String>,
}

#[derive(Deserialize)]
struct OpenAiModelEntry {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    context_length: Option<u64>,
    #[serde(default)]
    context_window: Option<u64>,
    #[serde(default)]
    max_input_tokens: Option<u64>,
    #[serde(default)]
    max_model_len: Option<u64>,
    #[serde(default)]
    max_output_tokens: Option<u64>,
    #[serde(default)]
    max_completion_tokens: Option<u64>,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    supported_parameters: Vec<String>,
    #[serde(default)]
    architecture: Option<OpenAiArchitecture>,
    #[serde(default)]
    modalities: Option<OpenAiModalities>,
    #[serde(default)]
    top_provider: Option<OpenAiTopProvider>,
    #[serde(default)]
    reasoning: Option<ReasoningField>,
    #[serde(default)]
    reasoning_levels: Vec<String>,
    #[serde(default)]
    supported_reasoning_levels: Vec<SupportedReasoningLevelEntry>,
    #[serde(default)]
    tool_call: Option<bool>,
    #[serde(default)]
    pricing: Option<OpenAiPricing>,
}

#[derive(Deserialize)]
struct OpenAiArchitecture {
    #[serde(default)]
    input_modalities: Vec<String>,
    #[serde(default)]
    modality: Option<String>,
}

#[derive(Deserialize)]
struct OpenAiTopProvider {
    #[serde(default)]
    context_length: Option<u64>,
    #[serde(default)]
    max_completion_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct OpenAiPricing {
    #[serde(default)]
    prompt: Option<Value>,
    #[serde(default)]
    completion: Option<Value>,
}

/// 【供应商接入】【解析模型列表响应】自动识别 OpenAI/Anthropic (`data`) 与 Gemini (`models`) 结构。
///
/// 参数:
/// - `body`: 供应商模型接口返回的原始 JSON 文本
/// - `provider_id`: 当前供应商标识
///
/// 返回:
/// - 排序去重后的模型 ID 与已提取的元数据集合
pub fn parse_models_response(body: &str, provider_id: &str) -> Result<ParsedProviderModels> {
    let root: Value = serde_json::from_str(body)?;

    // 1. Google Gemini `/v1beta/models` 返回 `{ "models": [...] }`
    if let Some(models_arr) = root.get("models").and_then(Value::as_array) {
        return parse_gemini_models(models_arr, provider_id);
    }

    // 2. OpenAI / OpenRouter / Anthropic 返回 `{ "data": [...] }` 或顶层数组
    let arr = root
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| root.as_array())
        .ok_or_else(|| anyhow::anyhow!("模型列表响应缺少 `data` 或 `models` 数组"))?;

    let mut out = ParsedProviderModels::default();
    let total = arr.len();
    let mut skipped = 0usize;

    for raw in arr {
        let Ok(entry) = serde_json::from_value::<OpenAiModelEntry>(raw.clone()) else {
            skipped += 1;
            continue;
        };
        let id = entry.id.trim().to_string();
        if id.is_empty() || out.ids.iter().any(|x| x == &id) {
            continue;
        }
        let context_window = positive_u64(
            entry
                .context_length
                .or(entry.context_window)
                .or(entry.max_input_tokens)
                .or(entry.max_model_len)
                .or_else(|| entry.top_provider.as_ref().and_then(|t| t.context_length)),
        );
        let max_tokens = positive_u64(
            entry
                .max_output_tokens
                .or(entry.max_completion_tokens)
                .or_else(|| {
                    entry
                        .top_provider
                        .as_ref()
                        .and_then(|t| t.max_completion_tokens)
                }),
        )
        .and_then(|v| u32::try_from(v).ok());

        let mut thinking_levels = entry
            .reasoning
            .as_ref()
            .map(ReasoningField::thinking_levels)
            .unwrap_or_default();
        if thinking_levels.is_empty() && !entry.reasoning_levels.is_empty() {
            thinking_levels = sort_thinking_levels(
                entry
                    .reasoning_levels
                    .iter()
                    .filter_map(|s| map_catalog_thinking_level(s))
                    .collect(),
            );
        }
        if thinking_levels.is_empty() && !entry.supported_reasoning_levels.is_empty() {
            thinking_levels = sort_thinking_levels(
                entry
                    .supported_reasoning_levels
                    .iter()
                    .filter_map(|item| item.as_str().and_then(map_catalog_thinking_level))
                    .collect(),
            );
        }
        let has_reasoning = entry
            .reasoning
            .as_ref()
            .map(ReasoningField::supports_thinking)
            .or_else(|| {
                let cap = !thinking_levels.is_empty()
                    || entry
                        .capabilities
                        .iter()
                        .any(|c| matches!(c.as_str(), "reasoning" | "thinking"))
                    || entry.supported_parameters.iter().any(|p| {
                        matches!(p.as_str(), "reasoning" | "include_reasoning" | "thinking")
                    });
                cap.then_some(true)
            });
        let has_vision = if entry
            .capabilities
            .iter()
            .any(|c| matches!(c.as_str(), "vision" | "image" | "multimodal"))
        {
            Some(true)
        } else if let Some(mod_in) = entry.modalities.as_ref().filter(|m| !m.input.is_empty()) {
            Some(
                mod_in
                    .input
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case("image")),
            )
        } else if let Some(arch) = &entry.architecture {
            let img = arch.input_modalities.iter().any(|m| m == "image")
                || arch
                    .modality
                    .as_deref()
                    .is_some_and(|m| m.contains("image"));
            if !arch.input_modalities.is_empty() || arch.modality.is_some() {
                Some(img)
            } else {
                None
            }
        } else {
            None
        };
        let has_tools = if let Some(tc) = entry.tool_call {
            Some(tc)
        } else if entry
            .capabilities
            .iter()
            .any(|c| matches!(c.as_str(), "tools" | "tool_calling" | "function_calling"))
            || entry
                .supported_parameters
                .iter()
                .any(|p| matches!(p.as_str(), "tools" | "tool_choice"))
        {
            Some(true)
        } else {
            None
        };
        let cost = entry.pricing.as_ref().and_then(parse_per_token_pricing);
        let display_name = entry
            .display_name
            .or(entry.name)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        out.metadata.insert(
            id.clone(),
            ModelMetadataPatch {
                display_name,
                provider_family: provider_id.to_string(),
                context_window,
                max_tokens,
                reasoning: has_reasoning,
                thinking_levels,
                supports_images: has_vision,
                supports_tools: has_tools,
                cost,
            },
        );
        out.ids.push(id);
    }

    if out.ids.is_empty() && skipped > 0 {
        bail!("模型接口返回了 {total} 条记录但均无法解析");
    }
    out.ids.sort();
    Ok(out)
}

fn parse_gemini_models(arr: &[Value], provider_id: &str) -> Result<ParsedProviderModels> {
    let mut out = ParsedProviderModels::default();
    for item in arr {
        let Some(raw_name) = item["name"].as_str().map(str::trim) else {
            continue;
        };
        let id = raw_name
            .strip_prefix("models/")
            .unwrap_or(raw_name)
            .trim()
            .to_string();
        if id.is_empty() || out.ids.iter().any(|x| x == &id) {
            continue;
        }
        // 仅保留支持 generateContent 的模型（若字段存在）
        if let Some(methods) = item["supportedGenerationMethods"].as_array()
            && !methods
                .iter()
                .any(|m| m.as_str() == Some("generateContent"))
        {
            continue;
        }
        let context_window = positive_u64(item["inputTokenLimit"].as_u64());
        let max_tokens =
            positive_u64(item["outputTokenLimit"].as_u64()).and_then(|v| u32::try_from(v).ok());
        let reasoning = item["thinking"].as_bool();
        let display_name = item["displayName"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        out.metadata.insert(
            id.clone(),
            ModelMetadataPatch {
                display_name,
                provider_family: provider_id.to_string(),
                context_window,
                max_tokens,
                reasoning,
                thinking_levels: Vec::new(),
                supports_images: Some(true),
                supports_tools: Some(true),
                cost: None,
            },
        );
        out.ids.push(id);
    }
    out.ids.sort();
    Ok(out)
}

fn parse_per_token_pricing(p: &OpenAiPricing) -> Option<ModelCost> {
    let input = parse_json_f64(p.prompt.as_ref())? * 1_000_000.0;
    let output = parse_json_f64(p.completion.as_ref()).unwrap_or(0.0) * 1_000_000.0;
    if input <= 0.0 && output <= 0.0 {
        return None;
    }
    Some(ModelCost {
        input,
        output,
        cache_read: 0.0,
        cache_write: 0.0,
    })
}

fn parse_json_f64(val: Option<&Value>) -> Option<f64> {
    match val? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn positive_u64(v: Option<u64>) -> Option<u64> {
    v.filter(|&n| n > 0)
}
