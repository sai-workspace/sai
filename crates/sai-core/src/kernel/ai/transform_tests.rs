//! 【内置内核】【请求消息】验证原地清洗的缓冲区复用及跨协议行为。

use super::transform::{transform_messages, transform_owned};
use super::{AssistantMessage, ContentBlock, LlmMessage, LlmUsage, StopReason, WireApi};

/// 【内置内核】【测试数据】用 content 构造固定来源的助手消息，返回可转换的消息。
fn assistant(content: Vec<ContentBlock>) -> LlmMessage {
    LlmMessage::Assistant(AssistantMessage {
        content,
        api: WireApi::OpenAiCompletions,
        provider: "local".into(),
        model: "test".into(),
        usage: LlmUsage::default(),
        stop_reason: StopReason::Stop,
        error_message: None,
        timestamp: 1,
    })
}

/// 【内置内核】【消息复用】无参数，核对用户文本、助手文本和工具结果均沿用原字符串缓冲区，无返回值。
#[test]
fn owned_messages_reuse_large_payloads() {
    let text = "payload".repeat(8192);
    let answer = text.clone();
    let result = text.clone();
    let pointers = [text.as_ptr(), answer.as_ptr(), result.as_ptr()];
    let messages = vec![
        LlmMessage::User {
            content: vec![ContentBlock::Text { text }],
            timestamp: 0,
        },
        assistant(vec![
            ContentBlock::Text { text: answer },
            ContentBlock::ToolCall {
                id: "call:1".into(),
                name: "read".into(),
                arguments: serde_json::json!({}),
                raw_arguments: Some("{ }".into()),
            },
        ]),
        LlmMessage::ToolResult {
            tool_call_id: "call:1".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::Text { text: result }],
            is_error: false,
            timestamp: 2,
        },
    ];
    let out = transform_owned(messages, "local", WireApi::OpenAiCompletions);
    assert_eq!(out.len(), 3);
    for (msg, ptr) in out.iter().zip(pointers) {
        let blocks = match msg {
            LlmMessage::User { content, .. } => content,
            LlmMessage::Assistant(asst) => {
                assert!(
                    matches!(&asst.content[1], ContentBlock::ToolCall { id, raw_arguments: Some(raw), .. } if id == "call_1" && raw == "{ }")
                );
                &asst.content
            }
            LlmMessage::ToolResult {
                tool_call_id,
                content,
                ..
            } => {
                assert_eq!(tool_call_id, "call_1");
                content
            }
        };
        assert!(matches!(&blocks[0], ContentBlock::Text { text } if text.as_ptr() == ptr));
    }
}

/// 【内置内核】【协议切换】无参数，验证签名与原始参数只在同一后端保留，且借用入口不改动源消息，无返回值。
#[test]
fn switching_providers_preserves_visible_content_and_matches_tool_ids() {
    let id = "调用/".to_string() + &"a".repeat(70);
    let original = vec![
        assistant(vec![
            ContentBlock::Thinking {
                thinking: "   ".into(),
                signature: Some("sig".into()),
            },
            ContentBlock::OpaqueReasoning {
                kind: "reasoning".into(),
                id: None,
                data: "opaque".into(),
                summary: Some("visible".into()),
            },
            ContentBlock::ToolCall {
                id: id.clone(),
                name: "read".into(),
                arguments: serde_json::json!({}),
                raw_arguments: Some("{ }".into()),
            },
        ]),
        LlmMessage::ToolResult {
            tool_call_id: id,
            tool_name: "read".into(),
            content: vec![],
            is_error: false,
            timestamp: 2,
        },
    ];
    let before = original.clone();
    for (api, limit) in [
        (WireApi::OpenAiResponses, 40),
        (WireApi::AnthropicMessages, 64),
        (WireApi::GoogleGenerativeAi, 64),
    ] {
        let out = transform_messages(&original, "other", api);
        let [
            LlmMessage::Assistant(asst),
            LlmMessage::ToolResult { tool_call_id, .. },
        ] = &out[..]
        else {
            panic!("工具调用与结果必须一一对应")
        };
        assert_eq!(tool_call_id, &("___".to_owned() + &"a".repeat(limit - 3)));
        assert!(
            matches!(&asst.content[..], [ContentBlock::Text { text }, ContentBlock::ToolCall { id, raw_arguments: None, .. }] if text == "<thinking>\nvisible\n</thinking>" && id == tool_call_id)
        );
    }
    assert_eq!(original, before);
}
