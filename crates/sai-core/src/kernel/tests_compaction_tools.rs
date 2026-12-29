//! 【内置内核】【上下文压缩回查工具动态注入回归测试】验证：
//! 1. `history_search` / `history_read` 始终位于延迟工具目录，不进入顶层 `tools`，全会话 Schema 稳定；
//! 2. 首轮 `/compact` 共享前缀压缩请求与压缩后请求复用完全相同的顶层工具定义，压缩后经 `<runtime-context>` 补充回查指引；
//! 3. `denyTools` / `forceDirect` / `forceDeferred` 策略覆盖保持最高优先级。

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, CompactionProgress, CompactionReport, SessionUpdate};
use crate::kernel::adapter_host::AdapterHost;
use crate::kernel::agent::BuiltinSession;
use crate::kernel::agent::compaction_driver::{
    commit_compaction_output, commit_microcompact, force_compact_now, maybe_auto_compact,
};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::loop_runner::LoopRuntime;
use crate::kernel::agent::runtime_config::SharedRuntimeConfig;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamOptions, ThinkingLevel,
};
use crate::kernel::session::compaction::{CompactionOutput, CompactionSettings};
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::session::microcompact::MicroCompactPlan;
use crate::kernel::session::{SessionEntryKind, SessionTree};
use crate::kernel::tools::background::BackgroundTaskManager;
use crate::kernel::tools::exposure::{ToolExposure, ToolMode, ToolPolicyConfig};
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::tools::router::ToolRouter;
use crate::kernel::tools::{BoxFuture, ToolRegistry};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-compact-tools-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

type StepFn = Box<dyn Fn(&ModelSpec, &LlmContext) -> AssistantMessage + Send + Sync>;

struct ScriptedLlm {
    steps: Mutex<VecDeque<StepFn>>,
    seen: Mutex<Vec<LlmContext>>,
}

