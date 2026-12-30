//! 【Worker 编排】【会话与 Worker 双向转换测试】覆盖普通会话纳管（`attach`）、
//! 运行中 Worker 脱离为普通会话（`detach`）、环检测与子树深度重算、CLI 权限护栏、
//! Worktree 保留、主后端保护以及 TUI `/worker` 斜杠命令。

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use crate::acp::{
    AcpCommand, AcpEvent, PermissionOption, PermissionRequest, SessionSummary, SessionUpdate,
};
use crate::backend::BackendHandle;
use crate::background::BackgroundTracker;
use crate::input::InputEditor;
use crate::transcript::Transcript;
use crate::worker::worktree::WorktreeHandle;
use crate::worker::{
    WorkerControlCall, WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse, worker_slot_key,
};

use super::acp_pool::{CallbackBatchKey, PendingCallbackBatch, PendingCallbackEntry};
use super::session_slot::{SessionSlot, WorkerMeta};
use super::{App, InFlightPrompt, QueuedMessage};

fn make_app_with_primary(sid: &str) -> (App, mpsc::UnboundedReceiver<AcpCommand>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/repo".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some(sid.into());
    app.transcript.title = Some(format!("主会话-{sid}"));
    app.workers.runs_root = std::env::temp_dir().join(format!(
        "sai-worker-convert-test-{}-{}",
        std::process::id(),
        sid
    ));
    (app, rx)
}

fn make_slot(
    app: &App,
    sid: &str,
    title: &str,
    backend_id: u64,
    worker: Option<WorkerMeta>,
    worktree: Option<WorktreeHandle>,
    connecting: bool,
) -> SessionSlot {
    let mut transcript = Transcript::new();
    if !sid.is_empty() {
        transcript.session_id = Some(sid.into());
    }
    transcript.title = Some(title.into());
    SessionSlot {
        session_id: sid.into(),
        backend_id,
        worker,
        worktree,
        active_bot: None,
        cwd: "/repo".into(),
        transcript: transcript.into(),
        editor: InputEditor::new(),
        shell: None,
        pending_images: Vec::new(),
        image_seq: 0,
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: "default".into(),
        fallback_model_name: "TestModel".into(),
        background: BackgroundTracker::default(),
        subagents: app.subagents.fresh_with_same_root(),
        todo_call_ids: HashSet::new(),
        todo_bar_expanded: true,
        busy: false,
        queued_messages: VecDeque::new(),
        in_flight_prompts: Vec::new(),
        async_turn_last_event: None,
        async_turn_saw_usage: false,
        connecting,
        pending_resume: None,
        scroll: 0,
        auto_follow: true,
        permission: None,
        elicitation: None,
        current_goal: None,
        has_unread_done: false,
        last_activity_at: Instant::now(),
        updated_at: chrono::Utc::now().to_rfc3339(),
    }
}

fn insert_ordinary_bg_session(app: &mut App, sid: &str, title: &str, history_reply: &str) {
    let mut slot = make_slot(app, sid, title, 0, None, None, false);
    slot.transcript
        .push_user("之前的调研问题".into(), Vec::new());
    slot.transcript.append_assistant(history_reply);
    app.parallel_sessions.insert(sid.into(), slot);
}

#[allow(clippy::too_many_arguments)]
fn register_spawned_worker(
    app: &mut App,
    name: &str,
    parent_key: &str,
    acp_sid: &str,
    depth: usize,
    permission: WorkerPermissionPolicy,
    worktree: Option<WorktreeHandle>,
    connecting: bool,
) -> (String, String, u64, mpsc::UnboundedReceiver<AcpCommand>) {
    let (wid, _) = app.workers.alloc_worker_id();
    let slot_key = worker_slot_key(&wid);
    let (tx, rx) = mpsc::unbounded_channel();
    let bid = app
        .workers
        .register_test_backend(BackendHandle::dummy_for_test(tx), slot_key.clone());
    app.workers
        .backend_info
        .insert(bid, ("codex".into(), "codex-acp".into()));
    let meta = WorkerMeta {
        worker_id: wid.clone(),
        slot_key: slot_key.clone(),
        name: name.into(),
        parent_session_id: parent_key.into(),
        acp_label: "codex".into(),
        acp_cmd: "codex-acp".into(),
        role: None,
        group: None,
        scope: None,
        requested_model: None,
        requested_effort: None,
        requested_mode: None,
        permission_policy: permission,
        timeout_secs: None,
        oneshot: false,
        depth,
        pending_config_acks: 0,
        closed: false,
        turns_completed: 0,
        consumed_turn: 0,
        turn_started_at: Some(Instant::now()),
        last_duration_ms: None,
        tool_calls_count: 0,
        exit_reason: None,
        last_artifact_path: None,
        changed_files: Vec::new(),
        diff_stat: None,
        waiting_approval_since: None,
        approval_alerted: false,
        current_action: None,
        last_reply: None,
        last_error: None,
        recent_human_messages: Vec::new(),
    };
    let mut slot = make_slot(app, acp_sid, name, bid, Some(meta), worktree, connecting);
    slot.busy = !connecting;
    app.parallel_sessions.insert(slot_key.clone(), slot);
    (wid, slot_key, bid, rx)
}

