//! 【上下文自管理】【流式协议回归】驱动真实供应商增量解析器并核对合并后的助手正文。

use super::*;
use crate::kernel::ai::{
    gemini::GeminiAccumulator, openai_chat::OpenAiChatAccumulator,
    openai_resp::OpenAiResponsesAccumulator, sse::SseEvent,
};
use crate::kernel::tests_freehand_compaction::test_runtime;
use crate::kernel::tests_prefix_cache_helpers::make_model;
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// 【上下文自管理】【事件构造】将 payload 序列化为一个无独立事件名的流式数据包并返回。
fn event(payload: Value) -> SseEvent {
    SseEvent {
        event: None,
        data: payload.to_string(),
    }
}

/// 【上下文自管理】【协议核对】用 rx 中的增量处理 reply，校验工具前有效答复和签名不受影响，尾随确认不进入回放，无返回值。
fn verify(mut reply: AssistantMessage, mut rx: mpsc::UnboundedReceiver<StreamDelta>) {
    let mut stream = FreehandStream::default();
    let mut shown = String::new();
    while let Ok(delta) = rx.try_recv() {
        if !stream.hold(&delta) {
            match delta {
                StreamDelta::Text(text) => shown.push_str(&text),
                StreamDelta::ToolCallArguments { .. } => panic!("泄漏管理工具参数"),
                _ => {}
            }
        }
    }
    assert_eq!(shown, "answer");
    assert_eq!(reply.joined_text(), "answerafter");
    let runtime = test_runtime(std::path::Path::new("/tmp"));
    stream.finish(&mut reply, &runtime, "test");
    assert_eq!(reply.joined_text(), "answer");
    assert!(terminal::position(&reply).is_some());
}

/// 【上下文自管理】【合并文本】无参数，确认三类合并正文的协议都不会在重载时恢复工具之后的文字，无返回值。
#[tokio::test]
async fn merged_text_and_split_names_respect_the_final_write_boundary() {
    let args = json!({"ops":[{"op":"drop","ids":["1"]}]});
    // 1. 【上下文自管理】【名称分片】调用名和参数分别在两段到达，末尾正文可能早于工具就绪信号
    let model = make_model(
        "openai",
        "chat",
        WireApi::OpenAiCompletions,
        "https://example.invalid",
    );
    let (tx, rx) = mpsc::unbounded_channel();
    let mut chat = OpenAiChatAccumulator::default();
    for delta in [
        json!({"content":"answer"}),
        json!({"tool_calls":[{"index":0,"id":"c","function":{"name":"context_","arguments":""}}]}),
        json!({"tool_calls":[{"index":0,"function":{"name":"freehand","arguments":args.to_string()}}]}),
        json!({"content":"after"}),
    ] {
        chat.apply_event(&event(json!({"choices":[{"delta":delta}]})), Some(&tx));
    }
    verify(chat.finish(&model), rx);
    // 2. 【上下文自管理】【网关】外层名必须保留，内部参数用来识别末段压缩
    let model = make_model(
        "openai",
        "responses",
        WireApi::OpenAiResponses,
        "https://example.invalid",
    );
    let (tx, rx) = mpsc::unbounded_channel();
    let mut responses = OpenAiResponsesAccumulator::default();
    let wrapped = json!({"tool_name":FREEHAND_TOOL_NAME,"arguments":args});
    for payload in [
        json!({"type":"response.output_text.delta","delta":"answer"}),
        json!({"type":"response.output_item.added","item":{"type":"function_call","id":"fc","call_id":"c","name":INVOKE_TOOL_NAME}}),
        json!({"type":"response.function_call_arguments.delta","item_id":"fc","delta":wrapped.to_string()}),
        json!({"type":"response.function_call_arguments.done","item_id":"fc","arguments":wrapped.to_string()}),
        json!({"type":"response.output_text.delta","delta":"after"}),
    ] {
        responses.apply_event(&event(payload), Some(&tx));
    }
    verify(responses.finish(&model), rx);
    // 3. 【上下文自管理】【多段响应】同一数据包中的调用前后文本仍需区分
    let model = make_model(
        "google",
        "gemini",
        WireApi::GoogleGenerativeAi,
        "https://example.invalid",
    );
    let (tx, rx) = mpsc::unbounded_channel();
    let mut gemini = GeminiAccumulator::default();
    let parts = json!([{"text":"answer"},{"functionCall":{"name":FREEHAND_TOOL_NAME,"args":args}},{"text":"after"}]);
    gemini.apply_event(
        &event(json!({"candidates":[{"content":{"parts":parts}}]})),
        Some(&tx),
    );
    verify(gemini.finish(&model), rx);
}