impl ScriptedLlm {
    fn new(steps: Vec<StepFn>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn text(body: impl Into<String>) -> StepFn {
        let body = body.into();
        Box::new(move |spec, _| AssistantMessage {
            content: vec![ContentBlock::Text { text: body.clone() }],
            api: spec.api,
            provider: spec.provider.clone(),
            model: spec.id.clone(),
            usage: LlmUsage {
                input: 100,
                output: 20,
                total_tokens: 120,
                ..Default::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        })
    }

    fn tool_calls(calls: Vec<(&'static str, &'static str, Value)>) -> StepFn {
        Box::new(move |spec, _| AssistantMessage {
            content: calls
                .iter()
                .map(|(id, name, args)| ContentBlock::ToolCall {
                    id: (*id).to_string(),
                    name: (*name).to_string(),
                    arguments: args.clone(),
                    raw_arguments: None,
                })
                .collect(),
            api: spec.api,
            provider: spec.provider.clone(),
            model: spec.id.clone(),
            usage: LlmUsage {
                input: 120,
                output: 30,
                total_tokens: 150,
                ..Default::default()
            },
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 1,
        })
    }

    fn seen_contexts(&self) -> Vec<LlmContext> {
        self.seen.lock().unwrap().clone()
    }
}

impl LlmClient for ScriptedLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, AssistantMessage> {
        self.seen.lock().unwrap().push(context.clone());
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("ScriptedLlm ran out of steps");
        let msg = step(model, context);
        Box::pin(async move {
            if let Some(tx) = delta_tx {
                let text = msg.joined_text();
                if !text.is_empty() {
                    let _ = tx.send(StreamDelta::Text(text));
                }
            }
            msg
        })
    }
}

async fn wait_session_ready(ev_rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> String {
    while let Some(ev) = ev_rx.recv().await {
        if let AcpEvent::SessionReady { session_id, .. } = ev {
            return session_id;
        }
    }
    panic!("event channel closed before SessionReady");
}

/// 【上下文压缩】【收集事件】通过 backend 给 sid 发送编号 prompt_id 的 text，从 ev_rx 返回回复和分割线数量。
async fn run_prompt(
    backend: &BuiltinBackend,
    ev_rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
    sid: &str,
    prompt_id: u64,
    text: &str,
) -> (String, usize) {
    backend.send(AcpCommand::Prompt {
        prompt_id,
        session_id: sid.to_string(),
        text: text.to_string(),
        images: Vec::new(),
    });
    let mut out = String::new();
    let mut boundaries = 0;
    while let Some(ev) = ev_rx.recv().await {
        match ev {
            AcpEvent::Update {
                session_id,
                update: SessionUpdate::ContextCompacted,
            } => {
                assert_eq!(session_id, sid);
                assert!(out.is_empty());
                boundaries += 1;
            }
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            } => out.push_str(&chunk),
            AcpEvent::PromptFinished { prompt_id: pid, .. } if pid == prompt_id => break,
            _ => {}
        }
    }
    (out, boundaries)
}

#[test]
fn compaction_recall_tools_always_deferred_and_top_level_tools_stable() {
    let reg = ToolRegistry::default_coding_tools();
    let policy = ToolPolicyConfig {
        mode: ToolMode::CodeMode,
        ..Default::default()
    };

    // 1. 未压缩前：history_search / history_read 已存在于延迟目录与 Code Mode 目录，但不在顶层 tools
    let before = ToolRouter::build_with_compaction(&reg, &policy, false, false);
    for name in ["history_search", "history_read"] {
        assert_eq!(
            before.get(name).map(|e| e.exposure),
            Some(ToolExposure::Deferred),
            "未压缩前 `{name}` 应位于延迟工具目录"
        );
        assert!(!before.direct_names().contains(&name));
    }
    assert!(
        before
            .code_mode_catalog()
            .iter()
            .any(|e| e.tool_name == "history_search" || e.tool_name == "history_read")
    );

    // 2. 压缩后：仍保持 Deferred，顶层 tools 与 Code Mode 目录结构完全不变
    let after = ToolRouter::build_with_compaction(&reg, &policy, false, true);
    assert_eq!(
        before.direct_names(),
        after.direct_names(),
        "压缩前后顶层工具名列表必须保持一致"
    );
    assert_eq!(
        before.direct_schemas(),
        after.direct_schemas(),
        "压缩前后顶层工具 Schema 必须保持一致，避免击穿缓存"
    );
    for name in ["history_search", "history_read"] {
        assert_eq!(
            after.get(name).map(|e| e.exposure),
            Some(ToolExposure::Deferred)
        );
    }

    // 3. 策略覆写优先级：denyTools 始终拦截，forceDirect 可强制直连，forceDeferred 保持延迟
    let mut custom = ToolPolicyConfig::default();
    custom.deny_tools.push("history_read".into());
    custom.force_direct.push("history_search".into());
    assert_eq!(
        custom.resolve_exposure_with_compaction(
            "history_search",
            ToolExposure::Direct,
            false,
            false
        ),
        ToolExposure::Direct
    );
    assert_eq!(
        custom.resolve_exposure_with_compaction("history_read", ToolExposure::Direct, false, true),
        ToolExposure::Hidden
    );

    let mut deferred_policy = ToolPolicyConfig::default();
    deferred_policy.force_deferred.push("history_search".into());
    assert_eq!(
        deferred_policy.resolve_exposure_with_compaction(
            "history_search",
            ToolExposure::Direct,
            false,
            true
        ),
        ToolExposure::Deferred
    );
}

#[tokio::test]
async fn e2e_hides_history_tools_before_compact_and_auto_injects_after_first_compact() {
    let ws = temp_ws("e2e-compact-inject");
    let sessions_dir = temp_ws("e2e-compact-sessions");

    let summary_body = "\
## 1. 目标与核心约束\n保留关键标记 `ALPHA_ANCHOR_7788`。\n\
## 2. 已完成进展与关键决策\n首轮对话已记录关键锚点。\n\
## 3. 涉及文件与精确变更\n暂无文件改动。\n\
## 4. 近期关键原话锚点\n（由引擎确定性补全）";

    let llm = Arc::new(ScriptedLlm::new(vec![
        // Turn 1: 未压缩时检索 history 工具并回复
        ScriptedLlm::tool_calls(vec![(
            "s1",
            "tool_search",
            json!({ "query": "history_search history_read" }),
        )]),
        ScriptedLlm::text("turn 1 recorded ALPHA_ANCHOR_7788"),
        // Turn 2: 后续一轮以便 /compact 产生归档区间
        ScriptedLlm::text("turn 2 ok"),
        // /compact 摘要请求
        ScriptedLlm::text(summary_body),
        // Turn 3: 压缩后通过延迟目录检索并加载 history_search/history_read
        ScriptedLlm::tool_calls(vec![(
            "h0",
            "tool_search",
            json!({ "query": "history_search history_read" }),
        )]),
        ScriptedLlm::tool_calls(vec![(
            "h1",
            "history_search",
            json!({ "queries": ["ALPHA_ANCHOR_7788"] }),
        )]),
        ScriptedLlm::text("recalled ALPHA_ANCHOR_7788 after compaction"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: false,
            sessions_dir: Some(sessions_dir.clone()),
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
    let sid = wait_session_ready(&mut ev_rx).await;

    // 1. 历史为空时不生成分割线，压缩前两轮对话正常显示
    let (_, skipped) = run_prompt(&backend, &mut ev_rx, &sid, 100, "/compact").await;
    assert_eq!(skipped, 0);
    let _ = run_prompt(&backend, &mut ev_rx, &sid, 1, "请记住 ALPHA_ANCHOR_7788").await;
    let _ = run_prompt(&backend, &mut ev_rx, &sid, 2, "继续第二轮").await;

    // 2. 执行首轮 /compact
    let (compact_out, boundaries) = run_prompt(&backend, &mut ev_rx, &sid, 3, "/compact").await;
    assert_eq!(boundaries, 1);
    assert!(
        compact_out.contains("上下文压缩完成"),
        "首轮 /compact 应成功: {compact_out}"
    );

    // 3. 压缩后 Turn 3 通过延迟目录加载后调用 history_search
    let (recall_reply, _) =
        run_prompt(&backend, &mut ev_rx, &sid, 4, "回查 ALPHA_ANCHOR_7788").await;
    assert!(recall_reply.contains("recalled ALPHA_ANCHOR_7788"));

    let seen = llm.seen_contexts();
    // seen[0]: Turn 1 tool_search；seen[1]: Turn 1 答复；seen[2]: Turn 2；seen[3]: /compact；
    // seen[4]: Turn 3 tool_search；seen[5]: Turn 3 history_search
    assert!(!seen[0].tools.iter().any(|t| t.name == "history_search"));
    assert!(!seen[0].tools.iter().any(|t| t.name == "history_read"));
    assert!(
        !seen[0].system_prompt.contains("Lossless history recall"),
        "未压缩前静态系统提示词不应暴露历史回查工具说明"
    );

    // 未压缩前 tool_search 已可发现延迟目录中的 history_search / history_read
    let search_out = seen[1]
        .messages
        .iter()
        .find_map(|m| match m {
            LlmMessage::ToolResult {
                tool_name, content, ..
            } if tool_name == "tool_search" => content.iter().find_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            }),
            _ => None,
        })
        .expect("should have tool_search result");
    let search_json: Value = serde_json::from_str(search_out).unwrap();
    let searched_tools = search_json["tools"].as_array().unwrap();
    assert!(
        searched_tools
            .iter()
            .any(|t| t["name"] == "history_search" || t["name"] == "history_read"),
        "延迟目录中的 history_search / history_read 应可被 tool_search 检索"
    );

    // 压缩前后顶层工具定义必须完全一致，保证命中前缀缓存
    assert_eq!(seen[3].tools, seen[2].tools);
    assert_eq!(seen[4].tools, seen[2].tools);
    assert_eq!(seen[5].tools, seen[2].tools);
    assert!(!seen[5].tools.iter().any(|t| t.name == "history_search"));
    assert!(!seen[5].tools.iter().any(|t| t.name == "history_read"));

    // 首轮压缩后 Turn 3 通过 <runtime-context> 补充回查指引
    let announced_recall = seen[4].messages.iter().any(|m| match m {
        LlmMessage::User { content, .. } => content.iter().any(|b| match b {
            ContentBlock::Text { text } => {
                text.contains("<runtime-context") && text.contains("Lossless history recall")
            }
            _ => false,
        }),
        _ => false,
    });
    assert!(
        announced_recall,
        "首轮压缩后应通过 <runtime-context> 补充无损历史回查指引"
    );

    backend.shutdown().await;
    // 4. 【上下文压缩】【历史回放】同一检查点只出现一次，并保留两侧的原始消息
    let (_, tree) = JsonlSessionStore::new(sessions_dir.clone())
        .load(&sid, None)
        .unwrap();
    let replay = tree.replay_updates();
    let mut boundaries = replay.iter().enumerate().filter_map(|(index, update)| {
        matches!(update, SessionUpdate::ContextCompacted).then_some(index)
    });
    let at = boundaries.next().expect("压缩后重载应恢复分割线");
    assert!(boundaries.next().is_none());
    let detailed = tree.replay_updates_with_compaction(true);
    assert_eq!(replay.len(), detailed.len());
    assert!(matches!(
        &detailed[at], SessionUpdate::CompactionReport(CompactionReport::Summary(text))
        if text == summary_body.split("\n## 4.").next().unwrap()
    ));
    assert!(
        replay[..at].iter().any(
            |item| matches!(item, SessionUpdate::AgentMessageChunk(text) if text == "turn 2 ok")
        )
    );
    assert!(replay[at + 1..].iter().any(|item| matches!(item, SessionUpdate::UserMessageChunk { text, .. } if text == "回查 ALPHA_ANCHOR_7788")));
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}

/// 【上下文压缩】【测试环境】用会话树 tree 与预设响应 steps 构建独立会话，返回运行时、会话和事件接收端。
fn compaction_fixture(
    tree: SessionTree,
    steps: Vec<StepFn>,
) -> (
    LoopRuntime,
    Arc<AsyncMutex<BuiltinSession>>,
    mpsc::UnboundedReceiver<AcpEvent>,
) {
    let tools = Arc::new(ToolRegistry::default_coding_tools());
    let default_model = SharedRuntimeConfig::new(BuiltinLaunchConfig {
        ephemeral: true,
        ..Default::default()
    })
    .with_registry(|r| r.default_model());
    let session = Arc::new(AsyncMutex::new(BuiltinSession::with_runtime_policy(
        tree,
        None,
        "/repo".into(),
        default_model,
        ThinkingLevel::Off,
        ExecutionMode::Default,
        &tools,
        crate::kernel::tools::shell::ShellSpec::resolve(None),
        ToolPolicyConfig::default(),
        Default::default(),
        false,
        false,
    )));
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let (bg_tx, _bg_rx) = mpsc::unbounded_channel();
    let runtime = LoopRuntime {
        llm: Arc::new(ScriptedLlm::new(steps)),
        tools,
        host: Arc::new(AdapterHost::new(ev_tx.clone())),
        file_locks: Arc::new(FileLockTable::default()),
        background_tasks: BackgroundTaskManager::new(ev_tx.clone(), bg_tx),
        store: None,
        event_tx: ev_tx.clone(),
        extra_env: Vec::new(),
        compaction: CompactionSettings::default(),
        config: SharedRuntimeConfig::new(BuiltinLaunchConfig {
            ephemeral: true,
            compaction_reports: true,
            ..Default::default()
        }),
        jev_evaluator: None,
        memories_dir: std::env::temp_dir().join("sai-mc-tools-test"),
        worker_bridge: None,
        web_runtime: Arc::new(crate::kernel::tools::web::WebRuntime::from_registry(
            crate::kernel::tools::web::WebProviderRegistry::default(),
        )),
        im_runtime: None,
        worker_depth: 0,
    };
    (runtime, session, ev_rx)
}

/// 【上下文压缩】【自动触发】验证常规和超限压缩提交后才替换预览，无参数和返回值。
#[tokio::test]
async fn automatic_context_compaction_emits_one_boundary() {
    let mut tree = SessionTree::new("/repo".into(), None);
    for text in ["保留构建结果".to_owned(), "继续".to_owned()] {
        tree.append(SessionEntryKind::Message {
            message: LlmMessage::User {
                content: vec![ContentBlock::Text { text }],
                timestamp: 1,
            },
        });
        if tree.entries.len() == 1 {
            tree.append(SessionEntryKind::Message {
                message: LlmMessage::Assistant(AssistantMessage {
                    content: vec![ContentBlock::Text {
                        text: "previous build result ".repeat(10_000),
                    }],
                    api: crate::kernel::ai::WireApi::OpenAiCompletions,
                    provider: "test".into(),
                    model: "test".into(),
                    usage: Default::default(),
                    stop_reason: Default::default(),
                    error_message: None,
                    timestamp: 1,
                }),
            });
        }
    }
    let summary = "## 1. 目标与核心约束\n保留构建结果。\n## 2. 已完成进展与关键决策\n已核对构建。\n## 3. 涉及文件与精确变更\n无。\n## 4. 近期关键原话锚点\n（由引擎补全）";
    let sid = tree.header.id.clone();
    // 1. 自动触发和超限恢复共用相同的压缩进度协议
    for overflow in [false, true] {
        let (runtime, session, mut events) =
            compaction_fixture(tree.clone(), vec![ScriptedLlm::text(summary)]);
        session.lock().await.model.context_window = 32_000;
        let (_cancel, flag) = watch::channel(false);
        if overflow {
            assert!(force_compact_now(&runtime, &session, &sid, flag).await);
        } else {
            maybe_auto_compact(&runtime, &session, &sid, flag).await;
        }

        // 2. 完整正文在提交后接替预览，不能插入普通助手消息或额外发送结束事件
        let mut updates = std::iter::from_fn(|| events.try_recv().ok()).filter_map(|event| {
            if let AcpEvent::Update { session_id, update } = event {
                assert_eq!(session_id, sid);
                Some(update)
            } else {
                None
            }
        });
        let Some(SessionUpdate::CompactionProgress {
            id,
            progress: CompactionProgress::Started,
        }) = updates.next()
        else {
            panic!("未开始摘要预览");
        };
        assert!(
            matches!(updates.next(), Some(SessionUpdate::CompactionProgress {
            id: active, progress: CompactionProgress::Text(text),
        }) if active == id && text == summary)
        );
        assert!(matches!(
            updates.next(),
            Some(SessionUpdate::ContextCompacted)
        ));
        assert!(matches!(updates.next(), Some(SessionUpdate::Usage { .. })));
        assert!(
            matches!(updates.next(), Some(SessionUpdate::CompactionProgress {
            id: active, progress: CompactionProgress::Committed(body),
        }) if active == id && body == summary.split("\n## 4.").next().unwrap())
        );
        assert!(updates.next().is_none());
        let guard = session.lock().await;
        assert!(guard.tree.entries.iter().any(|entry| matches!(
            entry.kind,
            SessionEntryKind::Compaction { is_snip: false, .. }
        )));
    }
}

#[tokio::test]
async fn microcompact_commit_also_auto_injects_history_recall_tools() {
    let mut tree = SessionTree::new("/repo".into(), None);
    let msg_entry = tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "hello".into(),
            }],
            timestamp: 1,
        },
    });
    let (runtime, session, mut ev_rx) = compaction_fixture(tree, vec![]);
    {
        let guard = session.lock().await;
        assert!(!guard.has_compacted);
        assert_eq!(
            guard
                .tool_router
                .get("history_search")
                .map(|e| e.exposure),
            Some(ToolExposure::Deferred)
        );
    }

    let mut folded = HashMap::new();
    folded.insert(msg_entry.id, "[folded card]".to_string());
    let plan = MicroCompactPlan {
        folded_tool_results: folded,
        offloaded_image_entries: Vec::new(),
        estimated_tokens_saved: 500,
        deduped_count: 0,
        card_folded_count: 1,
        working_set_pinned: Vec::new(),
        reason: "idle",
    };
    // 1. 【上下文压缩】【取消压缩】取消的压缩任务不得产生分割线
    let snapshot = session.lock().await.tree.clone();
    let sid = &snapshot.header.id;
    let output = CompactionOutput {
        summary: "checkpoint".into(),
        first_kept_entry_id: None,
        tokens_before: 500,
        read_files: Vec::new(),
        modified_files: Vec::new(),
        incremental: false,
        archived_from_id: None,
        archived_to_id: None,
        is_snip: true,
        audit_pinned_count: 0,
    };
    let (cancel, flag) = watch::channel(true);
    assert!(
        commit_compaction_output(&runtime, &session, sid, &snapshot, output.clone(), 0, &flag)
            .await
            .is_none()
    );
    assert!(ev_rx.try_recv().is_err());

    // 2. 【上下文压缩】【微压缩】空计划跳过，实际提交时先发布统计再刷新用量
    let mut empty = plan.clone();
    empty.folded_tool_results.clear();
    commit_microcompact(&runtime, &session, sid, empty).await;
    assert!(ev_rx.try_recv().is_err());
    commit_microcompact(&runtime, &session, sid, plan).await;
    let expected = CompactionReport::Micro {
        folded_tools: 1,
        image_entries: 0,
        tokens_saved: 500,
    };
    assert!(matches!(
        ev_rx.try_recv(), Ok(AcpEvent::Update {
            session_id, update: SessionUpdate::CompactionReport(report),
        }) if session_id == *sid && report == expected
    ));
    assert!(matches!(
        ev_rx.try_recv(),
        Ok(AcpEvent::Update {
            update: SessionUpdate::Usage { .. },
            ..
        })
    ));

    // 3. 【上下文压缩】【微压缩回放】折叠统计应能从内核恢复，不应包含原始工具输出
    let replay = session
        .lock()
        .await
        .tree
        .replay_updates_with_compaction(true);
    assert!(matches!(
        replay.last(), Some(SessionUpdate::CompactionReport(report)) if *report == expected
    ));

    // 4. 【上下文压缩】【过期快照】原分支已变化，拒绝提交后不得额外插入分割线
    cancel.send(false).unwrap();
    assert!(
        commit_compaction_output(&runtime, &session, sid, &snapshot, output, 0, &flag)
            .await
            .is_none()
    );
    assert!(ev_rx.try_recv().is_err());
    let guard = session.lock().await;
    assert_eq!(
        guard
            .tree
            .replay_updates()
            .iter()
            .filter(|u| matches!(u, SessionUpdate::ContextCompacted))
            .count(),
        1
    );
    assert!(guard.has_compacted);
    assert_eq!(
        guard
            .tool_router
            .get("history_search")
            .map(|e| e.exposure),
        Some(ToolExposure::Deferred)
    );
    assert_eq!(
        guard.tool_router.get("history_read").map(|e| e.exposure),
        Some(ToolExposure::Deferred)
    );
}

