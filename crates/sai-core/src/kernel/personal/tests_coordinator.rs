//! 【Personal Agent】【Phase 1 协调器与会话互转单测】验证：
//! 1. `BotConfig` 向后兼容反序列化与 `Coordinator` 默认安全配置；
//! 2. `selfDeny` 物理禁用主会话写盘工具、同步提升 `worker` 为直连暴露，解绑后原样恢复，且绝不影响下派 Worker；
//! 3. `WorkerTool` 新增 `sessions`/`attach`/`detach` 动作与 `WorkerRuntime` 桥接事件流；
//! 4. 压缩前静默记忆落盘与凭据脱敏。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::watch;

use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::agent::BuiltinSession;
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::{ContentBlock, ThinkingLevel};
use crate::kernel::config::ModelRegistry;
use crate::kernel::session::SessionTree;
use crate::kernel::tests_unit_helpers::NoopHost;
use crate::kernel::tools::exposure::ToolMode;
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::tools::worker::WorkerTool;
use crate::kernel::tools::{KernelTool, ToolContext, ToolRegistry, ToolRisk};
use crate::worker::runtime::{
    DetachedWorkerTransfer, SessionRegistryBridge, WorkerRuntimeConfig, WorkerRuntimeHandle,
};
use crate::worker::{
    LiveSessionBrief, WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse,
};

use super::{
    AutomationKind, BotConfig, BotRoleMode, BotRuntimeScheduler, BotStore, InboxStore,
    SecretsBroker, apply_bot_to_session_with_tools, build_bot_persona_prompt,
    format_active_workers_ledger, format_pre_compaction_memory_note, format_worker_event_wakeup,
};

fn temp_coord_dir(tag: &str) -> PathBuf {
    let mut bytes = [0u8; 4];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    let dir = std::env::temp_dir().join(format!("sai-coord-{tag}-{}", hex::encode(bytes)));
    std::fs::create_dir_all(&dir).expect("创建临时测试目录");
    dir
}

struct StubSessionBridge {
    sessions: Mutex<Vec<LiveSessionBrief>>,
    attached: Mutex<Vec<String>>,
    detached: Mutex<Vec<String>>,
}

impl StubSessionBridge {
    fn new(sessions: Vec<LiveSessionBrief>) -> Self {
        Self {
            sessions: Mutex::new(sessions),
            attached: Mutex::new(Vec::new()),
            detached: Mutex::new(Vec::new()),
        }
    }
}

impl SessionRegistryBridge for StubSessionBridge {
    fn list_live_sessions(&self) -> Vec<LiveSessionBrief> {
        self.sessions.lock().unwrap().clone()
    }

    fn attach_session(&self, request: WorkerRpcRequest) -> WorkerRpcResponse {
        if let WorkerRpcRequest::Attach { session_id, .. } = request {
            self.attached.lock().unwrap().push(session_id.clone());
            WorkerRpcResponse::Ok {
                message: format!("已纳管会话 {session_id} 为 Worker"),
                worker: None,
                workers: Vec::new(),
                reply: None,
                capabilities: None,
            }
        } else {
            WorkerRpcResponse::Err {
                message: "非 attach 请求".into(),
            }
        }
    }

    fn register_detached_session(
        &self,
        transfer: DetachedWorkerTransfer,
    ) -> Result<String, String> {
        self.detached
            .lock()
            .unwrap()
            .push(transfer.worker_id.clone());
        Ok(format!(
            "Worker {} 已释放为独立会话 {}",
            transfer.worker_id,
            transfer.session_id.as_deref().unwrap_or("new")
        ))
    }
}

