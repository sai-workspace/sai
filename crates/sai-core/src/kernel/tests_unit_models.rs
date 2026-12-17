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
                        raw_arguments: None,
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
    assert!(is_opencode_endpoint(
        "https://opencode.ai/inference/go/anthropic/v1"
    ));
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
        gemini::resolve_stream_url(
            "https://generativelanguage.googleapis.com",
            "gemini-2.5-pro"
        ),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
    );
    assert_eq!(
        gemini::resolve_stream_url(
            "https://opencode.ai/inference/go/google/v1beta",
            "gemini-4-argon"
        ),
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

    let log_path = cap
        .log_path()
        .expect("超限后应已创建磁盘日志文件")
        .to_path_buf();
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
    assert!(
        saw_terminal_ui,
        "后台任务结束后应向前端推送终态 ToolCallUpdate"
    );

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
                        raw_arguments: None,
                    },
                    ContentBlock::ToolCall {
                        id: "call_txt".into(),
                        name: "read".into(),
                        arguments: json!({ "path": "notes.txt" }),
                        raw_arguments: None,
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
    let chat_body =
        openai_chat::build_request_body(&chat_model, &chat_ctx, &StreamOptions::default());
    let chat_msgs = chat_body["messages"].as_array().unwrap();
    assert_eq!(
        chat_msgs.len(),
        6,
        "应为 system + user + assistant + 2*tool + 1*user(image)"
    );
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
    let chat_no_img =
        openai_chat::build_request_body(&chat_model, &chat_ctx, &StreamOptions::default());
    let chat_no_img_msgs = chat_no_img["messages"].as_array().unwrap();
    assert_eq!(
        chat_no_img_msgs.len(),
        5,
        "纯文本模型不应追加图片 user 消息"
    );
    assert!(
        chat_no_img_msgs[3]["content"]
            .as_str()
            .unwrap()
            .contains("[image: image/png]")
    );

    // 2. OpenAI Responses: supports_images = true
    let mut resp_model = sample_model("openai", "gpt-5", WireApi::OpenAiResponses);
    let resp_ctx = build_ctx(WireApi::OpenAiResponses, "openai", "gpt-5");
    let resp_body =
        openai_resp::build_request_body(&resp_model, &resp_ctx, &StreamOptions::default());
    let resp_items = resp_body["input"].as_array().unwrap();
    assert_eq!(
        resp_items.len(),
        6,
        "应为 user + 2*function_call + 2*function_call_output + 1*user(image)"
    );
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
    let resp_no_img =
        openai_resp::build_request_body(&resp_model, &resp_ctx, &StreamOptions::default());
    let resp_no_img_items = resp_no_img["input"].as_array().unwrap();
    assert_eq!(
        resp_no_img_items.len(),
        5,
        "纯文本模型不应追加 input_image 消息"
    );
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
    assert_eq!(
        gem_contents.len(),
        3,
        "Gemini 应将所有 functionResponse 与 inlineData 归入同一条 user 消息"
    );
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
    assert!(
        ant_tool_blocks
            .iter()
            .any(|b| b["type"] == "image" && b["source"]["data"] == "QUJD")
    );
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
    let resp_only =
        openai_resp::build_request_body(&resp_model, &img_only_ctx, &StreamOptions::default());
    assert_eq!(resp_only["input"][0]["output"], "[image attached below]");
    assert_eq!(resp_only["input"][1]["output"], "");
    assert_eq!(
        resp_only["input"][2]["content"][1]["image_url"],
        "data:image/jpeg;base64,WVlZ"
    );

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
    assert_eq!(
        gem_only["contents"][0]["parts"][2]["inlineData"]["data"],
        "WVlZ"
    );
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
    assert!(
        ctx_opt
            .options
            .iter()
            .any(|o| o.value == "max" && o.name == "最大 (1m)")
    );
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

#[test]
fn build_config_options_excludes_unconfigured_models() {
    let dir =
        std::env::temp_dir().join(format!("sai-configured-models-only-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let models_path = dir.join("models.json");
    std::fs::write(
        &models_path,
        r#"{
  "defaultProvider": "magpie",
  "defaultModel": "deepseek-v4",
  "providers": {
    "magpie": {
      "api": "openai-completions",
      "baseUrl": "https://api.magpie.example/v1",
      "apiKey": "sk-configured-key",
      "models": [
        { "id": "deepseek-v4", "name": "DeepSeek-V4", "reasoning": true }
      ]
    },
    "unconfigured": {
      "api": "openai-completions",
      "baseUrl": "https://api.unconfigured.example/v1",
      "models": [
        { "id": "ghost-model", "name": "Ghost Model" }
      ]
    },
    "local": {
      "api": "openai-completions",
      "baseUrl": "http://127.0.0.1:11434/v1",
      "models": [
        { "id": "qwen-local", "name": "Qwen Local" }
      ]
    }
  }
}"#,
    )
    .unwrap();

    let launch = BuiltinLaunchConfig {
        models_path: Some(models_path),
        ..BuiltinLaunchConfig::default()
    };
    let reg = ModelRegistry::load(&launch);
    let active = reg.find("magpie/deepseek-v4").unwrap();
    let opts = reg.build_config_options(active, ThinkingLevel::Off, "default");
    let model_opt = opts.iter().find(|c| c.id == "model").unwrap();

    assert!(
        model_opt
            .options
            .iter()
            .any(|o| o.value == "magpie/deepseek-v4"),
        "已配置凭据的模型应保留在模型选择器中"
    );
    assert!(
        model_opt
            .options
            .iter()
            .any(|o| o.value == "local/qwen-local"),
        "本机回环地址模型应保留在模型选择器中"
    );
    assert!(
        !model_opt
            .options
            .iter()
            .any(|o| o.value == "unconfigured/ghost-model"),
        "未配置凭据的模型不应出现在模型选择器中"
    );
    assert!(
        model_opt
            .options
            .iter()
            .all(|o| !o.description.contains("未配置凭据")),
        "模型选择器中不应包含任何未配置凭据条目"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