/// 【上下文压缩】【紧急裁剪】验证实时与历史结果均只携带裁剪前用量，无参数和返回值。
#[tokio::test]
async fn compaction_snip_reports_usage_without_internal_notes() {
    let snapshot = SessionTree::new("/repo".into(), None);
    let sid = &snapshot.header.id;
    let (runtime, session, mut events) = compaction_fixture(snapshot.clone(), vec![]);
    let (_cancel, flag) = watch::channel(false);
    let output = CompactionOutput {
        summary: "内部任务与工具证据".into(),
        first_kept_entry_id: None,
        tokens_before: 8200,
        read_files: Vec::new(),
        modified_files: Vec::new(),
        incremental: false,
        archived_from_id: None,
        archived_to_id: None,
        is_snip: true,
        audit_pinned_count: 0,
    };
    assert!(
        commit_compaction_output(&runtime, &session, sid, &snapshot, output, 0, &flag)
            .await
            .is_some()
    );
    let expected = CompactionReport::Snip {
        tokens_before: 8200,
    };
    assert!(matches!(
        events.try_recv(), Ok(AcpEvent::Update {
            session_id, update: SessionUpdate::CompactionReport(report),
        }) if session_id == *sid && report == expected
    ));
    let guard = session.lock().await;
    assert!(matches!(
        guard.tree.replay_updates_with_compaction(true).last(),
        Some(SessionUpdate::CompactionReport(report)) if *report == expected
    ));
}