fn output_text(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn bot_config_deserializes_legacy_json_as_always_on_coordinator() {
    let legacy = json!({
        "id": "ops",
        "name": "Ops",
        "description": "legacy bot",
        "backend": "builtin",
        "workspaces": [],
        "permission_mode": "ask",
        "who_can_ask": [],
        "policy_rules": [],
        "grants": [],
        "egress": {},
        "look_around": {},
        "memory_upkeep": {},
        "automations": [],
        "enabled": true,
        "created_at": "2026-12-10T00:00:00Z",
        "updated_at": "2026-12-10T00:00:00Z"
    });
    let cfg: BotConfig = serde_json::from_value(legacy).expect("反序列化旧版 bot.json");
    assert_eq!(cfg.role_mode, BotRoleMode::Coordinator);
    assert!(cfg.auto_start);
    assert!(cfg.auto_connect_im);
    assert_eq!(cfg.max_concurrent_workers, 4);
    assert_eq!(cfg.max_daily_worker_spawns, 40);
}

#[test]
fn coordinator_self_deny_blocks_heavy_tools_and_restores_on_unbind() {
    let dir = temp_coord_dir("self-deny");
    let sched = BotRuntimeScheduler::new(
        BotStore::new(dir.join("bots")),
        InboxStore::new(dir.join("inbox.json")),
        SecretsBroker::new(dir.join("secrets.json")),
    );
    let cfg = BotConfig::new_safe("chief", "Chief", "总控协调器").unwrap();
    let profile = sched.bots.create_bot(cfg, "", "").unwrap();

    let tools = ToolRegistry::default_coding_tools();
    let model = ModelRegistry::load(&BuiltinLaunchConfig {
        models_path: Some(dir.join("models.json")),
        ..BuiltinLaunchConfig::default()
    })
    .default_model();
    let mut session = BuiltinSession::with_mode(
        SessionTree::new(dir.to_string_lossy().into_owned(), None),
        None,
        dir.to_string_lossy().into_owned(),
        model,
        ThinkingLevel::Medium,
        ExecutionMode::Default,
    );

    // 1. 绑定前常规会话具备 bash/edit/write，且 worker 默认 Deferred
    let before = session.tool_router.direct_names();
    assert!(before.contains(&"bash"));
    assert!(before.contains(&"edit"));
    assert!(!before.contains(&"worker"));

    // 2. 绑定 Coordinator Bot 后，主会话物理移除 edit/write/apply_patch，但保留 bash/read 并提升 worker 为直连
    apply_bot_to_session_with_tools(
        &mut session,
        &sched,
        Some("chief"),
        AutomationKind::Routine,
        None,
        false,
        &tools,
    )
    .unwrap();
    let coord_names = session.tool_router.direct_names();
    assert_eq!(session.tool_policy.mode, ToolMode::Direct);
    assert!(coord_names.contains(&"bash"));
    let mut custom = profile.config.clone();
    custom.coordinator_self_deny = vec!["bash".into()];
    assert!(super::effective_coordinator_self_deny(&custom).contains(&"bash".to_owned()));
    assert!(!coord_names.contains(&"write"));
    assert!(!coord_names.contains(&"edit"));
    assert!(!coord_names.contains(&"apply_patch"));
    assert!(coord_names.contains(&"read"));
    assert!(coord_names.contains(&"worker"));
    assert!(coord_names.contains(&"bot_self"));
    assert!(tools.get("bot_self").is_none());

    let persona = build_bot_persona_prompt(&profile);
    assert!(persona.contains("COORDINATOR RUNTIME DISCIPLINE"));
    assert!(persona.contains("wait: false"));

    // 3. 【个人助手】【切换权限】Full 恢复编辑工具，降为只读后工具和执行守卫同时收紧
    let mut active = profile.clone();
    active.config.permission_mode = super::BotPermissionMode::FullAccess;
    super::session_binding::sync_bot_permission(&mut session, &active, &tools);
    assert_eq!(session.mode, ExecutionMode::Yolo);
    assert_eq!(
        session.bot_guard.as_ref().unwrap().policy.mode,
        super::BotPermissionMode::FullAccess
    );
    for name in ["write", "edit", "apply_patch", "bash"] {
        assert!(session.tool_router.direct_names().contains(&name), "{name}");
    }
    active.config.permission_mode = super::BotPermissionMode::ReadOnly;
    super::session_binding::sync_bot_permission(&mut session, &active, &tools);
    assert_eq!(session.mode, ExecutionMode::Plan);
    assert!(!session.tool_router.direct_names().contains(&"edit"));
    assert_eq!(
        session.bot_guard.as_ref().unwrap().policy.mode,
        super::BotPermissionMode::ReadOnly
    );

    // 4. 解绑 Bot 后原样恢复基础工具策略
    apply_bot_to_session_with_tools(
        &mut session,
        &sched,
        None,
        AutomationKind::Routine,
        None,
        false,
        &tools,
    )
    .unwrap();
    let restored = session.tool_router.direct_names();
    assert!(restored.contains(&"bash"));
    assert!(restored.contains(&"edit"));
    assert!(!restored.contains(&"worker"));
    assert!(!restored.contains(&"bot_self"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn direct_role_mode_keeps_local_write_tools_and_promotes_worker() {
    let dir = temp_coord_dir("direct-mode");
    let sched = BotRuntimeScheduler::new(
        BotStore::new(dir.join("bots")),
        InboxStore::new(dir.join("inbox.json")),
        SecretsBroker::new(dir.join("secrets.json")),
    );
    let mut cfg = BotConfig::new_safe("direct-bot", "Direct", "直连助手").unwrap();
    cfg.role_mode = BotRoleMode::Direct;
    sched.bots.create_bot(cfg, "", "").unwrap();

    let tools = ToolRegistry::default_coding_tools();
    let model = ModelRegistry::load(&BuiltinLaunchConfig {
        models_path: Some(dir.join("models.json")),
        ..BuiltinLaunchConfig::default()
    })
    .default_model();
    let mut session = BuiltinSession::with_mode(
        SessionTree::new(dir.to_string_lossy().into_owned(), None),
        None,
        dir.to_string_lossy().into_owned(),
        model,
        ThinkingLevel::Medium,
        ExecutionMode::Default,
    );
    apply_bot_to_session_with_tools(
        &mut session,
        &sched,
        Some("direct-bot"),
        AutomationKind::Routine,
        None,
        false,
        &tools,
    )
    .unwrap();
    let names = session.tool_router.direct_names();
    assert!(names.contains(&"bash"));
    assert!(names.contains(&"edit"));
    assert!(names.contains(&"worker"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn worker_tool_supports_sessions_and_attach_via_session_bridge() {
    let stub = Arc::new(StubSessionBridge::new(vec![LiveSessionBrief {
        session_id: "sess-live-1".into(),
        backend: "builtin".into(),
        cwd: "/tmp/repo".into(),
        title: "修复编译错误".into(),
        running: false,
        activity: "waiting_input".into(),
        pending_decisions: 0,
        model: None,
        source: "managed".into(),
        is_worker: false,
        worker_id: None,
    }]));

    let runtime = WorkerRuntimeHandle::spawn(WorkerRuntimeConfig {
        session_bridge: Some(stub.clone()),
        ..Default::default()
    });
    let tool = WorkerTool;
    assert_eq!(
        tool.effective_risk(&json!({"action": "sessions"})),
        ToolRisk::Read
    );
    assert_eq!(
        tool.effective_risk(&json!({"action": "attach", "session_id": "sess-live-1"})),
        ToolRisk::Interactive
    );
    assert_eq!(
        tool.effective_risk(
            &json!({"action": "attach", "session_id": "sess-live-1", "permission": "auto"})
        ),
        ToolRisk::Execute
    );
    assert_eq!(
        tool.effective_risk(&json!({"action": "detach", "target": "w-1"})),
        ToolRisk::Interactive
    );

    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let ctx = ToolContext {
        session_id: "bot:chief".into(),
        cwd: PathBuf::from("/tmp/repo"),
        extra_env: Vec::new(),
        file_locks: Arc::new(FileLockTable::default()),
        cancel: cancel_rx,
        user_steer: None,
        on_output_delta: Arc::new(|_| {}),
        host: Arc::new(NoopHost),
        background_tasks: None,
        goal_runtime: None,
        session_history: None,
        memories_dir: None,
        runtime_bridge: None,
        worker_bridge: Some(Arc::new(runtime.clone())),
        web_runtime: None,
        im_runtime: None,
        write_scope: Default::default(),
        worker_depth: 0,
    };

    let list_out = tool
        .execute("c1", json!({"action": "sessions"}), ctx.clone())
        .await;
    assert!(!list_out.is_error);
    assert!(output_text(&list_out.content).contains("sess-live-1"));

    let attach_out = tool
        .execute(
            "c2",
            json!({"action": "attach", "session_id": "sess-live-1", "name": "fixer"}),
            ctx,
        )
        .await;
    assert!(!attach_out.is_error);
    assert_eq!(stub.attached.lock().unwrap().as_slice(), ["sess-live-1"]);
    runtime.shutdown_all();
}

#[test]
fn daily_memory_flush_and_ledger_formatting_redact_secrets() {
    let dir = temp_coord_dir("memory-flush");
    let store = BotStore::new(dir.join("bots"));
    let cfg = BotConfig::new_safe("keeper", "Keeper", "记忆测试").unwrap();
    store.create_bot(cfg, "", "").unwrap();

    let note = format_pre_compaction_memory_note(
        "已定位问题，token=sk-1234567890abcdef1234567890",
        &["src/main.rs".into()],
        &["src/lib.rs".into()],
    );
    let path = store.append_daily_memory_note("keeper", &note).unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("Compaction Checkpoint Flush"));
    assert!(!content.contains("sk-1234567890abcdef1234567890"));

    let wakeup = format_worker_event_wakeup(
        "w-1",
        "coder",
        "completed",
        "修复完成，未泄露密钥 ghp_1234567890abcdefghij1234567890abcd",
        &["src/lib.rs".into()],
        Some("1 file changed"),
        None,
        &[],
    );
    assert!(wakeup.contains("<worker-event worker_id=\"w-1\""));
    assert!(!wakeup.contains("ghp_1234567890abcdefghij1234567890abcd"));
    assert!(!wakeup.contains("Recent direct user messages"));

    let takeover_wakeup = format_worker_event_wakeup(
        "wa-1",
        "agy-session",
        "completed",
        "已按要求改为排查支付回调超时",
        &[],
        None,
        None,
        &[
            "先别改登录逻辑，改查支付回调超时".into(),
            "附带排查令牌 sk-1234567890abcdef1234567890".into(),
        ],
    );
    assert!(takeover_wakeup.contains("Recent direct user messages to this worker"));
    assert!(takeover_wakeup.contains("先别改登录逻辑，改查支付回调超时"));
    assert!(takeover_wakeup.contains("user interacted directly with this worker"));
    assert!(!takeover_wakeup.contains("sk-1234567890abcdef1234567890"));

    let ledger = format_active_workers_ledger(
        &[crate::worker::WorkerSummary {
            worker_id: "w-1".into(),
            name: "coder".into(),
            status: "running".into(),
            acp: "builtin".into(),
            acp_cmd: "builtin".into(),
            model: "test".into(),
            cwd: "/tmp/repo".into(),
            parent_session_id: "bot:keeper".into(),
            session_id: Some("s1".into()),
            permission: WorkerPermissionPolicy::Ask,
            oneshot: false,
            depth: 1,
            turns_completed: 0,
            progress: None,
            role: Some("coder".into()),
            group: None,
            scope: None,
            worktree_branch: Some("sai-worker/w-1".into()),
            worktree_path: None,
            timeout_secs: None,
            duration_ms: None,
            tool_calls_count: 0,
            changed_files: Vec::new(),
            diff_stat: None,
            exit_reason: None,
            artifact_path: None,
            last_reply: None,
            last_error: None,
        }],
        &[],
    );
    assert!(ledger.contains("<coordinator-ledger>"));
    assert!(ledger.contains("branch=sai-worker/w-1"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reapplying_same_bot_on_resume_deduplicates_and_hides_runtime_context_from_replay() {
    let dir = temp_coord_dir("dedup-resume");
    let sched = BotRuntimeScheduler::new(
        BotStore::new(dir.join("bots")),
        InboxStore::new(dir.join("inbox.json")),
        SecretsBroker::new(dir.join("secrets.json")),
    );
    let mut cfg = BotConfig::new_safe("resume-bot", "ResumeBot", "恢复去重测试").unwrap();
    cfg.role_mode = BotRoleMode::Coordinator;
    sched
        .bots
        .create_bot(cfg, "# SOUL\n严谨回答", "# MEMORY")
        .unwrap();

    // 1. 模拟已含旧版无属性 `<runtime-context>` 与真实用户消息的历史会话树
    let mut tree = SessionTree::new(dir.to_string_lossy().into_owned(), None);
    let real_user = crate::kernel::adapter_prompt_inspect::build_user_llm_message(
        "检查仓库 PR".into(),
        Vec::new(),
    );
    tree.append(crate::kernel::session::SessionEntryKind::Message { message: real_user });
    let legacy_inject = crate::kernel::adapter_prompt_inspect::build_user_llm_message(
        "<runtime-context>\nActive Personal Bot switched to `ResumeBot` (resume-bot, role_mode=Coordinator).\n</runtime-context>".into(),
        Vec::new(),
    );
    tree.append(crate::kernel::session::SessionEntryKind::Message {
        message: legacy_inject,
    });

    let tools = ToolRegistry::default_coding_tools();
    let model = ModelRegistry::load(&BuiltinLaunchConfig {
        models_path: Some(dir.join("models.json")),
        ..BuiltinLaunchConfig::default()
    })
    .default_model();
    let mut session = BuiltinSession::with_mode(
        tree,
        None,
        dir.to_string_lossy().into_owned(),
        model,
        ThinkingLevel::Medium,
        ExecutionMode::Default,
    );

    // 2. 首次在已有历史上绑定 Bot：仅追加 1 条带 kind="personal-bot" 的内部增量
    let before = session.tree.entries.len();
    apply_bot_to_session_with_tools(
        &mut session,
        &sched,
        Some("resume-bot"),
        AutomationKind::Routine,
        None,
        false,
        &tools,
    )
    .unwrap();
    let after_first = session.tree.entries.len();
    assert_eq!(after_first, before + 1);

    // 3. 模拟守护进程重启/会话恢复再次绑定同一 Bot 且人设未变：绝不重复追加
    apply_bot_to_session_with_tools(
        &mut session,
        &sched,
        Some("resume-bot"),
        AutomationKind::Routine,
        None,
        false,
        &tools,
    )
    .unwrap();
    assert_eq!(
        session.tree.entries.len(),
        after_first,
        "同 Bot 人设未变更时重复绑定不得再次写入 <runtime-context>"
    );

    // 4. 追加带 <coordinator-ledger> 前缀的用户消息与 <worker-event> 内部唤醒消息
    let prefixed_user = crate::kernel::adapter_prompt_inspect::build_user_llm_message(
        "<coordinator-ledger>\nActive workers:\n- w-1 (coder) status=running\n</coordinator-ledger>\n\n汇总一下进展".into(),
        Vec::new(),
    );
    session
        .tree
        .append(crate::kernel::session::SessionEntryKind::Message {
            message: prefixed_user,
        });
    let worker_wakeup = crate::kernel::adapter_prompt_inspect::build_user_llm_message(
        "<worker-event worker_id=\"w-1\" name=\"coder\" kind=\"completed\">\nSummary:\n已完成\n</worker-event>".into(),
        Vec::new(),
    );
    session
        .tree
        .append(crate::kernel::session::SessionEntryKind::Message {
            message: worker_wakeup,
        });

    // 5. 回放历史时间线时，旧版/新版 <runtime-context> 与 <worker-event> 均隐藏，<coordinator-ledger> 前缀被无痕剥离
    let updates = session.tree.replay_updates();
    let visible_users: Vec<&str> = updates
        .iter()
        .filter_map(|u| match u {
            crate::acp::SessionUpdate::UserMessageChunk { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(visible_users, vec!["检查仓库 PR", "汇总一下进展"]);
    let _ = std::fs::remove_dir_all(&dir);
}
