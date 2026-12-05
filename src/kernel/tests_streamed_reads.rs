//! 【内置内核】【四协议流式 ToolCallReady 与前导只读预执行回归测试】验证：
//! 1. Anthropic / OpenAI Responses / OpenAI Chat / Gemini 四条线协议解析完成后均精准发出 `StreamDelta::ToolCallReady`；
//! 2. 慢流响应期间前导纯只读并行工具提前并发执行并在批执行器中无重复认领；
//! 3. 遇到首个可变/写入工具立即封口，绝不越过写操作投机预读后续读工具；
//! 4. 流因 `StopReason::Length` 截断时立即丢弃并中止全部预执行句柄，绝不泄露副作用。

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::anthropic::AnthropicAccumulator;
use crate::kernel::ai::gemini::GeminiAccumulator;
use crate::kernel::ai::openai_chat::OpenAiChatAccumulator;
use crate::kernel::ai::openai_resp::OpenAiResponsesAccumulator;
use crate::kernel::ai::sse::SseEvent;
use crate::kernel::ai::{
    AssistantMessage, CacheRetention, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage,
    ModelCost, ModelSpec, StopReason, StreamDelta, StreamOptions, WireApi,
};
use crate::kernel::tools::BoxFuture;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-prefetch-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn dummy_model(api: WireApi) -> ModelSpec {
    ModelSpec {
        id: "test-model".into(),
        name: "test-model".into(),
        provider: "test".into(),
        api,
        base_url: "https://example.invalid".into(),
        api_key_env: None,
        api_key_literal: Some("k".into()),
        headers: HashMap::new(),
        reasoning: false,
        thinking_levels: Vec::new(),
        supports_images: false,
        context_window: 128_000,
        context_limit: None,
        max_tokens: 4096,
        cache_retention: CacheRetention::Short,
        cost: ModelCost::default(),
    }
}

fn drain_ready_deltas(rx: &mut mpsc::UnboundedReceiver<StreamDelta>) -> Vec<(String, String, Value)> {
    let mut out = Vec::new();
    while let Ok(delta) = rx.try_recv() {
        if let StreamDelta::ToolCallReady {
            id,
            name,
            arguments,
        } = delta
        {
            out.push((id, name, arguments));
        }
    }
    out
}

#[test]
fn four_wire_protocols_emit_tool_call_ready_deltas() {
    // 1. Anthropic Messages SSE: content_block_start -> input_json_delta -> content_block_stop
    {
        let mut acc = AnthropicAccumulator::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        acc.apply_event(
            &SseEvent {
                event: Some("content_block_start".into()),
                data: json!({
                    "index": 0,
                    "content_block": { "type": "tool_use", "id": "anth_1", "name": "read" }
                })
                .to_string(),
            },
            Some(&tx),
        );
        acc.apply_event(
            &SseEvent {
                event: Some("content_block_delta".into()),
                data: json!({
                    "index": 0,
                    "delta": { "type": "input_json_delta", "partial_json": "{\"path\":\"a.rs\"}" }
                })
                .to_string(),
            },
            Some(&tx),
        );
        assert!(drain_ready_deltas(&mut rx).is_empty());
        acc.apply_event(
            &SseEvent {
                event: Some("content_block_stop".into()),
                data: json!({ "index": 0 }).to_string(),
            },
            Some(&tx),
        );
        let ready = drain_ready_deltas(&mut rx);
        assert_eq!(ready, vec![("anth_1".into(), "read".into(), json!({ "path": "a.rs" }))]);
    }

    // 2. OpenAI Responses SSE: output_item.added -> function_call_arguments.done
    {
        let mut acc = OpenAiResponsesAccumulator::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        acc.apply_event(
            &SseEvent {
                event: Some("response.output_item.added".into()),
                data: json!({
                    "item": { "type": "function_call", "id": "fc_1", "call_id": "resp_1", "name": "grep" }
                })
                .to_string(),
            },
            Some(&tx),
        );
        acc.apply_event(
            &SseEvent {
                event: Some("response.function_call_arguments.done".into()),
                data: json!({
                    "item_id": "fc_1",
                    "arguments": "{\"pattern\":\"fn main\"}"
                })
                .to_string(),
            },
            Some(&tx),
        );
        let ready = drain_ready_deltas(&mut rx);
        assert_eq!(
            ready,
            vec![("resp_1".into(), "grep".into(), json!({ "pattern": "fn main" }))]
        );
    }

    // 3. OpenAI Chat Completions SSE: idx 0 completes as soon as idx 1 begins (and final flush on finish)
    {
        let mut acc = OpenAiChatAccumulator::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        acc.apply_event(
            &SseEvent {
                event: None,
                data: json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "chat_1",
                                "function": { "name": "read", "arguments": "{\"path\":\"one.txt\"}" }
                            }]
                        }
                    }]
                })
                .to_string(),
            },
            Some(&tx),
        );
        assert!(drain_ready_deltas(&mut rx).is_empty());
        acc.apply_event(
            &SseEvent {
                event: None,
                data: json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 1,
                                "id": "chat_2",
                                "function": { "name": "ls", "arguments": "{\"path\":\".\"}" }
                            }]
                        }
                    }]
                })
                .to_string(),
            },
            Some(&tx),
        );
        let ready_first = drain_ready_deltas(&mut rx);
        assert_eq!(
            ready_first,
            vec![("chat_1".into(), "read".into(), json!({ "path": "one.txt" }))]
        );
        acc.apply_event(
            &SseEvent {
                event: None,
                data: json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] })
                    .to_string(),
            },
            Some(&tx),
        );
        let ready_second = drain_ready_deltas(&mut rx);
        assert_eq!(
            ready_second,
            vec![("chat_2".into(), "ls".into(), json!({ "path": "." }))]
        );
        let _ = acc.finish(&dummy_model(WireApi::OpenAiCompletions));
    }

    // 4. Google Gemini SSE: functionCall arrives complete in single part
    {
        let mut acc = GeminiAccumulator::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        acc.apply_event(
            &SseEvent {
                event: None,
                data: json!({
                    "candidates": [{
                        "content": {
                            "parts": [{
                                "functionCall": { "name": "find", "args": { "pattern": "*.rs" } }
                            }]
                        }
                    }]
                })
                .to_string(),
            },
            Some(&tx),
        );
        let ready = drain_ready_deltas(&mut rx);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].1, "find");
        assert_eq!(ready[0].2, json!({ "pattern": "*.rs" }));
    }
}