fn attach_req(session_id: &str, parent: &str) -> WorkerRpcRequest {
    WorkerRpcRequest::Attach {
        session_id: session_id.into(),
        parent_session_id: Some(parent.into()),
        name: None,
        role: None,
        group: None,
        prompt: None,
        permission: None,
        readonly: false,
        scope: None,
        timeout_secs: None,
        oneshot: false,
        wait: false,
        depth: 0,
    }
}

fn call_rpc(app: &mut App, req: WorkerRpcRequest) -> WorkerRpcResponse {
    let (tx, mut rx) = oneshot::channel();
    app.handle_worker_control_call(WorkerControlCall {
        guard: None,
        request: req,
        reply: tx,
    });
    rx.try_recv().expect("sync rpc should reply immediately")
}

fn sample_permission(sid: &str, kind: &str, title: &str) -> PermissionRequest {
    PermissionRequest {
        rpc_id: json!(42),
        session_id: sid.into(),
        tool_call_id: "tc-1".into(),
        title: title.into(),
        kind: kind.into(),
        raw_input: Some(json!({ "path": "/repo/src/lib.rs" })),
        options: vec![
            PermissionOption {
                option_id: "allow-once".into(),
                name: "Allow once".into(),
                kind: "allow_once".into(),
            },
            PermissionOption {
                option_id: "reject-once".into(),
                name: "Reject".into(),
                kind: "reject_once".into(),
            },
        ],
        audit_escalation: None,
    }
}

