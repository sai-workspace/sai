//! 【内置内核】【四协议前缀缓存与加密推理回放回归测试】覆盖 Anthropic 4 断点 / `redacted_thinking` / 1h TTL、
//! OpenAI Chat `prompt_cache_key` / OpenRouter 断点 / 原始 `arguments` / DeepSeek 命中统计、
//! OpenAI Responses `reasoning.encrypted_content` 与 Gemini 纯文本 `thoughtSignature`。

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::kernel::ai::anthropic::{
    AnthropicAccumulator, build_request_body as build_anthropic_body,
};
use crate::kernel::ai::gemini::build_request_body as build_gemini_body;
use crate::kernel::ai::openai_chat::{
    OpenAiChatAccumulator, build_request_body as build_openai_chat_body,
};
use crate::kernel::ai::openai_resp::{
    OpenAiResponsesAccumulator, build_request_body as build_openai_resp_body,
};
use crate::kernel::ai::sse::SseEvent;
use crate::kernel::ai::transform::transform_messages;
use crate::kernel::ai::{
    AssistantMessage, CacheRetention, ContentBlock, LlmContext, LlmMessage, LlmUsage, ModelCost,
    ModelSpec, OPAQUE_REASONING_ANTHROPIC_REDACTED, OPAQUE_REASONING_OPENAI_RESPONSES, StopReason,
    StreamOptions, ThinkingLevel, ToolSchema, WireApi, merged_anthropic_beta_header,
};
use crate::kernel::session::COMPACTION_CHECKPOINT_PREFIX;

pub(super) fn make_model(provider: &str, id: &str, api: WireApi, base_url: &str) -> ModelSpec {
    ModelSpec {
        id: id.into(),
        name: id.into(),
        provider: provider.into(),
        api,
        base_url: base_url.into(),
        api_key_env: None,
        api_key_literal: Some("test-key".into()),
        headers: HashMap::new(),
        reasoning: true,
        thinking_levels: Vec::new(),
        supports_images: true,
        context_window: 200_000,
        context_limit: None,
        max_tokens: 8_192,
        cache_retention: CacheRetention::Short,
        cost: ModelCost::default(),
    }
}

fn sample_tools() -> Vec<ToolSchema> {
    vec![
        ToolSchema {
            name: "read".into(),
            description: "Read file".into(),
            parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        },
        ToolSchema {
            name: "edit".into(),
            description: "Edit file".into(),
            parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        },
    ]
}

fn text_asst(text: &str) -> AssistantMessage {
    AssistantMessage {
        content: vec![ContentBlock::Text { text: text.into() }],
        api: WireApi::AnthropicMessages,
        provider: "anthropic".into(),
        model: "claude-sonnet-4-6".into(),
        usage: LlmUsage::default(),
        stop_reason: StopReason::Stop,
        error_message: None,
        timestamp: 1,
    }
}

fn count_cache_control(v: &Value) -> usize {
    match v {
        Value::Object(map) => {
            let self_hit = usize::from(map.contains_key("cache_control"));
            self_hit + map.values().map(count_cache_control).sum::<usize>()
        }
        Value::Array(arr) => arr.iter().map(count_cache_control).sum(),
        _ => 0,
    }
}

