//! 【内置内核】【核心单元测试】覆盖 SSE 解析、4 条模型线协议、跨供应商消息清洗、
//! `models.json` 配置加载、核心文件与命令工具以及树状 JSONL 会话与压缩逻辑。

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

struct NoopHost;

impl InteractiveHost for NoopHost {
    fn request_permission<'a>(&'a self, _req: PermissionRequest) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { Some("allow_once".into()) })
    }

    fn request_elicitation<'a>(
        &'a self,
        _req: ElicitationRequest,
    ) -> BoxFuture<'a, Option<ElicitationAnswer>> {
        Box::pin(async { None })
    }

    fn update_plan(&self, _session_id: &str, _items: Vec<PlanItem>) {}
}

fn temp_test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-kernel-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn sample_model(provider: &str, id: &str, api: WireApi) -> ModelSpec {
    ModelSpec {
        id: id.into(),
        name: id.into(),
        provider: provider.into(),
        api,
        base_url: "http://127.0.0.1:9999".into(),
        api_key_env: None,
        api_key_literal: Some("test-key".into()),
        headers: HashMap::new(),
        reasoning: true,
        thinking_levels: Vec::new(),
        supports_images: true,
        context_window: 200_000,
        context_limit: None,
        max_tokens: 8_192,
        cost: ModelCost {
            input: 3.0,
            output: 15.0,
            cache_read: 0.3,
            cache_write: 3.75,
        },
    }
}

