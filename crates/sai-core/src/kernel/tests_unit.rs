#![allow(unused_imports)]
use super::tests_unit_helpers::*;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::acp::{ElicitationRequest, PermissionRequest, PlanItem};
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::ai::anthropic::{self, AnthropicAccumulator};
use crate::kernel::ai::gemini::{self, GeminiAccumulator};
use crate::kernel::ai::openai_chat::{self, OpenAiChatAccumulator};
use crate::kernel::ai::openai_resp::{self, OpenAiResponsesAccumulator};
use crate::kernel::ai::sse::{SseEvent, SseParser};
use crate::kernel::ai::transform::transform_messages;
use crate::kernel::ai::{
    AssistantMessage, CacheRetention, ContentBlock, LlmContext, LlmMessage, LlmUsage, ModelCost,
    ModelSpec, StopReason, StreamDelta, StreamOptions, ThinkingLevel, WireApi,
};
use crate::kernel::config::{ModelRegistry, parse_model_shorthand};
use crate::kernel::session::compaction::{
    CompactionSettings, extract_file_operations, find_safe_cut_index, should_auto_compact,
};
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::session::{SessionEntryKind, SessionTree};
use crate::kernel::tools::bash::BashTool;
use crate::kernel::tools::edit::{EditPatch, EditTool, apply_edits_normalized};
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::tools::read::ReadTool;
use crate::kernel::tools::search::{FindTool, GrepTool, LsTool};
use crate::kernel::tools::truncate::{truncate_head, truncate_tail};
use crate::kernel::tools::write::WriteTool;
use crate::kernel::tools::{
    BoxFuture, ElicitationAnswer, InteractiveHost, KernelTool, ToolContext,
};

#[test]
fn sse_parser_handles_split_utf8_crlf_and_multiline_data() {
    let mut parser = SseParser::default();
    let payload = "event: message_delta\r\ndata: {\"text\":\"你好"
        .as_bytes()
        .to_vec();
    let mut part1 = payload[..payload.len() - 1].to_vec();
    let mut part2 = vec![payload[payload.len() - 1]];
    part2.extend_from_slice(b"\"}\r\ndata: line2\r\n\r\n");

    assert!(parser.push_bytes(&part1).is_empty());
    let events = parser.push_bytes(&part2);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event.as_deref(), Some("message_delta"));
    assert_eq!(events[0].data, "{\"text\":\"你好\"}\nline2");
    part1.clear();
}

#[test]
fn openai_chat_accumulator_merges_thinking_text_tools_and_usage() {
    let model = sample_model("openai", "gpt-4.1", WireApi::OpenAiCompletions);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut acc = OpenAiChatAccumulator::default();

    let chunks = [
        r#"{"choices":[{"delta":{"reasoning_content":"先分析"}}]}"#,
        r#"{"choices":[{"delta":{"content":"好的"}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read","arguments":"{\"path\":"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.rs\"}"}}]},"finish_reason":"tool_calls"}]}"#,
        r#"{"usage":{"prompt_tokens":1000,"completion_tokens":200,"total_tokens":1200,"prompt_tokens_details":{"cached_tokens":400}}}"#,
        "[DONE]",
    ];
    for raw in chunks {
        let cont = acc.apply_event(
            &SseEvent {
                event: None,
                data: raw.into(),
            },
            Some(&tx),
        );
        if raw == "[DONE]" {
            assert!(!cont);
        }
    }

    let msg = acc.finish(&model);
    assert_eq!(msg.stop_reason, StopReason::ToolUse);
    assert_eq!(msg.usage.input, 600);
    assert_eq!(msg.usage.cache_read, 400);
    assert_eq!(msg.usage.output, 200);
    assert_eq!(msg.tool_calls().len(), 1);
    assert_eq!(msg.tool_calls()[0].1, "read");
    assert_eq!(msg.tool_calls()[0].2["path"], "a.rs");
    assert!(matches!(rx.try_recv().unwrap(), StreamDelta::Thinking(_)));
    assert!(matches!(rx.try_recv().unwrap(), StreamDelta::Text(_)));

    let body = openai_chat::build_request_body(
        &model,
        &LlmContext {
            system_prompt: "sys".into(),
            messages: vec![LlmMessage::User {
                content: vec![ContentBlock::Text { text: "hi".into() }],
                timestamp: 1,
            }],
            tools: Vec::new(),
        },
        &StreamOptions::default(),
    );
    assert_eq!(body["model"], "gpt-4.1");
}