#[test]
fn attach_ordinary_bg_session_runs_worker_hooks_and_close_preserves_primary_backend() {
    let (mut app, mut primary_rx) = make_app_with_primary("sess-main");
    insert_ordinary_bg_session(&mut app, "sess-research", "架构调研", "已有三段结论");

    // 1. 纳管前普通后台会话出现在 Sessions，不在 Workers
    assert!(
        app.build_sidebar_sessions()
            .iter()
            .any(|s| s.session_id == "sess-research")
    );
    assert!(app.build_sidebar_workers().is_empty());

    // 2. 通过 CLI RPC 将普通后台会话纳管为只读+目录护栏 Worker，保留原 slot_key 与对话历史
    let resp = call_rpc(
        &mut app,
        WorkerRpcRequest::Attach {
            session_id: "sess-research".into(),
            parent_session_id: Some("sess-main".into()),
            name: Some("researcher".into()),
            role: None,
            group: None,
            prompt: Some("整理模块边界".into()),
            permission: None,
            readonly: true,
            scope: Some("/repo/docs".into()),
            timeout_secs: Some(60),
            oneshot: false,
            wait: false,
            depth: 0,
        },
    );
    let wid = match resp {
        WorkerRpcResponse::Ok { worker, .. } => {
            let w = worker.expect("attach should return worker summary");
            assert_eq!(w.name, "researcher");
            assert_eq!(w.parent_session_id, "sess-main");
            assert_eq!(w.permission, WorkerPermissionPolicy::Readonly);
            w.worker_id
        }
        other => panic!("expected Ok attach response, got {other:?}"),
    };
    assert!(app.parallel_sessions.contains_key("sess-research"));
    assert!(
        app.build_sidebar_sessions()
            .iter()
            .any(|s| s.session_id == "sess-research")
    );
    assert!(
        app.build_sidebar_workers()
            .iter()
            .any(|w| w.slot_key == "sess-research" && w.name == "researcher")
    );

    // 3. 首条任务经主后端下发到原 session_id，且流式更新采集 Worker 工具计数
    let prompt_id = match primary_rx.try_recv().expect("prompt should dispatch") {
        AcpCommand::Prompt {
            prompt_id,
            session_id,
            text,
            ..
        } => {
            assert_eq!(session_id, "sess-research");
            assert_eq!(text, "整理模块边界");
            prompt_id
        }
        other => panic!("expected Prompt command, got {other:?}"),
    };
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-research".into(),
        update: SessionUpdate::ToolCall {
            call_id: "tc-read".into(),
            name: "read".into(),
            title: "读取 src/lib.rs".into(),
            kind: "read".into(),
            status: "completed".into(),
            raw_input: None,
            output: None,
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    assert_eq!(
        app.parallel_sessions["sess-research"]
            .worker
            .as_ref()
            .unwrap()
            .tool_calls_count,
        1
    );

    // 4. 【终端会话】【激活纳管会话】直接使用原槽位，不丢失工具记录或重复加载
    app.switch_or_load_session("sess-research".into());
    assert!(app.active_worker.is_some());
    assert!(
        app.build_sidebar_sessions()
            .iter()
            .any(|s| s.session_id == "sess-research")
    );
    assert!(app.transcript.entries.iter().any(|e| matches!(
        &e.kind, crate::transcript::EntryKind::Tool { call_id, .. } if call_id == "tc-read"
    )));
    app.switch_or_load_session("sess-main".into());
    assert!(primary_rx.try_recv().is_err());

    // 5. Readonly + Scope 护栏覆盖 Allow / Ask / Deny 三分支
    app.handle_acp_event(AcpEvent::PermissionRequested(sample_permission(
        "sess-research",
        "read",
        "Read src/lib.rs",
    )));
    match primary_rx.try_recv().expect("readonly allow answer") {
        AcpCommand::AnswerPermission { option_id, .. } => {
            assert_eq!(option_id.as_deref(), Some("allow-once"));
        }
        other => panic!("expected allow AnswerPermission, got {other:?}"),
    }
    let mut in_scope_edit = sample_permission("sess-research", "edit", "Edit docs/guide.md");
    in_scope_edit.raw_input = Some(json!({ "path": "/repo/docs/guide.md" }));
    app.handle_acp_event(AcpEvent::PermissionRequested(in_scope_edit));
    assert!(app.parallel_sessions["sess-research"].permission.is_some());
    assert!(
        app.parallel_sessions["sess-research"]
            .worker
            .as_ref()
            .unwrap()
            .waiting_approval_since
            .is_some()
    );
    app.handle_acp_event(AcpEvent::PermissionRequested(sample_permission(
        "sess-research",
        "edit",
        "Edit src/lib.rs",
    )));
    match primary_rx.try_recv().expect("out-of-scope deny answer") {
        AcpCommand::AnswerPermission { option_id, .. } => assert!(option_id.is_none()),
        other => panic!("expected deny AnswerPermission, got {other:?}"),
    }

    // 6. 回合结束后自动将结果回传至主会话，且 close 严禁关闭主后端 self.client
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-research".into(),
        update: SessionUpdate::AgentMessageChunk("模块边界已完成梳理".into()),
    });
    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id,
        stop_reason: "end_turn".into(),
        usage: None,
    });
    match primary_rx.try_recv().expect("callback prompt to parent") {
        AcpCommand::Prompt {
            session_id, text, ..
        } => {
            assert_eq!(session_id, "sess-main");
            assert!(text.contains("[Worker 回复]"));
            assert!(text.contains("模块边界已完成梳理"));
        }
        other => panic!("expected callback Prompt to parent, got {other:?}"),
    }
    let close_resp = call_rpc(
        &mut app,
        WorkerRpcRequest::Close {
            target: Some(wid),
            all: false,
        },
    );
    assert!(matches!(close_resp, WorkerRpcResponse::Ok { .. }));
    assert!(app.client.is_some());
    assert!(!app.parallel_sessions.contains_key("sess-research"));
    while let Ok(cmd) = primary_rx.try_recv() {
        assert!(!matches!(cmd, AcpCommand::Shutdown));
    }
}