fn make_tool_ctx(cwd: PathBuf) -> ToolContext {
    let (_tx, cancel) = watch::channel(false);
    ToolContext {
        session_id: "sess-unit".into(),
        cwd,
        extra_env: Vec::new(),
        file_locks: Arc::new(FileLockTable::default()),
        cancel,
        on_output_delta: Arc::new(|_| {}),
        host: Arc::new(NoopHost),
        background_tasks: None,
    }
}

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
    assert_eq!(g_body["generationConfig"]["thinkingConfig"]["includeThoughts"], true);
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
    assert!(matches!(&out[1], LlmMessage::ToolResult { is_error: true, .. }));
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

    let l_out = LsTool.execute("c6", json!({ "path": "." }), ctx.clone()).await;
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
    assert!(should_auto_compact(170_000, 200_000, CompactionSettings::default()));

    // 2. 写入压缩节点后 build_context 应以摘要 + e4 构成，跳过 e1..e3
    let comp = tree.append(SessionEntryKind::Compaction {
        summary: "已读取 Cargo.toml".into(),
        first_kept_entry_id: Some(e4.id.clone()),
        tokens_before: 1200,
        read_files: reads,
        modified_files: mods,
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

    let (_, reloaded) = store.load(&tree.header.id, Some("/repo/sai-agent")).unwrap();
    assert_eq!(reloaded.leaf_id.as_deref(), Some(branch_b.id.as_str()));
    assert_eq!(reloaded.build_context().messages.len(), 2);
    assert!(reloaded.render_tree_outline().contains("[active]"));

    // 4. Fork 新会话与 list_sessions 检索
    let forked = reloaded.fork_from(None, "/repo/sai-agent".into()).unwrap();
    assert_eq!(forked.header.parent_session.as_deref(), Some(tree.header.id.as_str()));
    store.create(&forked).unwrap();
    let listed = store.list(Some("/repo/sai-agent"));
    assert_eq!(listed.len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn openai_effort_mapping_supports_max_xhigh_off_none_and_tool_reasoning_content() {
    // 1. magpie / workbuddy/deepseek-v4.1-flash（支持 off/low/high/max）
    let mut ds = sample_model(
        "local",
        "workbuddy/deepseek-v4.1-flash",
        WireApi::OpenAiCompletions,
    );
    ds.base_url = "http://127.0.0.1:3425".into();
    ds.thinking_levels = vec![
        ThinkingLevel::Off,
        ThinkingLevel::Low,
        ThinkingLevel::High,
        ThinkingLevel::Max,
    ];
    let ctx = LlmContext {
        system_prompt: "sys".into(),
        messages: vec![
            LlmMessage::User {
                content: vec![ContentBlock::Text { text: "hi".into() }],
                timestamp: 1,
            },
            LlmMessage::Assistant(AssistantMessage {
                content: vec![
                    ContentBlock::Thinking {
                        thinking: "先检查文件".into(),
                        signature: None,
                    },
                    ContentBlock::ToolCall {
                        id: "call_1".into(),
                        name: "read".into(),
                        arguments: json!({"path": "a.rs"}),
                    },
                ],
                api: WireApi::OpenAiCompletions,
                provider: "local".into(),
                model: ds.id.clone(),
                usage: LlmUsage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: 2,
            }),
            LlmMessage::ToolResult {
                tool_call_id: "call_1".into(),
                tool_name: "read".into(),
                content: vec![ContentBlock::Text { text: "ok".into() }],
                is_error: false,
                timestamp: 3,
            },
        ],
        tools: Vec::new(),
    };

    let body_max = openai_chat::build_request_body(
        &ds,
        &ctx,
        &StreamOptions {
            thinking_level: ThinkingLevel::Max,
            ..StreamOptions::default()
        },
    );
    assert_eq!(body_max["reasoning_effort"], "max");
    // 多轮工具调用中的 assistant 消息应保留同源 reasoning_content
    assert_eq!(body_max["messages"][2]["reasoning_content"], "先检查文件");

    let body_off = openai_chat::build_request_body(
        &ds,
        &ctx,
        &StreamOptions {
            thinking_level: ThinkingLevel::Off,
            ..StreamOptions::default()
        },
    );
    assert_eq!(body_off["reasoning_effort"], "none");

    // 2. 仅支持 high 的固定思考模型（如 workbuddy/hy4flash-free）即使传入 Off 也应收敛并带 high
    let mut hy4 = sample_model(
        "local",
        "workbuddy/hy4flash-free",
        WireApi::OpenAiCompletions,
    );
    hy4.base_url = "http://127.0.0.1:3425".into();
    hy4.thinking_levels = vec![ThinkingLevel::High];
    let body_hy4 = openai_chat::build_request_body(
        &hy4,
        &ctx,
        &StreamOptions {
            thinking_level: ThinkingLevel::Off,
            ..StreamOptions::default()
        },
    );
    assert_eq!(body_hy4["reasoning_effort"], "high");

    // 3. 官方 OpenAI Responses：Max 收敛为 xhigh，Off 显式发 none 且不带 summary；旧版 o3 降级为 high 且 Off 不发
    let mut gpt5 = sample_model("openai", "gpt-5", WireApi::OpenAiResponses);
    gpt5.base_url = "https://api.openai.com/v1".into();
    gpt5.thinking_levels = vec![
        ThinkingLevel::Off,
        ThinkingLevel::Minimal,
        ThinkingLevel::Low,
        ThinkingLevel::Medium,
        ThinkingLevel::High,
        ThinkingLevel::Max,
    ];
    let resp_max = openai_resp::build_request_body(
        &gpt5,
        &ctx,
        &StreamOptions {
            thinking_level: ThinkingLevel::Max,
            ..StreamOptions::default()
        },
    );
    assert_eq!(resp_max["reasoning"]["effort"], "xhigh");
    assert_eq!(resp_max["reasoning"]["summary"], "auto");

    let resp_off = openai_resp::build_request_body(
        &gpt5,
        &ctx,
        &StreamOptions {
            thinking_level: ThinkingLevel::Off,
            ..StreamOptions::default()
        },
    );
    assert_eq!(resp_off["reasoning"]["effort"], "none");
    assert!(resp_off["reasoning"].get("summary").is_none());

    let mut o3 = sample_model("openai", "o3-mini", WireApi::OpenAiCompletions);
    o3.base_url = "https://api.openai.com/v1".into();
    o3.thinking_levels = vec![ThinkingLevel::Off, ThinkingLevel::Low, ThinkingLevel::High];
    assert_eq!(o3.resolve_openai_effort(ThinkingLevel::Off), None);
    assert_eq!(o3.resolve_openai_effort(ThinkingLevel::Max), Some("high"));
}

#[test]
fn opencode_endpoint_detection_and_protocol_url_dedup() {
    use crate::kernel::ai::is_opencode_endpoint;

    assert!(is_opencode_endpoint("https://opencode.ai/zen/go/v1"));
    assert!(is_opencode_endpoint("https://opencode.ai/inference/go/anthropic/v1"));
    assert!(is_opencode_endpoint("https://api.opencode.ai/v1"));
    assert!(!is_opencode_endpoint("https://api.openai.com/v1"));
    assert!(!is_opencode_endpoint("http://127.0.0.1:3425"));

    assert_eq!(
        anthropic::resolve_messages_url("https://api.anthropic.com"),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        anthropic::resolve_messages_url("https://opencode.ai/inference/go/anthropic/v1"),
        "https://opencode.ai/inference/go/anthropic/v1/messages"
    );
    assert_eq!(
        gemini::resolve_stream_url("https://generativelanguage.googleapis.com", "gemini-2.5-pro"),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
    );
    assert_eq!(
        gemini::resolve_stream_url("https://opencode.ai/inference/go/google/v1beta", "gemini-4-argon"),
        "https://opencode.ai/inference/go/google/v1beta/models/gemini-4-argon:streamGenerateContent?alt=sse"
    );
}

#[test]
fn rolling_output_capture_preserves_true_tail_and_streams_full_log_to_disk() {
    use crate::kernel::tools::shell::decode_shell_output;
    use crate::kernel::tools::truncate::RollingOutputCapture;

    let mut cap = RollingOutputCapture::with_tail_limit("unit-roll", 512, false);
    for i in 1..=2500 {
        let line = format!("日志行-{i:04}-payload-abcdefghijklmnopqrstuvwxyz\n");
        cap.push_bytes(line.as_bytes());
    }
    let rendered = cap.render_tail_output(decode_shell_output, 20, 4096);
    assert!(
        rendered.contains("日志行-2500-"),
        "尾部滚动缓冲必须保留真正末尾行，实际输出:\n{rendered}"
    );
    assert!(
        rendered.contains("Full output:"),
        "超限截断后应附带完整落盘日志路径:\n{rendered}"
    );

    let log_path = cap.log_path().expect("超限后应已创建磁盘日志文件").to_path_buf();
    let full = std::fs::read_to_string(&log_path).expect("应能读取完整落盘日志");
    assert!(full.contains("日志行-0001-"), "完整磁盘日志必须保留首行");
    assert!(full.contains("日志行-2500-"), "完整磁盘日志必须保留末行");
    let _ = std::fs::remove_file(log_path);
}

#[tokio::test]
async fn bash_background_and_manage_task_lifecycle_on_native_shell() {
    use crate::acp::AcpEvent;
    use crate::kernel::tools::background::{BackgroundTaskManager, ManageTaskTool};

    let dir = temp_test_dir("bg-bash");
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<AcpEvent>();
    let (done_tx, mut done_rx) = mpsc::unbounded_channel();
    let mgr = BackgroundTaskManager::new(ev_tx, done_tx);

    let mut ctx = make_tool_ctx(dir.clone());
    ctx.background_tasks = Some(mgr.clone());

    // 1. 显式后台运行原生 Shell 命令（Windows 走 PowerShell，Unix 走 POSIX）
    let bg_cmd = if cfg!(windows) {
        "Write-Output 'BOOT_OK'; Start-Sleep -Milliseconds 600; Write-Output 'BG_DONE_MARKER'"
    } else {
        "echo BOOT_OK; sleep 0.6; echo BG_DONE_MARKER"
    };
    let out = BashTool
        .execute(
            "call_bg_1",
            json!({
                "command": bg_cmd,
                "background": true,
                "wait_seconds": 0.1
            }),
            ctx.clone(),
        )
        .await;
    assert!(!out.is_error, "后台启动不应报错: {}", out.display_output);
    assert!(out.keep_open, "转入后台的任务应标记 keep_open=true");
    assert!(out.display_output.contains("bg-1"));
    assert!(out.display_output.contains("log_path:"));

    // 2. manage_task(list) 应列出运行中的 bg-1
    let listed = ManageTaskTool
        .execute("call_list", json!({ "action": "list" }), ctx.clone())
        .await;
    assert!(!listed.is_error);
    assert!(listed.display_output.contains("bg-1"));

    // 3. manage_task(wait) 等待完成后应包含最终输出并触发完成通知与前端终态更新
    let waited = ManageTaskTool
        .execute(
            "call_wait",
            json!({ "action": "wait", "task_id": "bg-1", "wait_seconds": 10 }),
            ctx.clone(),
        )
        .await;
    assert!(!waited.is_error);
    assert!(
        waited.display_output.contains("BG_DONE_MARKER"),
        "等待结果应包含最终输出:\n{}",
        waited.display_output
    );
    assert!(waited.display_output.contains("completed (exit 0)"));

    let done_ev = tokio::time::timeout(std::time::Duration::from_secs(2), done_rx.recv())
        .await
        .expect("应及时收到后台任务完成通知")
        .expect("完成通道不应关闭");
    assert_eq!(done_ev.task_id, "bg-1");
    assert!(done_ev.tail_output.contains("BG_DONE_MARKER"));

    let mut saw_terminal_ui = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let AcpEvent::Update {
            update:
                crate::acp::SessionUpdate::ToolCallUpdate {
                    call_id,
                    status: Some(st),
                    ..
                },
            ..
        } = ev
            && call_id == "call_bg_1"
            && st == "completed"
        {
            saw_terminal_ui = true;
        }
    }
    assert!(saw_terminal_ui, "后台任务结束后应向前端推送终态 ToolCallUpdate");

    // 4. 启动 is_daemon 长任务并通过 manage_task(stop) 强杀整棵进程树（不触发唤醒通知）
    let daemon_cmd = if cfg!(windows) {
        "Write-Output 'DAEMON_UP'; Start-Sleep -Seconds 30"
    } else {
        "echo DAEMON_UP; sleep 30"
    };
    let d_out = BashTool
        .execute(
            "call_bg_2",
            json!({
                "command": daemon_cmd,
                "is_daemon": true,
                "wait_seconds": 0.1
            }),
            ctx.clone(),
        )
        .await;
    assert!(d_out.keep_open);
    assert!(d_out.display_output.contains("bg-2"));

    let stopped = ManageTaskTool
        .execute(
            "call_stop",
            json!({ "action": "stop", "task_id": "bg-2" }),
            ctx.clone(),
        )
        .await;
    assert!(!stopped.is_error);
    assert!(
        stopped.display_output.contains("stopped"),
        "停止后状态应为 stopped:\n{}",
        stopped.display_output
    );
    assert!(
        done_rx.try_recv().is_err(),
        "显式 stop 终止的守护任务不应触发多余唤醒通知"
    );

    mgr.stop_all().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tool_result_images_forwarded_across_all_protocols_and_gated_by_capability() {
    let build_ctx = |api: WireApi, provider: &str, model_id: &str| LlmContext {
        system_prompt: "sys".into(),
        messages: vec![
            LlmMessage::User {
                content: vec![ContentBlock::Text {
                    text: "请查看这两份文件".into(),
                }],
                timestamp: 1,
            },
            LlmMessage::Assistant(AssistantMessage {
                content: vec![
                    ContentBlock::ToolCall {
                        id: "call_img".into(),
                        name: "read".into(),
                        arguments: json!({ "path": "a.png" }),
                    },
                    ContentBlock::ToolCall {
                        id: "call_txt".into(),
                        name: "read".into(),
                        arguments: json!({ "path": "notes.txt" }),
                    },
                ],
                api,
                provider: provider.into(),
                model: model_id.into(),
                usage: LlmUsage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: 2,
            }),
            LlmMessage::ToolResult {
                tool_call_id: "call_img".into(),
                tool_name: "read".into(),
                content: vec![
                    ContentBlock::Text {
                        text: "Read image file a.png [image/png, 4 bytes]".into(),
                    },
                    ContentBlock::Image {
                        mime_type: "image/png".into(),
                        data: "QUJD".into(),
                    },
                ],
                is_error: false,
                timestamp: 3,
            },
            LlmMessage::ToolResult {
                tool_call_id: "call_txt".into(),
                tool_name: "read".into(),
                content: vec![ContentBlock::Text {
                    text: "plain text content".into(),
                }],
                is_error: false,
                timestamp: 4,
            },
        ],
        tools: Vec::new(),
    };

    // 1. OpenAI Chat Completions: supports_images = true
    let mut chat_model = sample_model("openai", "gpt-4.1", WireApi::OpenAiCompletions);
    let chat_ctx = build_ctx(WireApi::OpenAiCompletions, "openai", "gpt-4.1");
    let chat_body = openai_chat::build_request_body(&chat_model, &chat_ctx, &StreamOptions::default());
    let chat_msgs = chat_body["messages"].as_array().unwrap();
    assert_eq!(chat_msgs.len(), 6, "应为 system + user + assistant + 2*tool + 1*user(image)");
    assert_eq!(chat_msgs[3]["role"], "tool");
    assert_eq!(chat_msgs[3]["tool_call_id"], "call_img");
    assert_eq!(chat_msgs[4]["role"], "tool");
    assert_eq!(chat_msgs[4]["tool_call_id"], "call_txt");
    assert_eq!(chat_msgs[5]["role"], "user");
    let chat_img_parts = chat_msgs[5]["content"].as_array().unwrap();
    assert_eq!(chat_img_parts.len(), 2);
    assert_eq!(chat_img_parts[1]["type"], "image_url");
    assert_eq!(
        chat_img_parts[1]["image_url"]["url"],
        "data:image/png;base64,QUJD"
    );

    // OpenAI Chat Completions: supports_images = false
    chat_model.supports_images = false;
    let chat_no_img = openai_chat::build_request_body(&chat_model, &chat_ctx, &StreamOptions::default());
    let chat_no_img_msgs = chat_no_img["messages"].as_array().unwrap();
    assert_eq!(chat_no_img_msgs.len(), 5, "纯文本模型不应追加图片 user 消息");
    assert!(
        chat_no_img_msgs[3]["content"]
            .as_str()
            .unwrap()
            .contains("[image: image/png]")
    );

    // 2. OpenAI Responses: supports_images = true
    let mut resp_model = sample_model("openai", "gpt-5", WireApi::OpenAiResponses);
    let resp_ctx = build_ctx(WireApi::OpenAiResponses, "openai", "gpt-5");
    let resp_body = openai_resp::build_request_body(&resp_model, &resp_ctx, &StreamOptions::default());
    let resp_items = resp_body["input"].as_array().unwrap();
    assert_eq!(resp_items.len(), 6, "应为 user + 2*function_call + 2*function_call_output + 1*user(image)");
    assert_eq!(resp_items[3]["type"], "function_call_output");
    assert_eq!(resp_items[3]["call_id"], "call_img");
    assert_eq!(resp_items[4]["type"], "function_call_output");
    assert_eq!(resp_items[4]["call_id"], "call_txt");
    assert_eq!(resp_items[5]["role"], "user");
    let resp_img_parts = resp_items[5]["content"].as_array().unwrap();
    assert_eq!(resp_img_parts.len(), 2);
    assert_eq!(resp_img_parts[1]["type"], "input_image");
    assert_eq!(resp_img_parts[1]["image_url"], "data:image/png;base64,QUJD");

    // OpenAI Responses: supports_images = false
    resp_model.supports_images = false;
    let resp_no_img = openai_resp::build_request_body(&resp_model, &resp_ctx, &StreamOptions::default());
    let resp_no_img_items = resp_no_img["input"].as_array().unwrap();
    assert_eq!(resp_no_img_items.len(), 5, "纯文本模型不应追加 input_image 消息");
    assert!(
        resp_no_img_items[3]["output"]
            .as_str()
            .unwrap()
            .contains("[image: image/png]")
    );

    // 3. Google Gemini: supports_images = true
    let mut gem_model = sample_model("google", "gemini-2.5-pro", WireApi::GoogleGenerativeAi);
    let gem_ctx = build_ctx(WireApi::GoogleGenerativeAi, "google", "gemini-2.5-pro");
    let gem_body = gemini::build_request_body(&gem_model, &gem_ctx, &StreamOptions::default());
    let gem_contents = gem_body["contents"].as_array().unwrap();
    assert_eq!(gem_contents.len(), 3, "Gemini 应将所有 functionResponse 与 inlineData 归入同一条 user 消息");
    assert_eq!(gem_contents[2]["role"], "user");
    let gem_parts = gem_contents[2]["parts"].as_array().unwrap();
    assert_eq!(gem_parts.len(), 3);
    assert_eq!(gem_parts[0]["functionResponse"]["id"], "call_img");
    assert_eq!(gem_parts[1]["functionResponse"]["id"], "call_txt");
    assert_eq!(gem_parts[2]["inlineData"]["mimeType"], "image/png");
    assert_eq!(gem_parts[2]["inlineData"]["data"], "QUJD");

    // Google Gemini: supports_images = false
    gem_model.supports_images = false;
    let gem_no_img = gemini::build_request_body(&gem_model, &gem_ctx, &StreamOptions::default());
    let gem_no_img_parts = gem_no_img["contents"][2]["parts"].as_array().unwrap();
    assert_eq!(gem_no_img_parts.len(), 2, "纯文本模型不应附带 inlineData");
    assert!(
        gem_no_img_parts[0]["functionResponse"]["response"]["output"]
            .as_str()
            .unwrap()
            .contains("[image: image/png]")
    );

    // 4. Anthropic Messages 回归校验: supports_images = true / false
    let mut ant_model = sample_model("anthropic", "claude-sonnet-4-6", WireApi::AnthropicMessages);
    let ant_ctx = build_ctx(WireApi::AnthropicMessages, "anthropic", "claude-sonnet-4-6");
    let ant_body = anthropic::build_request_body(&ant_model, &ant_ctx, &StreamOptions::default());
    let ant_tool_blocks = ant_body["messages"][2]["content"][0]["content"]
        .as_array()
        .unwrap();
    assert!(ant_tool_blocks.iter().any(|b| b["type"] == "image" && b["source"]["data"] == "QUJD"));
    ant_model.supports_images = false;
    let ant_no_img = anthropic::build_request_body(&ant_model, &ant_ctx, &StreamOptions::default());
    let ant_no_img_blocks = ant_no_img["messages"][2]["content"][0]["content"]
        .as_array()
        .unwrap();
    assert!(!ant_no_img_blocks.iter().any(|b| b["type"] == "image"));

    // 5. 纯图片块（无文本）兜底校验：不产生空 output，且不污染后续空文本工具结果
    let img_only_ctx = LlmContext {
        system_prompt: String::new(),
        messages: vec![
            LlmMessage::ToolResult {
                tool_call_id: "c1".into(),
                tool_name: "read".into(),
                content: vec![ContentBlock::Image {
                    mime_type: "image/jpeg".into(),
                    data: "WVlZ".into(),
                }],
                is_error: false,
                timestamp: 1,
            },
            LlmMessage::ToolResult {
                tool_call_id: "c2".into(),
                tool_name: "read".into(),
                content: Vec::new(),
                is_error: false,
                timestamp: 2,
            },
        ],
        tools: Vec::new(),
    };
    resp_model.supports_images = true;
    let resp_only = openai_resp::build_request_body(&resp_model, &img_only_ctx, &StreamOptions::default());
    assert_eq!(resp_only["input"][0]["output"], "[image attached below]");
    assert_eq!(resp_only["input"][1]["output"], "");
    assert_eq!(resp_only["input"][2]["content"][1]["image_url"], "data:image/jpeg;base64,WVlZ");

    gem_model.supports_images = true;
    let gem_only = gemini::build_request_body(&gem_model, &img_only_ctx, &StreamOptions::default());
    assert_eq!(
        gem_only["contents"][0]["parts"][0]["functionResponse"]["response"]["output"],
        "[image attached in parts]"
    );
    assert_eq!(
        gem_only["contents"][0]["parts"][1]["functionResponse"]["response"]["output"],
        ""
    );
    assert_eq!(gem_only["contents"][0]["parts"][2]["inlineData"]["data"], "WVlZ");
}

#[test]
fn context_budget_parsing_clamping_persistence_and_compaction_threshold() {
    use crate::kernel::config_store::{
        read_models_file, save_model_context_limit, upsert_provider_models,
    };
    use crate::kernel::context_budget::{
        effective_context_tokens, format_context_tokens, parse_capacity_from_max_label,
        parse_context_tokens,
    };
    use crate::kernel::discovery::DiscoveredModel;

    // 1. 单位解析、无损格式化与容量提取
    assert_eq!(parse_context_tokens("300k").unwrap(), Some(300_000));
    assert_eq!(parse_context_tokens("400K").unwrap(), Some(400_000));
    assert_eq!(parse_context_tokens("1.5m").unwrap(), Some(1_500_000));
    assert_eq!(parse_context_tokens("350_000").unwrap(), Some(350_000));
    assert_eq!(parse_context_tokens("max").unwrap(), None);
    assert_eq!(parse_context_tokens("最大").unwrap(), None);
    assert_eq!(parse_context_tokens("0").unwrap(), None);
    assert!(parse_context_tokens("abc").is_err());
    assert!(parse_context_tokens("1g").is_err());

    for cap in [128_000u64, 131_072, 200_000, 300_000, 1_000_000, 1_048_576] {
        let label = format!("最大 ({})", format_context_tokens(cap));
        assert_eq!(parse_capacity_from_max_label(&label), Some(cap));
    }

    assert_eq!(effective_context_tokens(Some(300_000), 1_000_000), 300_000);
    assert_eq!(effective_context_tokens(Some(500_000), 200_000), 200_000);
    assert_eq!(effective_context_tokens(None, 1_000_000), 1_000_000);

    // 2. models.json 持久化（自定义模型与内置目录模型）且 /connect 重同步保留甜点上限
    let dir = temp_test_dir("context-limit");
    let models_path = dir.join("models.json");
    let discovered = vec![DiscoveredModel {
        id: "gemini-3-pro".into(),
        name: "Gemini 3 Pro".into(),
        api: Some(WireApi::OpenAiCompletions),
        base_url: None,
        reasoning: true,
        thinking_levels: vec![ThinkingLevel::Off, ThinkingLevel::High],
        supports_images: true,
        context_window: 1_000_000,
        max_tokens: 16_384,
        cost: ModelCost::default(),
        selected: true,
        is_non_chat: false,
    }];
    upsert_provider_models(
        &models_path,
        "relay",
        "https://relay.example.com/v1",
        WireApi::OpenAiCompletions,
        Some("test-key".into()),
        &discovered,
        Some("gemini-3-pro"),
    )
    .unwrap();

    save_model_context_limit(&models_path, "relay", "gemini-3-pro", Some(300_000)).unwrap();
    save_model_context_limit(&models_path, "google", "gemini-2.5-pro", Some(400_000)).unwrap();

    // 重新执行 /connect 写入相同供应商时，不能冲掉用户为 gemini-3-pro 设置的 300k 上限
    upsert_provider_models(
        &models_path,
        "relay",
        "https://relay.example.com/v1",
        WireApi::OpenAiCompletions,
        Some("test-key".into()),
        &discovered,
        Some("gemini-3-pro"),
    )
    .unwrap();

    let reg = ModelRegistry::load(&BuiltinLaunchConfig {
        models_path: Some(models_path.clone()),
        ..BuiltinLaunchConfig::default()
    });
    let relay_model = reg.find("relay/gemini-3-pro").unwrap();
    assert_eq!(relay_model.context_window, 1_000_000);
    assert_eq!(relay_model.context_limit, Some(300_000));
    assert_eq!(relay_model.effective_context_window(), 300_000);

    let builtin_gem = reg.find("google/gemini-2.5-pro").unwrap();
    assert_eq!(builtin_gem.context_window, 1_000_000);
    assert_eq!(builtin_gem.context_limit, Some(400_000));
    assert_eq!(builtin_gem.effective_context_window(), 400_000);

    // 3. 自动压缩阈值应按生效甜点窗口（300k）而非原始容量（1m）触发
    assert!(should_auto_compact(
        250_000,
        relay_model.effective_context_window(),
        CompactionSettings::default()
    ));
    assert!(!should_auto_compact(
        250_000,
        relay_model.context_window,
        CompactionSettings::default()
    ));

    // 4. build_config_options 输出 context_limit 选项及最大容量标签，清除后恢复 max
    let opts = reg.build_config_options(relay_model, ThinkingLevel::High, "default");
    let ctx_opt = opts.iter().find(|c| c.id == "context_limit").unwrap();
    assert_eq!(ctx_opt.current_value, "300000");
    assert!(ctx_opt.options.iter().any(|o| o.value == "max" && o.name == "最大 (1m)"));
    let model_opt = opts.iter().find(|c| c.id == "model").unwrap();
    let relay_choice = model_opt
        .options
        .iter()
        .find(|o| o.value == "relay/gemini-3-pro")
        .unwrap();
    assert!(relay_choice.description.contains("300k/1m ctx"));

    save_model_context_limit(&models_path, "relay", "gemini-3-pro", None).unwrap();
    let doc = read_models_file(&models_path).unwrap();
    assert_eq!(doc.providers["relay"].models[0].context_limit, None);

    let _ = std::fs::remove_dir_all(&dir);
}
