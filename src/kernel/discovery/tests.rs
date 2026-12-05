//! 【供应商接入】【模型发现与目录补全单元测试】覆盖多协议响应解析、三方目录匹配、
//! 官方供应商排序、思考变体整份覆写与启发式推断。

use std::collections::BTreeMap;

use serde_json::json;

use crate::kernel::ai::{ModelCost, ThinkingLevel, WireApi};

use super::catalog::{
    find_litellm_model, find_models_dev_model, find_openrouter_model, merge_metadata_patch,
};
use super::match_score::{
    ModelMetadataPatch, derive_provider_id_from_url, infer_heuristic_metadata, infer_wire_api,
    is_non_chat_model, map_catalog_thinking_level, thinking_levels_from_reasoning_options,
};
use super::response::parse_models_response;
use super::{
    DiscoveredModel, ProtocolChoice, candidate_model_urls, normalize_base_url,
    resolve_key_for_probe,
};

#[test]
fn parse_openai_and_openrouter_models_supports_bool_and_object_reasoning() {
    let body = json!({
        "data": [
            {
                "id": "gpt-5.2",
                "name": "GPT-5.2",
                "context_length": 400000,
                "top_provider": { "max_completion_tokens": 128000 },
                "architecture": { "input_modalities": ["text", "image"] },
                "reasoning": { "supported_efforts": ["low", "medium", "high", "xhigh"] },
                "pricing": { "prompt": "0.000002", "completion": "0.000010" }
            },
            {
                "id": "deepseek-reasoner",
                "reasoning": true,
                "context_window": 131072,
                "max_output_tokens": 16384
            },
            {
                "broken_without_id": 123
            }
        ]
    })
    .to_string();

    let parsed = parse_models_response(&body, "openrouter").expect("应容错解析有效条目");
    assert_eq!(parsed.ids, vec!["deepseek-reasoner", "gpt-5.2"]);

    let gpt = parsed.metadata.get("gpt-5.2").expect("gpt-5.2 元数据存在");
    assert_eq!(gpt.context_window, Some(400_000));
    assert_eq!(gpt.max_tokens, Some(128_000));
    assert_eq!(gpt.supports_images, Some(true));
    assert_eq!(gpt.reasoning, Some(true));
    assert_eq!(
        gpt.thinking_levels,
        vec![
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
            ThinkingLevel::XHigh
        ]
    );
    let cost = gpt.cost.expect("应按百万 token 换算单价");
    assert!((cost.input - 2.0).abs() < 1e-6);
    assert!((cost.output - 10.0).abs() < 1e-6);

    let ds = parsed
        .metadata
        .get("deepseek-reasoner")
        .expect("deepseek-reasoner 元数据存在");
    assert_eq!(ds.context_window, Some(131_072));
    assert_eq!(ds.max_tokens, Some(16_384));
    assert_eq!(ds.reasoning, Some(true));
}

#[test]
fn parse_gemini_models_strips_prefix_and_reads_limits() {
    let body = json!({
        "models": [
            {
                "name": "models/gemini-2.5-pro",
                "displayName": "Gemini 2.5 Pro",
                "inputTokenLimit": 1048576,
                "outputTokenLimit": 65536,
                "thinking": true
            }
        ]
    })
    .to_string();

    let parsed = parse_models_response(&body, "google").expect("应解析 Gemini 响应");
    assert_eq!(parsed.ids, vec!["gemini-2.5-pro"]);
    let gem = parsed.metadata.get("gemini-2.5-pro").unwrap();
    assert_eq!(gem.display_name.as_deref(), Some("Gemini 2.5 Pro"));
    assert_eq!(gem.context_window, Some(1_048_576));
    assert_eq!(gem.max_tokens, Some(65_536));
    assert_eq!(gem.reasoning, Some(true));
}

