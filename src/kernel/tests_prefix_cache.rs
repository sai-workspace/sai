//! 【内置内核】【会话与循环层前缀缓存回归测试】覆盖冻结静态系统提示词、尾部 `<runtime-context>` 差异、
//! 热缓存 70% 水位禁压力微压缩、运行中 `/goal` 插话不拆散工具对、闲置恢复、大图滞回低水位、
//! 屏障对齐防复活、共享前缀 L2 压缩回退与 `models.json` `cacheRetention` 继承。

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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-prefix-cache-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn make_model(provider: &str, id: &str, api: WireApi, base_url: &str) -> ModelSpec {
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

type CapturedCall = (LlmContext, StreamOptions);

struct RecordingMockLlm {
    replies: Mutex<VecDeque<AssistantMessage>>,
    calls: Mutex<Vec<CapturedCall>>,
}

impl RecordingMockLlm {
    fn new(replies: Vec<AssistantMessage>) -> Self {
        Self {
            replies: Mutex::new(VecDeque::from(replies)),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn text_reply(text: &str) -> AssistantMessage {
        AssistantMessage {
            content: vec![ContentBlock::Text { text: text.into() }],
            api: WireApi::AnthropicMessages,
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            usage: LlmUsage {
                input: 100,
                output: 20,
                total_tokens: 120,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        }
    }

    fn err_reply(msg: &str) -> AssistantMessage {
        AssistantMessage {
            content: Vec::new(),
            api: WireApi::AnthropicMessages,
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            usage: LlmUsage::default(),
            stop_reason: StopReason::Error,
            error_message: Some(msg.into()),
            timestamp: 1,
        }
    }
}

impl LlmClient for RecordingMockLlm {
    fn stream<'a>(
        &'a self,
        _model: &'a ModelSpec,
        context: &'a LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> crate::kernel::tools::BoxFuture<'a, AssistantMessage> {
        self.calls
            .lock()
            .unwrap()
            .push((context.clone(), options.clone()));
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Self::text_reply("ok"));
        Box::pin(async move {
            if let Some(tx) = delta_tx {
                let text = reply.joined_text();
                if !text.is_empty() {
                    let _ = tx.send(StreamDelta::Text(text));
                }
            }
            reply
        })
    }
}

async fn recv_next(rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> AcpEvent {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("等待内核事件超时")
        .expect("内核事件通道提前关闭")
}

async fn wait_prompt_done(rx: &mut mpsc::UnboundedReceiver<AcpEvent>, pid: u64) {
    loop {
        if let AcpEvent::PromptFinished { prompt_id, .. } = recv_next(rx).await
            && prompt_id == pid
        {
            return;
        }
    }
}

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

    let calls = llm.calls.lock().unwrap();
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

#[test]
fn idle_window_tracking_and_image_low_watermark_hysteresis() {
    assert_eq!(
        idle_microcompact_threshold(CacheRetention::Short),
        Duration::from_secs(30 * 60)
    );
    assert_eq!(
        idle_microcompact_threshold(CacheRetention::Long),
        Duration::from_secs(65 * 60)
    );

    let mut tree = SessionTree::new("/repo".into(), None);
    let _ = tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "old turn".into(),
            }],
            timestamp: 1,
        },
    });
    let forty_five_mins_ago = (chrono::Utc::now() - chrono::Duration::minutes(45)).to_rfc3339();
    tree.entries[0].timestamp = forty_five_mins_ago;

    let model = make_model(
        "anthropic",
        "claude-sonnet-4-6",
        WireApi::AnthropicMessages,
        "https://api.anthropic.com",
    );
    let mut sess = BuiltinSession::with_mode(
        tree,
        None,
        "/repo".into(),
        model,
        ThinkingLevel::Medium,
        ExecutionMode::Default,
    );
    assert!(sess.idle_elapsed() >= Duration::from_secs(44 * 60));
    sess.touch_activity();
    assert!(sess.idle_elapsed() < Duration::from_secs(5));

    // 大图 8 MiB 低水位滞回：6 张 3.2 MiB 大图一次卸回 2 张（<= 8 MiB），再加 1 张（~9.6 MiB）不触发抖动卸载
    let mut img_tree = SessionTree::new("/repo".into(), None);
    let big_b64 = "A".repeat(3_200_000);
    for i in 0..6 {
        img_tree.append(SessionEntryKind::Message {
            message: LlmMessage::User {
                content: vec![
                    ContentBlock::Text {
                        text: format!("screen {i}"),
                    },
                    ContentBlock::Image {
                        mime_type: "image/png".into(),
                        data: big_b64.clone(),
                    },
                ],
                timestamp: i as i64,
            },
        });
    }
    let first_plan = plan_image_only_offload(&img_tree).expect("19.2 MiB 应触发首次滞回批量卸载");
    assert_eq!(first_plan.offloaded_image_entries.len(), 4);
    img_tree.append(SessionEntryKind::MicroCompact {
        folded_tool_results: HashMap::new(),
        offloaded_image_entries: first_plan.offloaded_image_entries,
        tokens_saved: first_plan.estimated_tokens_saved,
        reason: "image_watermark".into(),
    });
    img_tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![
                ContentBlock::Text {
                    text: "screen 6".into(),
                },
                ContentBlock::Image {
                    mime_type: "image/png".into(),
                    data: big_b64,
                },
            ],
            timestamp: 6,
        },
    });
    assert!(plan_image_only_offload(&img_tree).is_none());
}