#[test]
fn attach_foreground_busy_session_supports_wait_and_blocks_wait_with_prompt() {
    let (mut app, _rx) = make_app_with_primary("sess-busy-fg");
    insert_ordinary_bg_session(&mut app, "sess-parent", "编排主会话", "待汇总");
    app.busy = true;
    app.in_flight_prompts.push(InFlightPrompt {
        id: 7,
        message: QueuedMessage {
            text: "深度分析日志".into(),
            images: Vec::new(),
            already_displayed: false,
            from_user: false,
        },
        user_entry_id: None,
        was_concurrent: false,
    });

    // 1. 运行中同时传入 --prompt 与 --wait 必须拒绝
    let mut bad_req = attach_req("current", "sess-parent");
    if let WorkerRpcRequest::Attach { prompt, wait, .. } = &mut bad_req {
        *prompt = Some("额外新任务".into());
        *wait = true;
    }
    assert!(matches!(
        call_rpc(&mut app, bad_req),
        WorkerRpcResponse::Err { .. }
    ));

    // 2. 不传 --prompt 仅用 --wait 热纳管当前运行中回合，待结束时唤醒等待者
    let mut wait_req = attach_req("sess-busy-fg", "sess-parent");
    if let WorkerRpcRequest::Attach { wait, name, .. } = &mut wait_req {
        *name = Some("hot-attach".into());
        *wait = true;
    }
    let (tx, mut wait_rx) = oneshot::channel();
    app.handle_worker_control_call(WorkerControlCall {
        guard: None,
        request: wait_req,
        reply: tx,
    });
    assert!(app.active_worker.is_some());
    assert!(wait_rx.try_recv().is_err());

    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-busy-fg".into(),
        update: SessionUpdate::AgentMessageChunk("日志根因已定位".into()),
    });
    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: 7,
        stop_reason: "end_turn".into(),
        usage: None,
    });
    match wait_rx.try_recv().expect("waiter should wake on finish") {
        WorkerRpcResponse::Ok { reply, .. } => assert_eq!(reply.as_deref(), Some("日志根因已定位")),
        other => panic!("expected Ok with reply, got {other:?}"),
    }
}

#[test]
fn attach_enforces_cycle_detection_subtree_depth_and_cli_auto_guardrail() {
    let (mut app, _rx) = make_app_with_primary("sess-root");
    app.workers.max_depth = 2;
    insert_ordinary_bg_session(&mut app, "sess-a", "节点A", "A");
    insert_ordinary_bg_session(&mut app, "sess-b", "节点B", "B");

    // 1. 禁止自环纳管
    let self_loop = call_rpc(&mut app, attach_req("sess-a", "sess-a"));
    assert!(matches!(self_loop, WorkerRpcResponse::Err { message } if message.contains("自环")));

    // 2. CLI 纳管禁止静默启用 --permission auto
    let mut auto_req = attach_req("sess-a", "sess-root");
    if let WorkerRpcRequest::Attach { permission, .. } = &mut auto_req {
        *permission = Some(WorkerPermissionPolicy::Auto);
    }
    assert!(
        matches!(call_rpc(&mut app, auto_req), WorkerRpcResponse::Err { message } if message.contains("安全护栏"))
    );

    // 3. 祖先环检测：sess-a -> child_w 后禁止将 sess-a 挂到 child_w 下
    let (child_wid, _, _, _) = register_spawned_worker(
        &mut app,
        "child-of-a",
        "sess-a",
        "sess-child-a",
        1,
        WorkerPermissionPolicy::Ask,
        None,
        false,
    );
    let cycle = call_rpc(&mut app, attach_req("sess-a", &child_wid));
    assert!(matches!(cycle, WorkerRpcResponse::Err { message } if message.contains("循环依赖")));

    // 4. 子树嵌套深度溢出检测（sess-b depth=1，带子节点的 sess-a 挂到 sess-b 下将达 depth=3 > 2）
    let mut req_b = attach_req("sess-b", "sess-root");
    if let WorkerRpcRequest::Attach { name, .. } = &mut req_b {
        *name = Some("worker-b".into());
    }
    assert!(matches!(
        call_rpc(&mut app, req_b),
        WorkerRpcResponse::Ok { .. }
    ));
    let overflow = call_rpc(&mut app, attach_req("sess-a", "worker-b"));
    assert!(matches!(overflow, WorkerRpcResponse::Err { message } if message.contains("深度")));

    // 5. 未加载冷会话给出明确加载提示
    app.recent_sessions.push(SessionSummary {
        session_id: "sess-cold-999".into(),
        cwd: "/repo".into(),
        title: "冷会话".into(),
        updated_at: String::new(),
        backend: String::new(),
        parent_session_id: None,
    });
    let cold = call_rpc(&mut app, attach_req("sess-cold", "sess-root"));
    assert!(matches!(cold, WorkerRpcResponse::Err { message } if message.contains("未加载到内存")));
}