#[test]
fn catalog_lookup_prefers_official_vendor_and_respects_whole_set_override() {
    let models_dev = json!({
        "reseller": {
            "models": {
                "claude-sonnet-4-5": {
                    "id": "claude-sonnet-4-5",
                    "name": "Reseller Sonnet",
                    "limit": { "context": 64000, "output": 4096 },
                    "reasoning": false
                }
            }
        },
        "anthropic": {
            "models": {
                "claude-sonnet-4-5": {
                    "id": "claude-sonnet-4-5",
                    "name": "Claude Sonnet 4.5",
                    "limit": { "context": 200000, "output": 64000 },
                    "reasoning": true,
                    "reasoning_options": [
                        { "type": "toggle" },
                        { "type": "effort", "values": ["low", "medium", "high", "max"] }
                    ],
                    "modalities": { "input": ["text", "image"] },
                    "cost": { "input": 3.0, "output": 15.0, "cache_read": 0.3, "cache_write": 3.75 }
                }
            }
        }
    });

    let patch = find_models_dev_model(&models_dev, "claude-sonnet-4-5")
        .expect("应命中 anthropic 官方条目");
    assert_eq!(patch.provider_family, "anthropic");
    assert_eq!(patch.context_window, Some(200_000));
    assert_eq!(patch.max_tokens, Some(64_000));
    assert_eq!(patch.supports_images, Some(true));
    assert_eq!(
        patch.thinking_levels,
        vec![
            ThinkingLevel::Off,
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
            ThinkingLevel::Max
        ]
    );

    // 供应商已显式返回思考变体集合时，后续目录补丁不得将其合并为并集
    let mut map: BTreeMap<String, ModelMetadataPatch> = BTreeMap::new();
    map.insert(
        "claude-sonnet-4-5".into(),
        ModelMetadataPatch {
            thinking_levels: vec![ThinkingLevel::Low, ThinkingLevel::High],
            reasoning: Some(true),
            ..Default::default()
        },
    );
    merge_metadata_patch(&mut map, "claude-sonnet-4-5", patch);
    let merged = map.get("claude-sonnet-4-5").unwrap();
    assert_eq!(merged.context_window, Some(200_000));
    assert_eq!(
        merged.thinking_levels,
        vec![ThinkingLevel::Low, ThinkingLevel::High]
    );
}

#[test]
fn openrouter_and_litellm_catalog_parsers_extract_metadata() {
    let openrouter = json!({
        "data": [{
            "id": "openai/o3-mini",
            "name": "OpenAI o3-mini",
            "context_length": 200000,
            "top_provider": { "max_completion_tokens": 100000 },
            "supported_parameters": ["tools", "reasoning"],
            "pricing": { "prompt": "0.0000011", "completion": "0.0000044" }
        }]
    });
    let or_patch = find_openrouter_model(&openrouter, "o3-mini").expect("OpenRouter 应匹配去前缀模型");
    assert_eq!(or_patch.context_window, Some(200_000));
    assert_eq!(or_patch.max_tokens, Some(100_000));
    assert_eq!(or_patch.reasoning, Some(true));

    let litellm = json!({
        "gpt-4o-mini": {
            "max_input_tokens": 128000,
            "max_output_tokens": 16384,
            "supports_vision": true,
            "supports_function_calling": true,
            "input_cost_per_token": 0.00000015,
            "output_cost_per_token": 0.0000006
        }
    });
    let ll_patch = find_litellm_model(&litellm, "gpt-4o-mini").expect("LiteLLM 应命中模型");
    assert_eq!(ll_patch.context_window, Some(128_000));
    assert_eq!(ll_patch.max_tokens, Some(16_384));
    assert_eq!(ll_patch.supports_images, Some(true));
}