#[test]
fn openai_responses_gateway_reasoning_text_and_summary_fallback() {
    // 1. 兼容 gateway-vercel-sh 的 response.reasoning_text.delta 流式思考链。
    let model = sample_model(
        "magpie",
        "gateway-vercel-sh/deepseek/deepseek-v4.1-flash-1214",
        WireApi::OpenAiResponses,
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut acc = OpenAiResponsesAccumulator::default();
    let events = [
        json!({
            "type": "response.output_item.added",
            "item": {"type": "reasoning", "id": "rs_1", "summary": []}
        }),
        json!({
            "type": "response.reasoning_text.delta",
            "delta": "先分析"
        }),
        json!({
            "type": "response.reasoning_text.delta",
            "delta": "再回答"
        }),
        json!({
            "type": "response.reasoning_text.done",
            "text": "先分析再回答"
        }),
        json!({
            "type": "response.output_item.done",
            "item": {
                "id": "rs_1",
                "status": "completed",
                "summary": [{"text": "先分析再回答", "type": "summary_text"}],
                "type": "reasoning"
            }
        }),
        json!({"type": "response.output_text.delta", "delta": "结论"}),
        json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "usage": {
                    "input_tokens": 10,
                    "output_tokens": 5,
                    "total_tokens": 15,
                    "output_tokens_details": {"reasoning_tokens": 3}
                }
            }
        }),
    ];
    for event in events {
        let keep_going = acc.apply_event(
            &SseEvent {
                event: None,
                data: event.to_string(),
            },
            Some(&tx),
        );
        assert_eq!(keep_going, event["type"] != "response.completed");
    }
    let msg = acc.finish(&model);
    assert!(matches!(
        &msg.content[0],
        ContentBlock::Thinking { thinking, .. } if thinking == "先分析再回答"
    ));
    assert_eq!(msg.joined_text(), "结论");
    assert_eq!(msg.usage.thought, 3);
    let mut thinking_deltas = String::new();
    let mut text_deltas = String::new();
    while let Ok(delta) = rx.try_recv() {
        match delta {
            StreamDelta::Thinking(text) => thinking_deltas.push_str(&text),
            StreamDelta::Text(text) => text_deltas.push_str(&text),
            _ => {}
        }
    }
    assert_eq!(thinking_deltas, "先分析再回答");
    assert_eq!(text_deltas, "结论");

    // 2. 只有 reasoning output_item.done 的 summary 时，也能补齐思考内容。
    let mut fallback = OpenAiResponsesAccumulator::default();
    assert!(
        fallback.apply_event(
            &SseEvent {
                event: None,
                data: json!({
                    "type": "response.output_item.done",
                    "item": {
                        "id": "rs_2",
                        "status": "completed",
                        "summary": [{"text": "离线思考", "type": "summary_text"}],
                        "type": "reasoning"
                    }
                })
                .to_string(),
            },
            None,
        )
    );
    assert!(fallback.apply_event(
        &SseEvent {
            event: None,
            data: json!({"type": "response.output_text.delta", "delta": "答案"}).to_string(),
        },
        None,
    ));
    let fallback_msg = fallback.finish(&model);
    assert!(matches!(
        &fallback_msg.content[0],
        ContentBlock::Thinking { thinking, .. } if thinking == "离线思考"
    ));
    assert_eq!(fallback_msg.joined_text(), "答案");
}