#[test]
fn detach_worker_preserves_backend_worktree_children_and_wakes_waiters() {
    let (mut app, mut primary_rx) = make_app_with_primary("sess-main");
    let wt = WorktreeHandle {
        source_repo: PathBuf::from("/repo"),
        worktree_path: PathBuf::from("/tmp/wt-worker-1"),
        branch: "sai-worker/w-1-coder".into(),
        base_head: "abc1234".into(),
    };
    let (w1_id, w1_key, w1_bid, _w1_rx) = register_spawned_worker(
        &mut app,
        "coder",
        "sess-main",
        "sess-w1-acp",
        1,
        WorkerPermissionPolicy::Auto,
        Some(wt),
        false,
    );
    let (_w2_id, w2_key, _w2_bid, _w2_rx) = register_spawned_worker(
        &mut app,
        "sub-qa",
        &w1_key,
        "sess-w2-acp",
        2,
        WorkerPermissionPolicy::Ask,
        None,
        false,
    );

    // 挂起 --wait、Fan-in 屏障与合批缓冲
    let (wait_tx, mut wait_rx) = oneshot::channel();
    app.workers
        .wait_replies
        .entry(w1_id.clone())
        .or_default()
        .push(wait_tx);
    let (barrier_tx, mut barrier_rx) = oneshot::channel();
    app.handle_worker_control_call(WorkerControlCall {
        guard: None,
        request: WorkerRpcRequest::Wait {
            targets: vec![w1_id.clone()],
            group: None,
            timeout_secs: Some(60),
        },
        reply: barrier_tx,
    });
    app.workers.pending_batches.insert(
        CallbackBatchKey {
            parent_session_id: "sess-main".into(),
            group: None,
        },
        PendingCallbackBatch {
            entries: vec![PendingCallbackEntry {
                worker_id: w1_id.clone(),
                turn: 1,
                name: "coder".into(),
                acp_label: "codex".into(),
                model_label: "Codex".into(),
                status_word: "completed".into(),
                duration_ms: Some(120),
                changed_files: Vec::new(),
                artifact_path: None,
                body: "旧回执".into(),
                recent_user_messages: Vec::new(),
            }],
            flush_at: Instant::now() + Duration::from_secs(60),
        },
    );

    // 1. 执行 detach：保留后端进程与 worktree，重命名槽位键并刷新子 Worker 父指针与深度
    let detach_resp = call_rpc(
        &mut app,
        WorkerRpcRequest::Detach {
            target: Some(w1_id.clone()),
        },
    );
    assert!(
        matches!(detach_resp, WorkerRpcResponse::Ok { message, .. } if message.contains("sai-worker/w-1-coder"))
    );
    assert!(
        matches!(wait_rx.try_recv().unwrap(), WorkerRpcResponse::Err { message } if message.contains("已转为普通会话"))
    );
    assert!(
        matches!(barrier_rx.try_recv().unwrap(), WorkerRpcResponse::Ok { message, .. } if message.contains("已脱离或关闭"))
    );
    assert!(app.workers.pending_batches.is_empty());

    assert!(!app.parallel_sessions.contains_key(&w1_key));
    let detached = &app.parallel_sessions["sess-w1-acp"];
    assert!(detached.worker.is_none());
    assert_eq!(detached.backend_id, w1_bid);
    assert_eq!(
        detached.worktree.as_ref().map(|h| h.branch.as_str()),
        Some("sai-worker/w-1-coder")
    );
    assert_eq!(
        app.workers.backend_to_slot.get(&w1_bid).map(String::as_str),
        Some("sess-w1-acp")
    );
    assert!(app.workers.clients.contains_key(&w1_bid));
    assert_eq!(
        app.parallel_sessions[&w2_key]
            .worker
            .as_ref()
            .unwrap()
            .parent_session_id,
        "sess-w1-acp"
    );
    assert_eq!(
        app.parallel_sessions[&w2_key]
            .worker
            .as_ref()
            .unwrap()
            .depth,
        1
    );

    // 2. 脱离后独立后端收到的权限与回合结束不再执行 Worker Auto 放行，也不回传旧父会话
    app.handle_worker_acp_event(
        w1_bid,
        AcpEvent::PermissionRequested(sample_permission("sess-w1-acp", "edit", "Edit file")),
    );
    assert!(app.parallel_sessions["sess-w1-acp"].permission.is_some());
    app.handle_worker_acp_event(
        w1_bid,
        AcpEvent::Update {
            session_id: "sess-w1-acp".into(),
            update: SessionUpdate::AgentMessageChunk("独立会话回复".into()),
        },
    );
    app.handle_worker_acp_event(
        w1_bid,
        AcpEvent::PromptFinished {
            prompt_id: 0,
            stop_reason: "end_turn".into(),
            usage: None,
        },
    );
    assert!(primary_rx.try_recv().is_err());

    // 3. 重新纳管脱离后的独立后端会话，无损还原 acp_label、worktree 与子 Worker 深度
    let reattach = call_rpc(&mut app, attach_req("sess-w1-acp", "sess-main"));
    match reattach {
        WorkerRpcResponse::Ok { worker, .. } => {
            let s = worker.expect("reattach summary");
            assert_eq!(s.acp, "codex");
            assert_eq!(s.worktree_branch.as_deref(), Some("sai-worker/w-1-coder"));
            assert_eq!(s.depth, 1);
        }
        other => panic!("expected Ok reattach, got {other:?}"),
    }
    assert_eq!(
        app.parallel_sessions[&w2_key]
            .worker
            .as_ref()
            .unwrap()
            .depth,
        2
    );
}