#[test]
fn build_context_compaction_microcompact_barrier_alignment_and_overhead_estimation() {
    let mut tree = SessionTree::new("/repo".into(), None);
    let _u1 = tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "turn 1".into(),
            }],
            timestamp: 1,
        },
    });
    let u2 = tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "turn 2 kept".into(),
            }],
            timestamp: 2,
        },
    });
    tree.append(SessionEntryKind::Message {
        message: LlmMessage::Assistant(AssistantMessage {
            content: vec![ContentBlock::ToolCall {
                id: "call_kept_folded".into(),
                name: "read".into(),
                arguments: json!({"path": "big.rs"}),
                raw_arguments: None,
            }],
            api: WireApi::AnthropicMessages,
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            usage: LlmUsage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 3,
        }),
    });
    tree.append(SessionEntryKind::Message {
        message: LlmMessage::ToolResult {
            tool_call_id: "call_kept_folded".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::Text {
                text: "RAW_HUGE_PAYLOAD_MUST_NOT_RESURRECT".repeat(400),
            }],
            is_error: false,
            timestamp: 4,
        },
    });
    let mut folded = HashMap::new();
    folded.insert("call_kept_folded".into(), "[file_card] big.rs".into());
    tree.append(SessionEntryKind::MicroCompact {
        folded_tool_results: folded,
        offloaded_image_entries: Vec::new(),
        tokens_saved: 3_000,
        reason: "idle".into(),
    });
    tree.append(SessionEntryKind::Compaction {
        summary: "summary of turn 1".into(),
        first_kept_entry_id: Some(u2.id.clone()),
        tokens_before: 50_000,
        read_files: Vec::new(),
        modified_files: Vec::new(),
        incremental: false,
        archived_from_id: None,
        archived_to_id: None,
        is_snip: false,
    });

    let built = tree.build_context();
    let tr_text = built
        .messages
        .iter()
        .find_map(|m| match m {
            LlmMessage::ToolResult {
                tool_call_id,
                content,
                ..
            } if tool_call_id == "call_kept_folded" => Some(match &content[0] {
                ContentBlock::Text { text } => text.clone(),
                _ => String::new(),
            }),
            _ => None,
        })
        .expect("保留段中的 ToolResult 应存在");
    assert_eq!(tr_text, "[file_card] big.rs");

    let msg_only = tree.estimate_context_tokens();
    let fixed_prefix = estimate_fixed_prefix_tokens(&"S".repeat(8_000), &sample_tools());
    assert!(fixed_prefix > 1_500);
    assert_eq!(
        tree.estimate_context_tokens_with_overhead(fixed_prefix),
        msg_only + fixed_prefix
    );
}