#[test]
fn openai_responses_replays_plain_reasoning_item_for_followup_turn() {
    let model = sample_model(
        "magpie",
        "gateway-vercel-sh/deepseek/deepseek-v4.1-flash-1214",
        WireApi::OpenAiResponses,
    );
    let mut acc = OpenAiResponsesAccumulator::default();
    let events = [
        json!({
            "type": "response.reasoning_text.delta",
            "delta": "先检查冲突，再修复。"
        }),
        json!({
            "type": "response.output_item.done",
            "item": {
                "id": "rs_replay_1",
                "status": "completed",
                "summary": [{"text": "先检查冲突，再修复。", "type": "summary_text"}],
                "type": "reasoning"
            }
        }),
        json!({
            "type": "response.output_item.done",
            "item": {
                "id": "fc_replay_1",
                "call_id": "call_replay_1",
                "name": "exec",
                "arguments": "{\"code\":\"1+1\"}",
                "type": "function_call"
            }
        }),
        json!({
            "type": "response.completed",
            "response": {"status": "completed"}
        }),
    ];
    for event in events {
        acc.apply_event(
            &SseEvent {
                event: None,
                data: event.to_string(),
            },
            None,
        );
    }
    let asst = acc.finish(&model);
    assert!(matches!(
        &asst.content[0],
        ContentBlock::Thinking { signature: Some(sig), .. }
            if sig.contains("rs_replay_1")
    ));

    let body = openai_resp::build_request_body(
        &model,
        &LlmContext {
            system_prompt: "sys".into(),
            messages: vec![
                LlmMessage::User {
                    content: vec![ContentBlock::Text {
                        text: "fix conflict".into(),
                    }],
                    timestamp: 1,
                },
                LlmMessage::Assistant(asst),
                LlmMessage::ToolResult {
                    tool_call_id: "call_replay_1".into(),
                    tool_name: "exec".into(),
                    content: vec![ContentBlock::Text {
                        text: "done".into(),
                    }],
                    is_error: false,
                    timestamp: 2,
                },
            ],
            tools: Vec::new(),
        },
        &StreamOptions::default(),
    );
    let input = body["input"].as_array().expect("input array");
    let reasoning_pos = input
        .iter()
        .position(|item| item["type"] == "reasoning" && item["id"] == "rs_replay_1")
        .expect("plain reasoning item should be replayed");
    let call_pos = input
        .iter()
        .position(|item| item["type"] == "function_call" && item["call_id"] == "call_replay_1")
        .expect("function call should be replayed");
    let output_pos = input
        .iter()
        .position(|item| {
            item["type"] == "function_call_output" && item["call_id"] == "call_replay_1"
        })
        .expect("function call output should be replayed");
    assert!(reasoning_pos < call_pos && call_pos < output_pos);
    assert_eq!(
        input[reasoning_pos]["summary"][0]["text"],
        "先检查冲突，再修复。"
    );
    assert!(input[reasoning_pos].get("encrypted_content").is_none());
}

