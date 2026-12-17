//! 【供应商接入】【公开模型目录元数据补全】并发抓取并进程级缓存 `models.dev`、OpenRouter 与
//! LiteLLM 公开目录，按官方模型族权重自动补全上下文窗口、最大输出、思考变体、多模态与单价。

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::OnceCell;

use crate::kernel::ai::ModelCost;

use super::match_score::{
    ModelMetadataPatch, match_score, model_id_candidates, rank_catalog_match,
    thinking_levels_from_reasoning_options,
};

static MODELS_DEV_CACHE: OnceCell<Option<Value>> = OnceCell::const_new();
static OPENROUTER_CACHE: OnceCell<Option<Value>> = OnceCell::const_new();
static LITELLM_CACHE: OnceCell<Option<Value>> = OnceCell::const_new();

/// 【供应商接入】【并发拉取三方公开目录补全】按 `models.dev` -> OpenRouter -> LiteLLM 顺序
/// 合并缺失字段，网络不可达或超时时静默降级不阻断接入流程。
///
/// 参数:
/// - `http`: 共享异步 HTTP 客户端
/// - `model_ids`: 待补全的模型 ID 列表
/// - `metadata`: 已有供应商响应元数据（供应商返回值优先级高于外部目录）
///
/// 返回:
/// - 至少命中一个外部目录补全字段的模型数量
pub async fn enrich_from_public_catalogs(
    http: &reqwest::Client,
    model_ids: &[String],
    metadata: &mut BTreeMap<String, ModelMetadataPatch>,
) -> usize {
    if model_ids.is_empty() {
        return 0;
    }

    // 1. 并发获取并缓存三大公开模型目录（首次拉取受各自超时保护，后续零网络开销）
    let (models_dev, openrouter, litellm) = tokio::join!(
        get_models_dev_catalog(http),
        get_openrouter_catalog(http),
        get_litellm_catalog(http),
    );

    let mut matched_models = std::collections::HashSet::new();

    // 2. 按优先级依次填补缺失字段：models.dev > OpenRouter > LiteLLM
    if let Some(cat) = models_dev {
        for id in model_ids {
            if let Some(patch) = find_models_dev_model(cat, id) {
                merge_metadata_patch(metadata, id, patch);
                matched_models.insert(id.clone());
            }
        }
    }
    if let Some(cat) = openrouter {
        for id in model_ids {
            if let Some(patch) = find_openrouter_model(cat, id) {
                merge_metadata_patch(metadata, id, patch);
                matched_models.insert(id.clone());
            }
        }
    }
    if let Some(cat) = litellm {
        for id in model_ids {
            if let Some(patch) = find_litellm_model(cat, id) {
                merge_metadata_patch(metadata, id, patch);
                matched_models.insert(id.clone());
            }
        }
    }
    matched_models.len()
}

/// 将外部目录补丁合并到已有元数据中（已存在的供应商值永不被覆写；思考变体按整份覆盖不取并集）。
pub fn merge_metadata_patch(
    metadata: &mut BTreeMap<String, ModelMetadataPatch>,
    model_id: &str,
    patch: ModelMetadataPatch,
) {
    let entry = metadata.entry(model_id.to_string()).or_default();
    if entry.display_name.is_none() {
        entry.display_name = patch.display_name;
    }
    if entry.provider_family.trim().is_empty() {
        entry.provider_family = patch.provider_family;
    }
    if entry.api.is_none() {
        entry.api = patch.api;
    }
    if entry.base_url.is_none() {
        entry.base_url = patch.base_url;
    }
    if entry.is_non_chat.is_none() {
        entry.is_non_chat = patch.is_non_chat;
    }
    if entry.context_window.is_none() {
        entry.context_window = patch.context_window;
    }
    if entry.max_tokens.is_none() {
        entry.max_tokens = patch.max_tokens;
    }
    if entry.reasoning.is_none() {
        entry.reasoning = patch.reasoning;
    }
    if entry.thinking_levels.is_empty() && !patch.thinking_levels.is_empty() {
        entry.thinking_levels = patch.thinking_levels;
        if entry.reasoning.is_none() {
            entry.reasoning = Some(true);
        }
    }
    if entry.supports_images.is_none() {
        entry.supports_images = patch.supports_images;
    }
    if entry.supports_tools.is_none() {
        entry.supports_tools = patch.supports_tools;
    }
    if entry.cost.is_none() {
        entry.cost = patch.cost;
    }
}