#[test]
fn heuristics_url_normalization_and_badges_work_offline() {
    assert_eq!(
        normalize_base_url("https://relay.example.com/v1/chat/completions/"),
        "https://relay.example.com/v1"
    );
    assert_eq!(
        derive_provider_id_from_url("https://api.deepseek.com/v1"),
        "deepseek"
    );
    assert_eq!(
        infer_wire_api("https://api.anthropic.com", "anthropic"),
        WireApi::AnthropicMessages
    );
    assert_eq!(
        ProtocolChoice::Auto.resolve("https://generativelanguage.googleapis.com", "google"),
        WireApi::GoogleGenerativeAi
    );
    assert_eq!(
        candidate_model_urls("https://relay.example.com", WireApi::OpenAiCompletions),
        vec![
            "https://relay.example.com/v1/models",
            "https://relay.example.com/models"
        ]
    );
    assert!(is_non_chat_model("text-embedding-3-large"));
    assert!(is_non_chat_model("whisper-1"));
    assert!(!is_non_chat_model("gpt-5.2-codex"));

    assert_eq!(map_catalog_thinking_level("xhigh"), Some(ThinkingLevel::XHigh));
    assert_eq!(
        thinking_levels_from_reasoning_options(&json!([
            { "type": "effort", "values": ["high", "low", "xhigh"] }
        ])),
        vec![ThinkingLevel::Low, ThinkingLevel::High, ThinkingLevel::XHigh]
    );

    let r1 = infer_heuristic_metadata("deepseek-r1-0528");
    assert_eq!(r1.reasoning, Some(true));
    assert_eq!(r1.context_window, Some(128_000));

    let badge = DiscoveredModel {
        id: "claude-opus-4-5".into(),
        name: "Claude Opus 4.5".into(),
        context_window: 200_000,
        max_tokens: 64_000,
        reasoning: true,
        thinking_levels: vec![ThinkingLevel::Off, ThinkingLevel::Low, ThinkingLevel::High],
        supports_images: true,
        cost: ModelCost::default(),
        is_non_chat: false,
        selected: true,
    }
    .metadata_badge();
    assert!(badge.contains("200k ctx"));
    assert!(badge.contains("64k out"));
    assert!(badge.contains("思考(off/low/high)"));
    assert!(badge.contains("图片"));

    assert_eq!(resolve_key_for_probe("  sk-demo  "), "sk-demo");
}

#[test]
fn parses_magpie_reasoning_levels_supported_levels_and_modalities() {
    let body = json!({
        "data": [
            {
                "id": "workbuddy/deepseek-v4.1-flash",
                "display_name": "DeepSeek-V4.1-Flash",
                "context_window": 1000000,
                "max_output_tokens": 128000,
                "reasoning": true,
                "reasoning_levels": ["none", "low", "high", "max"],
                "supported_reasoning_levels": [
                    { "effort": "none" },
                    { "effort": "low" },
                    { "effort": "high" },
                    { "effort": "max" }
                ],
                "modalities": { "input": ["text", "image"], "output": ["text"] },
                "tool_call": true
            },
            {
                "id": "workbuddy/hy4flash-free",
                "display_name": "Hy4 flash (FREE)",
                "max_input_tokens": 960000,
                "max_output_tokens": 64000,
                "reasoning": true,
                "supported_reasoning_levels": [
                    { "effort": "high" }
                ],
                "modalities": { "input": ["text", "image"] },
                "tool_call": true
            }
        ]
    })
    .to_string();

    let parsed = parse_models_response(&body, "local").expect("应成功解析 magpie 模型响应");
    let ds = parsed
        .metadata
        .get("workbuddy/deepseek-v4.1-flash")
        .expect("应含 deepseek-v4.1-flash");
    assert_eq!(ds.reasoning, Some(true));
    assert_eq!(
        ds.thinking_levels,
        vec![
            ThinkingLevel::Off,
            ThinkingLevel::Low,
            ThinkingLevel::High,
            ThinkingLevel::Max
        ]
    );
    assert_eq!(ds.supports_images, Some(true));
    assert_eq!(ds.supports_tools, Some(true));

    let hy4 = parsed
        .metadata
        .get("workbuddy/hy4flash-free")
        .expect("应含 hy4flash-free");
    assert_eq!(hy4.context_window, Some(960_000));
    assert_eq!(hy4.reasoning, Some(true));
    assert_eq!(hy4.thinking_levels, vec![ThinkingLevel::High]);
    assert_eq!(hy4.supports_images, Some(true));

    // 验证扩展后的中转站命名启发式（claude-4-sonnet / openai-gpt-5 / deepseek-v4）
    assert_eq!(infer_heuristic_metadata("claude-4.5-sonnet").reasoning, Some(true));
    assert_eq!(infer_heuristic_metadata("openai-gpt-5").reasoning, Some(true));
    assert_eq!(infer_heuristic_metadata("workbuddy/deepseek-v4.1-flash").reasoning, Some(true));
}