#[test]
fn anthropic_four_breakpoints_redacted_thinking_and_long_ttl_header() {
    let mut model = make_model(
        "anthropic",
        "claude-sonnet-4-6",
        WireApi::AnthropicMessages,
        "https://api.anthropic.com",
    );
    model.headers.insert(
        "Anthropic-Beta".into(),
        "interleaved-thinking-2025-05-14".into(),
    );

    // 1. Long TTL 合并 beta 头且不重复
    let merged = merged_anthropic_beta_header(&model, CacheRetention::Long).unwrap();
    assert!(merged.contains("interleaved-thinking-2025-05-14"));
    assert!(merged.contains("extended-cache-ttl-2025-04-11"));
    assert_eq!(merged.matches("extended-cache-ttl-2025-04-11").count(), 1);

    // 2. redacted_thinking SSE 捕获 -> 原样回放 -> 跨供应商清洗丢弃
    let mut acc = AnthropicAccumulator::default();
    acc.apply_event(
        &SseEvent {
            event: Some("content_block_start".into()),
            data: json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "redacted_thinking", "data": "ENC_REDACT_XYZ" }
            })
            .to_string(),
        },
        None,
    );
    acc.apply_event(
        &SseEvent {
            event: Some("content_block_start".into()),
            data: json!({
                "type": "content_block_start",
                "index": 1,
                "content_block": { "type": "text", "text": "visible reply" }
            })
            .to_string(),
        },
        None,
    );
    let asst = acc.finish(&model);
    assert!(matches!(
        &asst.content[0],
        ContentBlock::OpaqueReasoning { kind, data, .. }
            if kind == OPAQUE_REASONING_ANTHROPIC_REDACTED && data == "ENC_REDACT_XYZ"
    ));

    let cross = transform_messages(
        &[LlmMessage::Assistant(asst.clone())],
        "openai",
        WireApi::OpenAiResponses,
    );
    if let LlmMessage::Assistant(clean) = &cross[0] {
        assert!(
            !clean
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::OpaqueReasoning { .. }))
        );
    }

    // 3. 含双检查点链 + 多轮对话的 Anthropic 4 断点分配校验（全局严格 <= 4，含 1h TTL）
    let cp_msg = LlmMessage::User {
        content: vec![
            ContentBlock::Text {
                text: format!("{COMPACTION_CHECKPOINT_PREFIX}<summary>C1</summary>"),
            },
            ContentBlock::Text {
                text: format!("{COMPACTION_CHECKPOINT_PREFIX}<summary>C2</summary>"),
            },
        ],
        timestamp: 1,
    };
    let ctx_with_cp = LlmContext {
        system_prompt: "static system".into(),
        messages: vec![
            cp_msg,
            LlmMessage::Assistant(asst),
            LlmMessage::User {
                content: vec![ContentBlock::Text {
                    text: "penultimate user".into(),
                }],
                timestamp: 2,
            },
            LlmMessage::Assistant(text_asst("mid reply")),
            LlmMessage::User {
                content: vec![ContentBlock::Text {
                    text: "final user".into(),
                }],
                timestamp: 3,
            },
        ],
        tools: sample_tools(),
    };
    let opts = StreamOptions {
        cache_retention: CacheRetention::Long,
        ..StreamOptions::default()
    };
    let body = build_anthropic_body(&model, &ctx_with_cp, &opts);
    assert_eq!(
        count_cache_control(&body),
        4,
        "存在检查点时全局断点数必须恰好为 4"
    );
    assert_eq!(body["system"][0]["cache_control"]["ttl"], "1h");
    assert!(
        body["tools"][1].get("cache_control").is_none(),
        "存在检查点且有 system 时应释放 tools 断点给检查点链"
    );
    assert_eq!(
        body["messages"][0]["content"][1]["cache_control"]["ttl"],
        "1h"
    );
    assert_eq!(
        body["messages"][1]["content"][0]["type"],
        "redacted_thinking"
    );
    assert_eq!(body["messages"][1]["content"][0]["data"], "ENC_REDACT_XYZ");
    assert_eq!(
        body["messages"][2]["content"][0]["cache_control"]["ttl"],
        "1h"
    );
    assert_eq!(
        body["messages"][4]["content"][0]["cache_control"]["ttl"],
        "1h"
    );

    // 4. 无检查点多轮对话：tools.last + system + 倒数第 2 条 user + 最后 1 条 user = 4 断点
    let ctx_plain = LlmContext {
        system_prompt: "static system".into(),
        messages: vec![
            LlmMessage::User {
                content: vec![ContentBlock::Text { text: "u1".into() }],
                timestamp: 1,
            },
            LlmMessage::Assistant(text_asst("a1")),
            LlmMessage::User {
                content: vec![ContentBlock::Text { text: "u2".into() }],
                timestamp: 2,
            },
        ],
        tools: sample_tools(),
    };
    let plain_body = build_anthropic_body(&model, &ctx_plain, &StreamOptions::default());
    assert_eq!(count_cache_control(&plain_body), 4);
    assert!(plain_body["tools"][1].get("cache_control").is_some());
    assert!(plain_body["system"][0].get("cache_control").is_some());
}