pub(super) async fn get_models_dev_catalog(http: &reqwest::Client) -> Option<&'static Value> {
    MODELS_DEV_CACHE
        .get_or_init(|| async {
            fetch_json_with_timeout(http, "https://models.dev/api.json", Duration::from_secs(6))
                .await
        })
        .await
        .as_ref()
}

async fn get_openrouter_catalog(http: &reqwest::Client) -> Option<&'static Value> {
    OPENROUTER_CACHE
        .get_or_init(|| async {
            fetch_json_with_timeout(
                http,
                "https://openrouter.ai/api/v1/models",
                Duration::from_secs(6),
            )
            .await
        })
        .await
        .as_ref()
}

async fn get_litellm_catalog(http: &reqwest::Client) -> Option<&'static Value> {
    LITELLM_CACHE
        .get_or_init(|| async {
            fetch_json_with_timeout(
                http,
                "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json",
                Duration::from_secs(8),
            )
            .await
        })
        .await
        .as_ref()
}

async fn fetch_json_with_timeout(
    http: &reqwest::Client,
    url: &str,
    timeout: Duration,
) -> Option<Value> {
    let resp = http
        .get(url)
        .timeout(timeout)
        .header("Accept", "application/json")
        .header("User-Agent", concat!("sai/", env!("CARGO_PKG_VERSION")))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok()
}