#[test]
fn detach_rejects_closed_or_connecting_and_tui_slash_worker_commands_work() {
    let (mut app, _rx) = make_app_with_primary("sess-main");
    insert_ordinary_bg_session(&mut app, "sess-bg-1", "后台分析", "历史记录");

    // 1. 尚在连接中与已关闭的 Worker 均不允许 detach
    let (conn_wid, _, _, _) = register_spawned_worker(
        &mut app,
        "booting",
        "sess-main",
        "",
        1,
        WorkerPermissionPolicy::Ask,
        None,
        true,
    );
    assert!(matches!(
        call_rpc(&mut app, WorkerRpcRequest::Detach { target: Some(conn_wid) }),
        WorkerRpcResponse::Err { message } if message.contains("初始化连接中")
    ));

    let (closed_wid, closed_key, _, _) = register_spawned_worker(
        &mut app,
        "done-one",
        "sess-main",
        "sess-done",
        1,
        WorkerPermissionPolicy::Ask,
        None,
        false,
    );
    app.parallel_sessions
        .get_mut(&closed_key)
        .unwrap()
        .worker
        .as_mut()
        .unwrap()
        .closed = true;
    assert!(matches!(
        call_rpc(&mut app, WorkerRpcRequest::Detach { target: Some(closed_wid) }),
        WorkerRpcResponse::Err { message } if message.contains("已关闭")
    ));

    // 2. TUI `/worker attach` 允许用户显式授权 `--permission auto` 且默认归属当前前台
    app.submit_text("/worker attach sess-bg-1 --name \"深入分析\" --permission auto".into());
    let attached = app.parallel_sessions["sess-bg-1"]
        .worker
        .as_ref()
        .expect("TUI /worker attach should convert bg session");
    assert_eq!(attached.name, "深入分析");
    assert_eq!(attached.parent_session_id, "sess-main");
    assert_eq!(attached.permission_policy, WorkerPermissionPolicy::Auto);

    // 3. 切到前台后运行无参 `/worker detach` 脱离回普通会话
    app.switch_or_load_session("sess-bg-1".into());
    assert!(app.active_worker.is_some());
    app.submit_text("/worker detach".into());
    assert!(app.active_worker.is_none());
    assert_eq!(app.transcript.session_id.as_deref(), Some("sess-bg-1"));
    assert!(
        app.build_sidebar_sessions()
            .iter()
            .any(|s| s.session_id == "sess-bg-1" && s.is_current)
    );
}