#[test]
fn openai_responses_and_anthropic_and_gemini_accumulators_parse_all_blocks() {
    // 1. OpenAI Responses
    let oai = sample_model("openai", "gpt-5", WireApi::OpenAiResponses);
    let mut r_acc = OpenAiResponsesAccumulator::default();
    assert!(r_acc.apply_event(
        &SseEvent {
            event: None,
            data: r#"{"type":"response.reasoning_summary_text.delta","delta":"推理中"}"#.into(),
        },
        None,
    ));
    assert!(r_acc.apply_event(
        &SseEvent {
            event: None,
            data: r#"{"type":"response.output_text.delta","delta":"结论"}"#.into(),
        },
        None,
    ));
    assert!(r_acc.apply_event(
        &SseEvent {
            event: None,
            data: r#"{"type":"response.output_item.added","item":{"type":"function_call","id":"fc_1","call_id":"call_r1","name":"ls","arguments":""}}"#.into(),
        },
        None,
    ));
    assert!(r_acc.apply_event(
        &SseEvent {
            event: None,
            data: r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"path\":\".\"}"}"#.into(),
        },
        None,
    ));
    assert!(!r_acc.apply_event(
        &SseEvent {
            event: None,
            data: r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":500,"output_tokens":50,"total_tokens":550}}}"#.into(),
        },
        None,
    ));
    let r_msg = r_acc.finish(&oai);
    assert_eq!(r_msg.joined_text(), "结论");
    assert!(matches!(
        &r_msg.content[0],
        ContentBlock::Thinking { thinking, .. } if thinking == "推理中"
    ));
    assert_eq!(r_msg.tool_calls().len(), 1);
    assert_eq!(r_msg.tool_calls()[0].0, "call_r1");
    let r_body = openai_resp::build_request_body(
        &oai,
        &LlmContext {
            system_prompt: "sys".into(),
            messages: Vec::new(),
            tools: Vec::new(),
        },
        &StreamOptions {
            thinking_level: ThinkingLevel::High,
            session_id: Some("s1".into()),
            cache_retention: CacheRetention::Short,
            ..StreamOptions::default()
        },
    );
    assert_eq!(r_body["prompt_cache_key"], "s1");

    // 2. Anthropic Messages
    let claude = sample_model("anthropic", "claude-sonnet-4-6", WireApi::AnthropicMessages);
    let mut a_acc = AnthropicAccumulator::default();
    let a_events = [
        r#"{"type":"message_start","message":{"usage":{"input_tokens":300,"cache_read_input_tokens":100,"cache_creation_input_tokens":50}}}"#,
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"思考"}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig_abc"}}"#,
        r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"read"}}"#,
        r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"Cargo.toml\"}"}}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":80}}"#,
        r#"{"type":"message_stop"}"#,
    ];
    for raw in a_events {
        a_acc.apply_event(
            &SseEvent {
                event: None,
                data: raw.into(),
            },
            None,
        );
    }
    let a_msg = a_acc.finish(&claude);
    assert_eq!(a_msg.stop_reason, StopReason::ToolUse);
    assert_eq!(a_msg.usage.cache_read, 100);
    assert!(matches!(
        &a_msg.content[0],
        ContentBlock::Thinking { signature: Some(s), .. } if s == "sig_abc"
    ));
    let a_body = anthropic::build_request_body(
        &claude,
        &LlmContext {
            system_prompt: "sys".into(),
            messages: vec![LlmMessage::User {
                content: vec![ContentBlock::Text { text: "go".into() }],
                timestamp: 1,
            }],
            tools: Vec::new(),
        },
        &StreamOptions {
            thinking_level: ThinkingLevel::Medium,
            cache_retention: CacheRetention::Short,
            ..StreamOptions::default()
        },
    );
    assert_eq!(a_body["thinking"]["type"], "enabled");
    assert_eq!(a_body["system"][0]["cache_control"]["type"], "ephemeral");

    // 3. Google Gemini
    let gem = sample_model("google", "gemini-2.5-pro", WireApi::GoogleGenerativeAi);
    let mut g_acc = GeminiAccumulator::default();
    g_acc.apply_event(
        &SseEvent {
            event: None,
            data: r#"{"candidates":[{"content":{"parts":[{"thought":true,"text":"思索","thoughtSignature":"gsig"},{"text":"答复"},{"functionCall":{"id":"g1","name":"grep","args":{"pattern":"main"}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":400,"candidatesTokenCount":60,"thoughtsTokenCount":20,"totalTokenCount":480}}"#.into(),
        },
        None,
    );
    let g_msg = g_acc.finish(&gem);
    assert_eq!(g_msg.joined_text(), "答复");
    assert_eq!(g_msg.tool_calls()[0].1, "grep");
    assert_eq!(g_msg.usage.thought, 20);
    let g_body = gemini::build_request_body(
        &gem,
        &LlmContext {
            system_prompt: "sys".into(),
            messages: vec![LlmMessage::Assistant(g_msg)],
            tools: Vec::new(),
        },
        &StreamOptions {
            thinking_level: ThinkingLevel::Low,
            ..StreamOptions::default()
        },
    );
    assert_eq!(
        g_body["generationConfig"]["thinkingConfig"]["includeThoughts"],
        true
    );
}

#[test]
fn transform_messages_sanitizes_cross_provider_thinking_and_repairs_orphan_calls() {
    let asst = AssistantMessage {
        content: vec![
            ContentBlock::Thinking {
                thinking: "secret".into(),
                signature: Some("anthropic_sig".into()),
            },
            ContentBlock::ToolCall {
                id: "bad:id/with spaces".into(),
                name: "read".into(),
                arguments: json!({"path": "a.rs"}),
                raw_arguments: None,
            },
        ],
        api: WireApi::AnthropicMessages,
        provider: "anthropic".into(),
        model: "claude-sonnet-4-6".into(),
        usage: LlmUsage::default(),
        stop_reason: StopReason::ToolUse,
        error_message: None,
        timestamp: 1,
    };
    let out = transform_messages(
        &[
            LlmMessage::Assistant(asst),
            LlmMessage::User {
                content: vec![ContentBlock::Text {
                    text: "next".into(),
                }],
                timestamp: 2,
            },
        ],
        "openai",
        WireApi::OpenAiCompletions,
    );
    // 1. 应插入一条合成错误 ToolResult 补齐孤立 ToolCall
    assert_eq!(out.len(), 3);
    assert!(matches!(
        &out[1],
        LlmMessage::ToolResult { is_error: true, .. }
    ));
    // 2. 跨供应商后原签名被剥离，思考转为文本块
    if let LlmMessage::Assistant(a) = &out[0] {
        assert!(matches!(&a.content[0], ContentBlock::Text { text } if text.contains("secret")));
        if let ContentBlock::ToolCall { id, .. } = &a.content[1] {
            assert!(!id.contains(':'));
            assert!(!id.contains(' '));
        } else {
            panic!("expected tool call");
        }
    } else {
        panic!("expected assistant");
    }
}