struct SlowStreamMockLlm {
    steps: Mutex<VecDeque<Box<dyn Fn(&ModelSpec, Option<mpsc::UnboundedSender<StreamDelta>>) -> BoxFuture<'static, AssistantMessage> + Send + Sync>>>,
    seen: Mutex<Vec<LlmContext>>,
}

impl SlowStreamMockLlm {
    fn new(
        steps: Vec<
            Box<
                dyn Fn(&ModelSpec, Option<mpsc::UnboundedSender<StreamDelta>>) -> BoxFuture<'static, AssistantMessage>
                    + Send
                    + Sync,
            >,
        >,
    ) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn seen_contexts(&self) -> Vec<LlmContext> {
        self.seen.lock().unwrap().clone()
    }
}

impl LlmClient for SlowStreamMockLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, AssistantMessage> {
        self.seen.lock().unwrap().push(context.clone());
        let step = self.steps.lock().unwrap().pop_front();
        match step {
            Some(f) => f(model, delta_tx),
            None => {
                let model = model.clone();
                Box::pin(async move {
                    AssistantMessage {
                        content: vec![ContentBlock::Text { text: "done".into() }],
                        api: model.api,
                        provider: model.provider,
                        model: model.id,
                        usage: LlmUsage::default(),
                        stop_reason: StopReason::Stop,
                        error_message: None,
                        timestamp: 1,
                    }
                })
            }
        }
    }
}

async fn wait_ready(rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let evt = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("SessionReady timeout")
            .expect("channel closed");
        if let AcpEvent::SessionReady { session_id, .. } = evt {
            return session_id;
        }
    }
}

async fn wait_prompt_done(rx: &mut mpsc::UnboundedReceiver<AcpEvent>, pid: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        let evt = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("PromptFinished timeout")
            .expect("channel closed");
        if matches!(evt, AcpEvent::PromptFinished { prompt_id, .. } if prompt_id == pid) {
            return;
        }
    }
}