/// 在 `models.dev` JSON 目录中检索最佳匹配模型元数据。
pub fn find_models_dev_model(catalog: &Value, model: &str) -> Option<ModelMetadataPatch> {
    let candidates = model_id_candidates(model);
    let mut best: Option<(usize, ModelMetadataPatch)> = None;

    for (provider_id, provider) in catalog.as_object()? {
        let Some(models) = provider.get("models").and_then(Value::as_object) else {
            continue;
        };
        for (model_key, value) in models {
            let remote_id = value["id"].as_str().unwrap_or(model_key.as_str());
            let Some(score) =
                match_score(&candidates, remote_id).or_else(|| match_score(&candidates, model_key))
            else {
                continue;
            };
            let context_window =
                positive_u64(value.pointer("/limit/context").and_then(Value::as_u64));
            let max_tokens = positive_u64(value.pointer("/limit/output").and_then(Value::as_u64))
                .and_then(|v| u32::try_from(v).ok());
            let reasoning = value["reasoning"].as_bool();
            let thinking_levels = value
                .get("reasoning_options")
                .map(thinking_levels_from_reasoning_options)
                .unwrap_or_default();
            let supports_tools = value["tool_call"].as_bool();
            let supports_images = value
                .pointer("/modalities/input")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().any(|v| v.as_str() == Some("image")));
            let cost = value.get("cost").and_then(|c| {
                let input = c["input"].as_f64().unwrap_or(0.0);
                let output = c["output"].as_f64().unwrap_or(0.0);
                let cache_read = c["cache_read"].as_f64().unwrap_or(0.0);
                let cache_write = c["cache_write"].as_f64().unwrap_or(0.0);
                (input > 0.0 || output > 0.0).then_some(ModelCost {
                    input,
                    output,
                    cache_read,
                    cache_write,
                })
            });
            let display_name = value["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);

            let patch = ModelMetadataPatch {
                display_name,
                provider_family: provider_id.clone(),
                context_window,
                max_tokens,
                reasoning,
                thinking_levels,
                supports_images,
                supports_tools,
                cost,
                ..ModelMetadataPatch::default()
            };
            let ranked = rank_catalog_match(score, provider_id);
            if best.as_ref().is_none_or(|(b, _)| ranked > *b) {
                best = Some((ranked, patch));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// 在 OpenRouter 公开目录中检索最佳匹配模型元数据。
pub fn find_openrouter_model(catalog: &Value, model: &str) -> Option<ModelMetadataPatch> {
    let candidates = model_id_candidates(model);
    let data = catalog.get("data")?.as_array()?;
    let mut best: Option<(usize, ModelMetadataPatch)> = None;

    for item in data {
        let Some(remote_id) = item["id"].as_str() else {
            continue;
        };
        let Some(score) = match_score(&candidates, remote_id) else {
            continue;
        };
        let context_window = positive_u64(item["context_length"].as_u64().or_else(|| {
            item.pointer("/top_provider/context_length")
                .and_then(Value::as_u64)
        }));
        let max_tokens = positive_u64(
            item.pointer("/top_provider/max_completion_tokens")
                .and_then(Value::as_u64),
        )
        .and_then(|v| u32::try_from(v).ok());
        let provider_family = remote_id
            .split('/')
            .next()
            .unwrap_or("openrouter")
            .to_string();
        let reasoning_param = item["supported_parameters"].as_array().is_some_and(|arr| {
            arr.iter().any(|p| {
                matches!(
                    p.as_str(),
                    Some("reasoning" | "include_reasoning" | "thinking")
                )
            })
        });
        let reasoning = if item["reasoning"].as_bool() == Some(true) || reasoning_param {
            Some(true)
        } else {
            None
        };
        let supports_images = item
            .pointer("/architecture/input_modalities")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().any(|v| v.as_str() == Some("image")));
        let supports_tools = item["supported_parameters"].as_array().map(|arr| {
            arr.iter()
                .any(|p| matches!(p.as_str(), Some("tools" | "tool_choice")))
        });
        let cost = item.get("pricing").and_then(|p| {
            let input = p["prompt"].as_str()?.parse::<f64>().ok()? * 1_000_000.0;
            let output = p["completion"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0)
                * 1_000_000.0;
            (input > 0.0 || output > 0.0).then_some(ModelCost {
                input,
                output,
                cache_read: 0.0,
                cache_write: 0.0,
            })
        });
        let display_name = item["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        let patch = ModelMetadataPatch {
            display_name,
            provider_family: provider_family.clone(),
            context_window,
            max_tokens,
            reasoning,
            thinking_levels: Vec::new(),
            supports_images,
            supports_tools,
            cost,
            ..ModelMetadataPatch::default()
        };
        let ranked = rank_catalog_match(score, &provider_family);
        if best.as_ref().is_none_or(|(b, _)| ranked > *b) {
            best = Some((ranked, patch));
        }
    }
    best.map(|(_, p)| p)
}

/// 在 LiteLLM 公开价格与上下文目录中检索最佳匹配模型元数据。
pub fn find_litellm_model(catalog: &Value, model: &str) -> Option<ModelMetadataPatch> {
    let candidates = model_id_candidates(model);
    let obj = catalog.as_object()?;
    let mut best: Option<(usize, ModelMetadataPatch)> = None;

    for (key, value) in obj {
        if key == "sample_spec" {
            continue;
        }
        let Some(score) = match_score(&candidates, key) else {
            continue;
        };
        let context_window = positive_u64(
            value["max_input_tokens"]
                .as_u64()
                .or_else(|| value["max_tokens"].as_u64()),
        );
        let max_tokens =
            positive_u64(value["max_output_tokens"].as_u64()).and_then(|v| u32::try_from(v).ok());
        let provider_family = value["litellm_provider"]
            .as_str()
            .unwrap_or("litellm")
            .to_string();
        let reasoning = value["supports_reasoning"].as_bool();
        let supports_images = value["supports_vision"].as_bool();
        let supports_tools = value["supports_function_calling"].as_bool();
        let cost = value["input_cost_per_token"].as_f64().and_then(|in_tok| {
            let out_tok = value["output_cost_per_token"].as_f64().unwrap_or(0.0);
            let input = in_tok * 1_000_000.0;
            let output = out_tok * 1_000_000.0;
            (input > 0.0 || output > 0.0).then_some(ModelCost {
                input,
                output,
                cache_read: 0.0,
                cache_write: 0.0,
            })
        });

        let patch = ModelMetadataPatch {
            display_name: None,
            provider_family: provider_family.clone(),
            context_window,
            max_tokens,
            reasoning,
            thinking_levels: Vec::new(),
            supports_images,
            supports_tools,
            cost,
            ..ModelMetadataPatch::default()
        };
        let ranked = rank_catalog_match(score, &provider_family);
        if best.as_ref().is_none_or(|(b, _)| ranked > *b) {
            best = Some((ranked, patch));
        }
    }
    best.map(|(_, p)| p)
}

fn positive_u64(v: Option<u64>) -> Option<u64> {
    v.filter(|&n| n > 0)
}