#[test]
fn model_registry_parses_shorthand_and_custom_models_json() {
    let (p, m, t) = parse_model_shorthand(None, Some("anthropic/claude-sonnet-4-6:high"));
    assert_eq!(p.as_deref(), Some("anthropic"));
    assert_eq!(m.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!(t, Some(ThinkingLevel::High));

    let dir = temp_test_dir("models-json");
    let cfg_path = dir.join("models.json");
    std::fs::write(
        &cfg_path,
        r#"{
            "defaultProvider": "local-vllm",
            "defaultModel": "qwen3-coder",
            "providers": {
                "local-vllm": {
                    "baseUrl": "http://127.0.0.1:8000/v1",
                    "api": "openai-completions",
                    "models": [
                        { "id": "qwen3-coder", "name": "Qwen3 Coder", "reasoning": true, "contextWindow": 131072 }
                    ]
                }
            }
        }"#,
    )
    .unwrap();
    let launch = BuiltinLaunchConfig {
        models_path: Some(cfg_path),
        ..BuiltinLaunchConfig::default()
    };
    let reg = ModelRegistry::load(&launch);
    let def = reg.default_model();
    assert_eq!(def.provider, "local-vllm");
    assert_eq!(def.id, "qwen3-coder");
    assert_eq!(def.context_window, 131_072);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn core_tools_read_write_edit_bash_and_search_work_end_to_end() {
    let dir = temp_test_dir("tools");
    let ctx = make_tool_ctx(dir.clone());

    // 1. Write 带 CRLF 内容文件
    let w_out = WriteTool
        .execute(
            "c1",
            json!({ "path": "src/demo.txt", "content": "\u{feff}line1\r\nline2  \r\nline3\r\n" }),
            ctx.clone(),
        )
        .await;
    assert!(!w_out.is_error);
    assert_eq!(w_out.diffs.len(), 1);

    // 2. Edit 保留 BOM 与 CRLF 并支持跨行行尾空白宽松匹配与多块非重叠替换
    let e_out = EditTool
        .execute(
            "c2",
            json!({
                "path": "src/demo.txt",
                "edits": [
                    { "oldText": "line1", "newText": "LINE_ONE" },
                    { "oldText": "line2\nline3", "newText": "LINE_TWO\nline3" }
                ]
            }),
            ctx.clone(),
        )
        .await;
    assert!(!e_out.is_error, "edit failed: {}", e_out.display_output);
    assert_eq!(e_out.diffs.len(), 1);
    let disk = std::fs::read_to_string(dir.join("src/demo.txt")).unwrap();
    assert!(disk.starts_with('\u{feff}'));
    assert!(disk.contains("LINE_ONE\r\nLINE_TWO\r\nline3\r\n"));

    // 3. Edit 拒绝重叠区间
    let overlap = apply_edits_normalized(
        "abcdef",
        &[
            EditPatch {
                old_text: "abcd".into(),
                new_text: "1".into(),
            },
            EditPatch {
                old_text: "cdef".into(),
                new_text: "2".into(),
            },
        ],
        "f.txt",
    );
    assert!(overlap.is_err());

    // 4. Read 分页读取
    let r_out = ReadTool
        .execute(
            "c3",
            json!({ "path": "src/demo.txt", "offset": 2, "limit": 1 }),
            ctx.clone(),
        )
        .await;
    assert!(!r_out.is_error);
    assert!(r_out.display_output.contains("LINE_TWO"));
    assert!(r_out.display_output.contains("offset=3"));

    // 5. Grep / Find / Ls
    let g_out = GrepTool
        .execute(
            "c4",
            json!({ "pattern": "line_one", "ignoreCase": true, "glob": "*.txt" }),
            ctx.clone(),
        )
        .await;
    assert!(!g_out.is_error);
    assert!(g_out.display_output.contains("src/demo.txt:1:"));

    let f_out = FindTool
        .execute("c5", json!({ "pattern": "*.txt" }), ctx.clone())
        .await;
    assert!(f_out.display_output.contains("src/demo.txt"));

    let l_out = LsTool
        .execute("c6", json!({ "path": "." }), ctx.clone())
        .await;
    assert!(l_out.display_output.contains("src/"));

    // 6. Bash 执行与实时流式输出增量
    let streamed = Arc::new(std::sync::Mutex::new(String::new()));
    let streamed_c = Arc::clone(&streamed);
    let mut bash_ctx = ctx.clone();
    bash_ctx.on_output_delta = Arc::new(move |chunk| {
        streamed_c.lock().unwrap().push_str(&chunk);
    });
    let b_out = BashTool
        .execute(
            "c7",
            json!({ "command": "echo hello_kernel_bash" }),
            bash_ctx,
        )
        .await;
    assert!(!b_out.is_error);
    assert!(b_out.display_output.contains("hello_kernel_bash"));
    assert!(streamed.lock().unwrap().contains("hello_kernel_bash"));

    // 7. 截断边界安全检查（中文多字节字符不 panic）
    let long_zh = "中文测试行\n".repeat(100);
    let head = truncate_head(&long_zh, 5, 40);
    assert!(head.truncated);
    let tail = truncate_tail(&long_zh, 5, 40);
    assert!(tail.truncated);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tree_session_jsonl_branching_fork_and_compaction_cut_work() {
    let dir = temp_test_dir("sessions");
    let store = JsonlSessionStore::new(dir.clone());
    let mut tree = SessionTree::new("/repo/sai-agent".into(), None);
    let path = store.create(&tree).unwrap();

    let e1 = tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "第一问：读取 Cargo.toml".into(),
            }],
            timestamp: 1,
        },
    });
    store.append(&path, &e1).unwrap();

    let e2 = tree.append(SessionEntryKind::Message {
        message: LlmMessage::Assistant(AssistantMessage {
            content: vec![ContentBlock::ToolCall {
                id: "tc1".into(),
                name: "read".into(),
                arguments: json!({ "path": "Cargo.toml" }),
                raw_arguments: None,
            }],
            api: WireApi::AnthropicMessages,
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            usage: LlmUsage {
                input: 1000,
                output: 100,
                total_tokens: 1100,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 2,
        }),
    });
    store.append(&path, &e2).unwrap();

    let e3 = tree.append(SessionEntryKind::Message {
        message: LlmMessage::ToolResult {
            tool_call_id: "tc1".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::Text {
                text: "[package]".into(),
            }],
            is_error: false,
            timestamp: 3,
        },
    });
    store.append(&path, &e3).unwrap();

    let e4 = tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "第二问：总结一下".into(),
            }],
            timestamp: 4,
        },
    });
    store.append(&path, &e4).unwrap();

    // 1. 切分点应落在第二问 User 边界，绝不拆开 tc1 与其 ToolResult
    let active_path = tree.path_to_leaf();
    let cut = find_safe_cut_index(&active_path, 1).unwrap();
    assert_eq!(active_path[cut].id, e4.id);
    let (reads, mods) = extract_file_operations(&active_path[..cut]);
    assert_eq!(reads, vec!["Cargo.toml".to_string()]);
    assert!(mods.is_empty());
    assert!(should_auto_compact(
        170_000,
        200_000,
        CompactionSettings::default()
    ));

    // 2. 写入压缩节点后 build_context 应以摘要 + e4 构成，跳过 e1..e3
    let comp = tree.append(SessionEntryKind::Compaction {
        summary: "已读取 Cargo.toml".into(),
        first_kept_entry_id: Some(e4.id.clone()),
        tokens_before: 1200,
        read_files: reads,
        modified_files: mods,
        incremental: false,
        archived_from_id: None,
        archived_to_id: None,
        is_snip: false,
        is_freehand_handoff: false,
    });
    store.append(&path, &comp).unwrap();
    let ctx = tree.build_context();
    assert_eq!(ctx.messages.len(), 2);

    // 3. 分支跳转回 e1 后追加新分支并落盘，重新加载仍指向新分支
    let nav = tree.navigate_to(&e1.id[..6]).unwrap();
    store.append(&path, &nav).unwrap();
    let branch_b = tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "分支 B".into(),
            }],
            timestamp: 5,
        },
    });
    store.append(&path, &branch_b).unwrap();

    let (_, reloaded) = store
        .load(&tree.header.id, Some("/repo/sai-agent"))
        .unwrap();
    assert_eq!(reloaded.leaf_id.as_deref(), Some(branch_b.id.as_str()));
    assert_eq!(reloaded.build_context().messages.len(), 2);
    assert!(reloaded.render_tree_outline().contains("[active]"));

    // 4. Fork 新会话与 list_sessions 检索
    let forked = reloaded.fork_from(None, "/repo/sai-agent".into()).unwrap();
    assert_eq!(
        forked.header.parent_session.as_deref(),
        Some(tree.header.id.as_str())
    );
    store.create(&forked).unwrap();
    let listed = store.list(Some("/repo/sai-agent"));
    assert_eq!(listed.len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}