#[test]
fn openai_chat_cache_key_openrouter_breakpoints_raw_args_and_deepseek_usage() {
    // 1. 捕获非字母序 ToolCall 原始 arguments 与 DeepSeek prompt_cache_hit_tokens
    let openai_model = make_model(
        "openai",
        "gpt-5.2",
        WireApi::OpenAiCompletions,
        "https://api.openai.com/v1",
    );
    let mut acc = OpenAiChatAccumulator::default();
    acc.apply_event(
        &SseEvent {
            event: None,
            data: json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_raw",
                            "function": { "name": "edit", "arguments": "{\"z\":1,\"a\":2}" }
                        }]
                    }
                }]
            })
            .to_string(),
        },
        None,
    );
    acc.apply_event(
        &SseEvent {
            event: None,
            data: json!({
                "choices": [],
                "usage": {
                    "prompt_tokens": 1000,
                    "completion_tokens": 50,
                    "prompt_cache_hit_tokens": 800
                }
            })
            .to_string(),
        },
        None,
    );
    let asst = acc.finish(&openai_model);
    assert_eq!(asst.usage.cache_read, 800);
    assert_eq!(asst.usage.input, 200);

    // 2. 官方 OpenAI 端点输出 prompt_cache_key、prompt_cache_retention: "24h" 与原样 arguments 字符串
    let ctx = LlmContext {
        system_prompt: "sys".into(),
        messages: vec![
            LlmMessage::User {
                content: vec![ContentBlock::Text { text: "go".into() }],
                timestamp: 1,
            },
            LlmMessage::Assistant(asst),
            LlmMessage::ToolResult {
                tool_call_id: "call_raw".into(),
                tool_name: "edit".into(),
                content: vec![ContentBlock::Text { text: "ok".into() }],
                is_error: false,
                timestamp: 2,
            },
        ],
        tools: sample_tools(),
    };
    let opts = StreamOptions {
        session_id: Some("sess-oai".into()),
        cache_retention: CacheRetention::Long,
        ..StreamOptions::default()
    };
    let oai_body = build_openai_chat_body(&openai_model, &ctx, &opts);
    assert_eq!(oai_body["prompt_cache_key"], "sess-oai");
    assert_eq!(oai_body["prompt_cache_retention"], "24h");
    assert_eq!(
        oai_body["messages"][2]["tool_calls"][0]["function"]["arguments"], "{\"z\":1,\"a\":2}",
        "ToolCall arguments 必须按原始 JSON 键序逐字节回放"
    );

    // 3. 第三方本地网关不下发官方专有 prompt_cache_key / prompt_cache_retention
    let local_model = make_model(
        "local",
        "qwen3-coder",
        WireApi::OpenAiCompletions,
        "http://127.0.0.1:8080/v1",
    );
    let local_body = build_openai_chat_body(&local_model, &ctx, &opts);
    assert!(local_body.get("prompt_cache_key").is_none());
    assert!(local_body.get("prompt_cache_retention").is_none());

    // 4. OpenRouter Claude 模型自动注入显式 multipart cache_control 断点（<= 4）
    let or_model = make_model(
        "openrouter",
        "anthropic/claude-sonnet-4.6",
        WireApi::OpenAiCompletions,
        "https://openrouter.ai/api/v1",
    );
    let or_ctx = LlmContext {
        system_prompt: "sys".into(),
        messages: vec![
            LlmMessage::User {
                content: vec![ContentBlock::Text {
                    text: format!("{COMPACTION_CHECKPOINT_PREFIX}<summary>C1</summary>"),
                }],
                timestamp: 1,
            },
            LlmMessage::Assistant(text_asst("a1")),
            LlmMessage::User {
                content: vec![ContentBlock::Text { text: "u2".into() }],
                timestamp: 2,
            },
            LlmMessage::Assistant(text_asst("a2")),
            LlmMessage::User {
                content: vec![ContentBlock::Text { text: "u3".into() }],
                timestamp: 3,
            },
        ],
        tools: Vec::new(),
    };
    let or_body = build_openai_chat_body(&or_model, &or_ctx, &StreamOptions::default());
    assert_eq!(count_cache_control(&or_body), 4);
    assert_eq!(
        or_body["messages"][0]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert_eq!(
        or_body["messages"][1]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
}

#[test]
fn openai_responses_encrypted_reasoning_raw_args_and_gemini_text_signature() {
    // 1. OpenAI Responses 捕获 reasoning.encrypted_content + 原始 function_call arguments 并原样回放
    let resp_model = make_model(
        "openai",
        "gpt-5.3-codex",
        WireApi::OpenAiResponses,
        "https://api.openai.com/v1",
    );
    let mut acc = OpenAiResponsesAccumulator::default();
    acc.apply_event(
        &SseEvent {
            event: None,
            data: json!({
                "type": "response.output_item.done",
                "item": {
                    "type": "reasoning",
                    "id": "rs_001",
                    "summary": [{ "type": "summary_text", "text": "plan step 1" }],
                    "encrypted_content": "ENC_BLOB_999"
                }
            })
            .to_string(),
        },
        None,
    );
    acc.apply_event(
        &SseEvent {
            event: None,
            data: json!({
                "type": "response.output_item.done",
                "item": {
                    "type": "function_call",
                    "id": "fc_001",
                    "call_id": "call_001",
                    "name": "edit",
                    "arguments": "{\"b\":2,\"a\":1}"
                }
            })
            .to_string(),
        },
        None,
    );
    let asst = acc.finish(&resp_model);
    assert!(matches!(
        &asst.content[0],
        ContentBlock::OpaqueReasoning { kind, id, data, summary }
            if kind == OPAQUE_REASONING_OPENAI_RESPONSES
                && id.as_deref() == Some("rs_001")
                && data == "ENC_BLOB_999"
                && summary.as_deref() == Some("plan step 1")
    ));

    let resp_ctx = LlmContext {
        system_prompt: "sys".into(),
        messages: vec![
            LlmMessage::User {
                content: vec![ContentBlock::Text { text: "run".into() }],
                timestamp: 1,
            },
            LlmMessage::Assistant(asst.clone()),
            LlmMessage::ToolResult {
                tool_call_id: "call_001".into(),
                tool_name: "edit".into(),
                content: vec![ContentBlock::Text { text: "ok".into() }],
                is_error: false,
                timestamp: 2,
            },
        ],
        tools: sample_tools(),
    };
    let opts = StreamOptions {
        thinking_level: ThinkingLevel::High,
        session_id: Some("sess-resp".into()),
        cache_retention: CacheRetention::Long,
        ..StreamOptions::default()
    };
    let body = build_openai_resp_body(&resp_model, &resp_ctx, &opts);
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(body["prompt_cache_key"], "sess-resp");
    assert_eq!(body["prompt_cache_retention"], "24h");
    assert_eq!(body["input"][1]["type"], "reasoning");
    assert_eq!(body["input"][1]["id"], "rs_001");
    assert_eq!(body["input"][1]["encrypted_content"], "ENC_BLOB_999");
    assert_eq!(body["input"][2]["type"], "function_call");
    assert_eq!(body["input"][2]["arguments"], "{\"b\":2,\"a\":1}");

    // 跨供应商切换至 Anthropic 时将 OpenAI encrypted_content 降级为可见 <thinking> 摘要
    let cross = transform_messages(
        &[LlmMessage::Assistant(asst)],
        "anthropic",
        WireApi::AnthropicMessages,
    );
    if let LlmMessage::Assistant(clean) = &cross[0] {
        assert!(matches!(
            &clean.content[0],
            ContentBlock::Text { text } if text.contains("<thinking>") && text.contains("plan step 1")
        ));
    }

    // 2. Gemini 纯文本推理回合保留 thoughtSignature（不再静默丢失）
    let gem = make_model(
        "google",
        "gemini-2.5-pro",
        WireApi::GoogleGenerativeAi,
        "https://generativelanguage.googleapis.com/v1beta",
    );
    let gem_body = build_gemini_body(
        &gem,
        &LlmContext {
            system_prompt: "sys".into(),
            messages: vec![
                LlmMessage::User {
                    content: vec![ContentBlock::Text { text: "hi".into() }],
                    timestamp: 1,
                },
                LlmMessage::Assistant(AssistantMessage {
                    content: vec![
                        ContentBlock::Thinking {
                            thinking: String::new(),
                            signature: Some("SIG_TEXT_ONLY".into()),
                        },
                        ContentBlock::Text {
                            text: "direct answer".into(),
                        },
                    ],
                    api: WireApi::GoogleGenerativeAi,
                    provider: "google".into(),
                    model: "gemini-2.5-pro".into(),
                    usage: LlmUsage::default(),
                    stop_reason: StopReason::Stop,
                    error_message: None,
                    timestamp: 2,
                }),
            ],
            tools: Vec::new(),
        },
        &StreamOptions::default(),
    );
    assert_eq!(
        gem_body["contents"][1]["parts"][0]["thoughtSignature"],
        "SIG_TEXT_ONLY"
    );
}