#[tokio::test]
async fn cache_sharing_compaction_reuses_prefix_and_overflow_falls_back_cleanly() {
    let mut tree = SessionTree::new("/repo".into(), None);
    for i in 0..4 {
        tree.append(SessionEntryKind::Message {
            message: LlmMessage::User {
                content: vec![ContentBlock::Text {
                    text: format!(
                        "用户任务第 {i} 轮：请保持 --strict-mode 参数。{}",
                        "内容 ".repeat(80)
                    ),
                }],
                timestamp: (i * 2) as i64,
            },
        });
        tree.append(SessionEntryKind::Message {
            message: LlmMessage::Assistant(RecordingMockLlm::text_reply(&format!(
                "完成第 {i} 步 {}",
                "细节 ".repeat(80)
            ))),
        });
    }

    let mut model = make_model(
        "anthropic",
        "claude-sonnet-4-6",
        WireApi::AnthropicMessages,
        "https://api.anthropic.com",
    );
    model.cache_retention = CacheRetention::Long;
    let tools = sample_tools();
    let frozen_sp = "FROZEN_SESSION_SYSTEM_PROMPT_EXACT";

    let llm = RecordingMockLlm::new(vec![
        RecordingMockLlm::err_reply("prompt is too long: 210000 tokens"),
        RecordingMockLlm::text_reply(
            "## 1. 活跃约束与参数\n- 保持 --strict-mode\n\n## 2. 已核实状态与产物\n- 完成前序步骤\n\n## 3. 关键决策与下一步\n- 继续收尾\n\n## 4. 近期关键原话锚点\n[由引擎填充]",
        ),
    ]);
    let (_tx, cancel) = watch::channel(false);
    let run_ctx = CompactionRunContext {
        active_goal: None,
        active_plan: &[],
        session_thinking: ThinkingLevel::Max,
        custom_instructions: None,
        force_full_merge: false,
        enforce_strict_shrink: false,
        session_id: Some("sess-42"),
        session_system_prompt: Some(frozen_sp),
        session_tools: &tools,
        session_cache_retention: CacheRetention::Long,
        allow_cache_sharing: true,
    };
    let settings = CompactionSettings {
        keep_recent_tokens: 50,
        ..CompactionSettings::default()
    };

    let out = run_compaction_with_context(&llm, &model, &tree, settings, &run_ctx, cancel)
        .await
        .expect("超限回退独立模式后应成功生成检查点");
    assert!(out.summary.contains("--strict-mode"));

    let calls = llm.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);

    let (ref share_ctx, ref share_opts) = calls[0];
    assert_eq!(share_ctx.system_prompt, frozen_sp);
    assert_eq!(share_ctx.tools, tools);
    assert_eq!(
        share_ctx.messages.len(),
        tree.build_context().messages.len() + 1
    );
    assert_eq!(share_opts.session_id.as_deref(), Some("sess-42"));
    assert_eq!(share_opts.cache_retention, CacheRetention::Long);
    assert_eq!(share_opts.thinking_level, ThinkingLevel::Max);

    let (ref fb_ctx, ref fb_opts) = calls[1];
    assert_ne!(fb_ctx.system_prompt, frozen_sp);
    assert!(fb_ctx.tools.is_empty());
    assert_eq!(fb_ctx.messages.len(), 1);
    assert_eq!(fb_opts.session_id.as_deref(), Some("sess-42-compact"));
    assert_eq!(fb_opts.cache_retention, CacheRetention::Short);
    assert_eq!(fb_opts.thinking_level, ThinkingLevel::Low);
}

#[test]
fn models_json_cache_retention_inheritance() {
    let dir = temp_dir("retention-cfg");
    let models_path = dir.join("models.json");
    std::fs::write(
        &models_path,
        json!({
            "defaultProvider": "p1",
            "defaultModel": "m_inherit_root",
            "cacheRetention": "long",
            "providers": {
                "p1": {
                    "baseUrl": "https://api.anthropic.com",
                    "api": "anthropic-messages",
                    "models": [
                        { "id": "m_inherit_root" },
                        { "id": "m_override_none", "cacheRetention": "none" }
                    ]
                },
                "p2": {
                    "baseUrl": "https://api.openai.com/v1",
                    "api": "openai-responses",
                    "cacheRetention": "short",
                    "models": [
                        { "id": "m_inherit_prov" }
                    ]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let reg = ModelRegistry::load(&BuiltinLaunchConfig {
        models_path: Some(models_path),
        ..BuiltinLaunchConfig::default()
    });
    assert_eq!(
        reg.find_or_derive("p1/m_inherit_root")
            .unwrap()
            .cache_retention,
        CacheRetention::Long
    );
    assert_eq!(
        reg.find_or_derive("p1/m_override_none")
            .unwrap()
            .cache_retention,
        CacheRetention::None
    );
    assert_eq!(
        reg.find_or_derive("p2/m_inherit_prov")
            .unwrap()
            .cache_retention,
        CacheRetention::Short
    );
    let _ = std::fs::remove_dir_all(&dir);
}
