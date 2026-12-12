#![allow(unused_imports)]
use super::tests_prefix_cache_helpers::*;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, GoalCommandOp, SessionUpdate};
use crate::kernel::adapter::AdapterHost;
use crate::kernel::agent::compaction_driver::{idle_microcompact_threshold, maybe_auto_compact};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::loop_runner::LoopRuntime;
use crate::kernel::agent::{ActiveTurnHandle, BuiltinSession, TurnQueues};
use crate::kernel::ai::{
    AssistantMessage, CacheRetention, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage,
    ModelCost, ModelSpec, StopReason, StreamDelta, StreamOptions, ThinkingLevel, ToolSchema,
    WireApi,
};
use crate::kernel::config::ModelRegistry;
use crate::kernel::goal::runtime::GoalRuntimeHandle;
use crate::kernel::session::compaction::{
    CompactionRunContext, CompactionSettings, run_compaction_with_context,
};
use crate::kernel::session::microcompact::plan_image_only_offload;
use crate::kernel::session::{SessionEntryKind, SessionTree, estimate_fixed_prefix_tokens};
use crate::kernel::tools::ToolRegistry;
use crate::kernel::tools::background::BackgroundTaskManager;
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

#[tokio::test]
async fn frozen_system_prompt_survives_mode_switches_and_disk_edits_via_tail_deltas() {
    let ws = temp_dir("frozen-sp");
    let sessions_dir = temp_dir("frozen-sp-sessions");
    let instr_path = ws.join("INSTRUCTIONS.md");
    std::fs::write(&instr_path, "RULE_VERSION_ONE").unwrap();

    let llm = Arc::new(RecordingMockLlm::new(vec![
        RecordingMockLlm::text_reply("turn 1 done"),
        RecordingMockLlm::text_reply("turn 2 done"),
        RecordingMockLlm::text_reply("turn 3 done"),
    ]));
    let launch = BuiltinLaunchConfig {
        ephemeral: false,
        sessions_dir: Some(sessions_dir.clone()),
        instruction_file: Some(instr_path.clone()),
        default_mode: Some(ExecutionMode::Default),
        ..BuiltinLaunchConfig::default()
    };

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<AcpEvent>();
    let backend = BuiltinBackend::spawn_with_client(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm.clone(),
        ev_tx,
    );
    let _ = recv_next(&mut ev_rx).await;
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_next(&mut ev_rx).await {
            break session_id;
        }
    };

    // 1. 首轮 Default 模式：冻结静态 system_prompt（含 RULE_VERSION_ONE，不含日期/模式）
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "第一轮任务".into(),
        images: Vec::new(),
    });
    wait_prompt_done(&mut ev_rx, 1).await;

    // 2. 切至 Plan 模式后发起第 2 轮
    backend.send(AcpCommand::SetMode {
        session_id: sid.clone(),
        mode_id: "plan".into(),
    });
    backend.send(AcpCommand::Prompt {
        prompt_id: 2,
        session_id: sid.clone(),
        text: "第二轮规划".into(),
        images: Vec::new(),
    });
    wait_prompt_done(&mut ev_rx, 2).await;

    // 3. 切至 Yolo 并原地修改磁盘指令文件为 v2 后发起第 3 轮
    std::fs::write(&instr_path, "RULE_VERSION_TWO_HOT_UPDATED").unwrap();
    backend.send(AcpCommand::SetMode {
        session_id: sid.clone(),
        mode_id: "yolo".into(),
    });
    backend.send(AcpCommand::Prompt {
        prompt_id: 3,
        session_id: sid.clone(),
        text: "第三轮执行".into(),
        images: Vec::new(),
    });
    wait_prompt_done(&mut ev_rx, 3).await;

    let calls = llm.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 3);
    let sp0 = &calls[0].0.system_prompt;
    let sp1 = &calls[1].0.system_prompt;
    let sp2 = &calls[2].0.system_prompt;

    assert_eq!(sp0, sp1, "切换 Plan 模式严禁改写 system_prompt");
    assert_eq!(sp0, sp2, "切换 Yolo 及磁盘指令变更严禁改写 system_prompt");
    assert!(sp0.contains("RULE_VERSION_ONE"));
    assert!(!sp0.contains("Current date:"));
    assert!(!sp0.contains("Execution Mode:"));
    assert!(!sp0.contains("RULE_VERSION_TWO_HOT_UPDATED"));

    let dump_user_texts = |ctx: &LlmContext| -> String {
        ctx.messages
            .iter()
            .filter_map(|m| match m {
                LlmMessage::User { content, .. } => Some(
                    content
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n---\n")
    };
    let u0 = dump_user_texts(&calls[0].0);
    let u1 = dump_user_texts(&calls[1].0);
    let u2 = dump_user_texts(&calls[2].0);
    assert!(u0.contains("<runtime-context kind=\"session_env\">") && u0.contains("Local date:"));
    assert!(u1.contains("<runtime-context kind=\"delta\">") && u1.contains("Execution Mode: PLAN"));
    assert!(
        u2.contains("Execution Mode: YOLO") && u2.contains("RULE_VERSION_TWO_HOT_UPDATED"),
        "第 3 轮尾部增量应包含 YOLO 模式与磁盘更新后的指令正文: {u2}"
    );
    drop(calls);

    let store = crate::kernel::session::jsonl_store::JsonlSessionStore::new(sessions_dir.clone());
    let (_, loaded) = store.load(&sid, None).unwrap();
    assert_eq!(loaded.derived_title(), "第一轮任务");
    let replayed = loaded.replay_updates();
    assert!(
        !replayed.iter().any(|u| match u {
            SessionUpdate::UserMessageChunk { text, .. } => text.contains("<runtime-context"),
            _ => false,
        }),
        "回放时间线不得把内部 <runtime-context> 暴露给用户界面"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}

#[tokio::test]
async fn hot_cache_skips_pressure_microcompact_and_mid_turn_goal_op_uses_steer_queue() {
    // 1. 构造 ~70% 上下文占用的热缓存会话，验证 maybe_auto_compact 严禁触发压力期微压缩破坏前缀
    let mut tree = SessionTree::new("/repo".into(), None);
    for i in 0..8 {
        tree.append(SessionEntryKind::Message {
            message: LlmMessage::Assistant(AssistantMessage {
                content: vec![ContentBlock::ToolCall {
                    id: format!("call_big_{i}"),
                    name: "read".into(),
                    arguments: json!({ "path": format!("src/f{i}.rs") }),
                    raw_arguments: None,
                }],
                api: WireApi::AnthropicMessages,
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                usage: LlmUsage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: (i * 2) as i64,
            }),
        });
        tree.append(SessionEntryKind::Message {
            message: LlmMessage::ToolResult {
                tool_call_id: format!("call_big_{i}"),
                tool_name: "read".into(),
                content: vec![ContentBlock::Text {
                    text: "pub fn line() {}\n".repeat(2_000),
                }],
                is_error: false,
                timestamp: (i * 2 + 1) as i64,
            },
        });
    }
    let mut model = make_model(
        "anthropic",
        "claude-sonnet-4-6",
        WireApi::AnthropicMessages,
        "https://api.anthropic.com",
    );
    model.context_window = 100_000;

    let session = Arc::new(AsyncMutex::new(BuiltinSession::with_mode(
        tree,
        None,
        "/repo".into(),
        model,
        ThinkingLevel::Medium,
        ExecutionMode::Default,
    )));
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let (bg_tx, _bg_rx) = mpsc::unbounded_channel();
    let runtime = LoopRuntime {
        llm: Arc::new(RecordingMockLlm::new(Vec::new())),
        tools: Arc::new(ToolRegistry::default_coding_tools()),
        host: Arc::new(AdapterHost::new(ev_tx.clone())),
        file_locks: Arc::new(FileLockTable::default()),
        background_tasks: BackgroundTaskManager::new(ev_tx.clone(), bg_tx),
        store: None,
        event_tx: ev_tx.clone(),
        extra_env: Vec::new(),
        compaction: CompactionSettings::default(),
        config: crate::kernel::agent::runtime_config::SharedRuntimeConfig::new(
            BuiltinLaunchConfig {
                ephemeral: true,
                ..BuiltinLaunchConfig::default()
            },
        ),
        jev_evaluator: None,
        memories_dir: std::env::temp_dir().join("sai-prefix-cache-test-memories"),
        worker_bridge: None,
        web_runtime: Arc::new(crate::kernel::tools::web::WebRuntime::from_registry(
            crate::kernel::tools::web::WebProviderRegistry::default(),
        )),
        im_runtime: None,
        worker_depth: 0,
    };
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    maybe_auto_compact(&runtime, &session, "sess-hot", cancel_rx).await;
    {
        let guard = session.lock().await;
        assert!(
            !guard
                .tree
                .entries
                .iter()
                .any(|e| matches!(e.kind, SessionEntryKind::MicroCompact { .. })),
            "热缓存 70% 水位严禁触发压力期 MicroCompact 改写历史前缀"
        );
    }

    // 2. 运行中回合（含未闭合 ToolCall）收到外部 `/goal clear` 时，事件必须入 steer 队列而非硬插树中
    let queues = Arc::new(TurnQueues::default());
    let (turn_cancel_tx, _turn_cancel_rx) = watch::channel(false);
    let before_entries = {
        let mut guard = session.lock().await;
        guard.active_turn = Some(ActiveTurnHandle {
            cancel_tx: turn_cancel_tx,
            queues: Arc::clone(&queues),
        });
        guard.tree.entries.len()
    };
    let (goal_idle_tx, _goal_idle_rx) = mpsc::unbounded_channel();
    let goal_rt = GoalRuntimeHandle::new(
        "sess-hot".into(),
        Arc::clone(&session),
        Arc::new(ToolRegistry::default_coding_tools()),
        None,
        ev_tx,
        goal_idle_tx,
    );
    goal_rt
        .apply_external_goal_op(GoalCommandOp::Clear)
        .await
        .unwrap();
    {
        let guard = session.lock().await;
        let appended = &guard.tree.entries[before_entries..];
        assert!(
            !appended
                .iter()
                .any(|e| matches!(e.kind, SessionEntryKind::Message { .. })),
            "回合运行中严禁把外部 /goal 事件消息直接追加进会话树拆散工具调用对"
        );
    }
    let steered = queues.drain_steering();
    assert_eq!(steered.len(), 1, "外部 /goal 事件应经由 steer 队列安全投递");
}