#[tokio::test]
async fn streamed_prefetch_executes_during_stream_and_seals_at_first_write() {
    let ws = temp_ws("prefetch-seal");
    let first_file = ws.join("first.txt");
    let second_file = ws.join("second.txt");
    std::fs::write(&first_file, "BEFORE_STREAM_END").unwrap();
    std::fs::write(&second_file, "BEFORE_STREAM_END").unwrap();

    // 确定性零竞态验证：
    // 1. 流发出 read(first.txt) -> 100ms 后将 first.txt 改写为 LATE_DURING_STREAM；若预读已生效必读到 BEFORE_STREAM_END；
    // 2. 流接着发出 write(unrelated.txt)（触发封口）-> 再发 read(second.txt) -> 100ms 后将 second.txt 改写为 LATE_DURING_STREAM；
    //    由于已封口，read(second.txt) 必须在流结束后才执行，必读到 LATE_DURING_STREAM！
    let first_path_for_stream = first_file.clone();
    let second_path_for_stream = second_file.clone();
    let stream_mutated = Arc::new(AtomicBool::new(false));
    let stream_mutated_c = Arc::clone(&stream_mutated);

    let llm = Arc::new(SlowStreamMockLlm::new(vec![
        Box::new(move |model, delta_tx| {
            let model = model.clone();
            let first_p = first_path_for_stream.clone();
            let second_p = second_path_for_stream.clone();
            let mutated_flag = Arc::clone(&stream_mutated_c);
            Box::pin(async move {
                if let Some(tx) = delta_tx {
                    let _ = tx.send(StreamDelta::ToolCallReady {
                        id: "c_read_1".into(),
                        name: "read".into(),
                        arguments: json!({ "path": "first.txt" }),
                    });
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    let _ = std::fs::write(&first_p, "LATE_DURING_STREAM");

                    let _ = tx.send(StreamDelta::ToolCallReady {
                        id: "c_write".into(),
                        name: "write".into(),
                        arguments: json!({ "path": "unrelated.txt", "content": "WROTE" }),
                    });
                    let _ = tx.send(StreamDelta::ToolCallReady {
                        id: "c_read_2".into(),
                        name: "read".into(),
                        arguments: json!({ "path": "second.txt" }),
                    });
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    let _ = std::fs::write(&second_p, "LATE_DURING_STREAM");
                    mutated_flag.store(true, Ordering::SeqCst);
                }
                AssistantMessage {
                    content: vec![
                        ContentBlock::ToolCall {
                            id: "c_read_1".into(),
                            name: "read".into(),
                            arguments: json!({ "path": "first.txt" }),
                            raw_arguments: None,
                        },
                        ContentBlock::ToolCall {
                            id: "c_write".into(),
                            name: "write".into(),
                            arguments: json!({ "path": "unrelated.txt", "content": "WROTE" }),
                            raw_arguments: None,
                        },
                        ContentBlock::ToolCall {
                            id: "c_read_2".into(),
                            name: "read".into(),
                            arguments: json!({ "path": "second.txt" }),
                            raw_arguments: None,
                        },
                    ],
                    api: model.api,
                    provider: model.provider,
                    model: model.id,
                    usage: LlmUsage::default(),
                    stop_reason: StopReason::ToolUse,
                    error_message: None,
                    timestamp: 1,
                }
            })
        }),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        None,
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_ready(&mut ev_rx).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "streamed prefetch test".into(),
        images: Vec::new(),
    });
    wait_prompt_done(&mut ev_rx, 1).await;

    assert!(stream_mutated.load(Ordering::SeqCst));
    let seen = llm.seen_contexts();
    assert_eq!(seen.len(), 2);

    let mut read1_out = String::new();
    let mut read2_out = String::new();
    for msg in &seen[1].messages {
        if let LlmMessage::ToolResult {
            tool_call_id,
            content,
            ..
        } = msg
        {
            let txt: String = content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            if tool_call_id == "c_read_1" {
                read1_out = txt;
            } else if tool_call_id == "c_read_2" {
                read2_out = txt;
            }
        }
    }
    assert!(
        read1_out.contains("BEFORE_STREAM_END"),
        "前导只读工具必须在流结束前已启动预读并在批执行器中被认领，实际: {read1_out}"
    );
    assert!(
        read2_out.contains("LATE_DURING_STREAM"),
        "遇 write 必须立即封口，禁止投机预读后置读工具，实际: {read2_out}"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn streamed_prefetch_drops_cleanly_on_max_tokens_truncation() {
    let ws = temp_ws("prefetch-trunc");
    std::fs::write(ws.join("doc.txt"), "DOC_BODY").unwrap();

    let llm = Arc::new(SlowStreamMockLlm::new(vec![
        Box::new(|model, delta_tx| {
            let model = model.clone();
            Box::pin(async move {
                if let Some(tx) = delta_tx {
                    let _ = tx.send(StreamDelta::ToolCallReady {
                        id: "c_trunc".into(),
                        name: "read".into(),
                        arguments: json!({ "path": "doc.txt" }),
                    });
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                AssistantMessage {
                    content: vec![ContentBlock::ToolCall {
                        id: "c_trunc".into(),
                        name: "read".into(),
                        arguments: json!({ "path": "doc.txt" }),
                        raw_arguments: None,
                    }],
                    api: model.api,
                    provider: model.provider,
                    model: model.id,
                    usage: LlmUsage::default(),
                    stop_reason: StopReason::Length,
                    error_message: None,
                    timestamp: 1,
                }
            })
        }),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        None,
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_ready(&mut ev_rx).await;

    let start = Instant::now();
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "truncated stream".into(),
        images: Vec::new(),
    });
    wait_prompt_done(&mut ev_rx, 1).await;
    assert!(start.elapsed() < Duration::from_secs(5));

    let seen = llm.seen_contexts();
    assert_eq!(seen.len(), 2);
    let truncated_err = seen[1].messages.iter().any(|m| match m {
        LlmMessage::ToolResult {
            tool_call_id,
            is_error: true,
            content,
            ..
        } if tool_call_id == "c_trunc" => content.iter().any(|b| {
            matches!(b, ContentBlock::Text { text } if text.contains("truncated by max_tokens"))
        }),
        _ => false,
    });
    assert!(
        truncated_err,
        "StopReason::Length 截断时必须丢弃预读结果并返回截断错误"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}
