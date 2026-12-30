//! 【Worker 编排】【进阶协作机制测试】验证 Fan-in 聚合等待（`worker wait`）、分组与去抖合批回调、
//! 已读去重（`status --last`）、`readonly` 与 `--scope` 权限护栏、硬超时熔断、能力自省、
//! Artifact-first 产物外置与时间线审计、侧栏阻塞置顶色标及 `Alt+1..9` 快捷切入。

use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use crate::acp::{AcpCommand, AcpEvent, PermissionOption, PermissionRequest, SessionUpdate};
use crate::backend::BackendHandle;
use crate::background::BackgroundTracker;
use crate::input::InputEditor;
use crate::theme::{self, ThemePreset};
use crate::transcript::Transcript;
use crate::worker::{
    WorkerControlCall, WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse, worker_slot_key,
};

use super::session_slot::{SessionSlot, WorkerMeta};
use super::{App, QueuedMessage};

#[allow(clippy::too_many_arguments)]
fn inject_worker(
    app: &mut App,
    name: &str,
    parent_sid: &str,
    group: Option<&str>,
    permission: WorkerPermissionPolicy,
    scope: Option<&str>,
    timeout_secs: Option<u64>,
    prompt: Option<&str>,
) -> (String, String, u64, mpsc::UnboundedReceiver<AcpCommand>) {
    let (wid, _) = app.workers.alloc_worker_id();
    let slot_key = worker_slot_key(&wid);
    let (tx, rx) = mpsc::unbounded_channel::<AcpCommand>();
    let bid = app
        .workers
        .register_test_backend(BackendHandle::dummy_for_test(tx), slot_key.clone());

    let mut queued = VecDeque::new();
    if let Some(p) = prompt {
        queued.push_back(QueuedMessage {
            text: p.to_string(),
            images: Vec::new(),
            already_displayed: false,
            from_user: false,
        });
    }
    let meta = WorkerMeta {
        worker_id: wid.clone(),
        slot_key: slot_key.clone(),
        name: name.to_string(),
        parent_session_id: parent_sid.to_string(),
        acp_label: "agy".into(),
        acp_cmd: "agy acp".into(),
        role: None,
        group: group.map(ToOwned::to_owned),
        scope: scope.map(ToOwned::to_owned),
        requested_model: None,
        requested_effort: None,
        requested_mode: None,
        permission_policy: permission,
        timeout_secs,
        oneshot: false,
        depth: 1,
        pending_config_acks: 0,
        closed: false,
        turns_completed: 0,
        consumed_turn: 0,
        turn_started_at: prompt.map(|_| Instant::now()),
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
    let mut transcript = Transcript::new();
    transcript.title = Some(name.to_string());
    let slot = SessionSlot {
        session_id: String::new(),
        backend_id: bid,
        worker: Some(meta),
        worktree: None,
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
        fallback_model_name: "Gemini".into(),
        background: BackgroundTracker::default(),
        subagents: app.subagents.fresh_with_same_root(),
        todo_call_ids: HashSet::new(),
        todo_bar_expanded: true,
        busy: false,
        queued_messages: queued,
        in_flight_prompts: Vec::new(),
        async_turn_last_event: None,
        async_turn_saw_usage: false,
        connecting: true,
        pending_resume: None,
        scroll: 0,
        auto_follow: true,
        permission: None,
        elicitation: None,
        current_goal: None,
        has_unread_done: false,
        last_activity_at: Instant::now(),
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    app.parallel_sessions.insert(slot_key.clone(), slot);
    (wid, slot_key, bid, rx)
}

fn ready_and_finish_worker(
    app: &mut App,
    bid: u64,
    rx: &mut mpsc::UnboundedReceiver<AcpCommand>,
    sid: &str,
    reply_text: &str,
) {
    app.handle_worker_acp_event(
        bid,
        AcpEvent::SessionReady {
            session_id: sid.into(),
            config_options: Vec::new(),
            modes: Vec::new(),
            current_mode: None,
            current_model_name: Some("Gemini".into()),
            tier: None,
            is_load: false,
        },
    );
    let mut prompt_id = 1;
    while let Ok(cmd) = rx.try_recv() {
        if let AcpCommand::Prompt { prompt_id: pid, .. } = cmd {
            prompt_id = pid;
        }
    }
    app.handle_worker_acp_event(
        bid,
        AcpEvent::Update {
            session_id: sid.into(),
            update: SessionUpdate::AgentMessageChunk(reply_text.into()),
        },
    );
    app.handle_worker_acp_event(
        bid,
        AcpEvent::PromptFinished {
            prompt_id,
            stop_reason: "end_turn".into(),
            usage: None,
        },
    );
}

/// 【子任务】【忙碌回报】父回合还在执行时，前后台会话均应立即收到一次内部回报。
#[test]
fn worker_reply_reaches_busy_parent_before_turn_end() {
    for parked in [false, true] {
        let (tx, mut parent) = mpsc::unbounded_channel();
        let mut app = App::new(
            Some(BackendHandle::dummy_for_test(tx)),
            "/repo".into(),
            None,
            true,
            false,
        );
        app.primary_host.is_builtin = true;
        app.connecting = false;
        app.busy = true;
        app.transcript.session_id = Some("parent".into());
        let root = std::env::temp_dir().join(format!("sai-reply-{}", rand::random::<u64>()));
        app.workers.runs_root = root.clone();
        if parked {
            app.park_foreground_session(true);
            app.transcript.session_id = Some("other".into());
        }
        let group = parked.then_some("review");
        let (_, _, bid, mut rx) = inject_worker(
            &mut app,
            "child",
            "parent",
            group,
            WorkerPermissionPolicy::Readonly,
            None,
            None,
            Some("检查结果"),
        );
        let (_, _, peer, mut peer_rx) = inject_worker(
            &mut app,
            "peer",
            "parent",
            group,
            WorkerPermissionPolicy::Readonly,
            None,
            None,
            Some("独立检查"),
        );
        ready_and_finish_worker(&mut app, bid, &mut rx, "child-session", "第一条回报");
        let cmd = parent
            .try_recv()
            .expect("父会话仍在运行，子任务回报应在回合结束前发往内核");
        assert!(
            matches!(cmd, AcpCommand::Prompt { prompt_id: 0, session_id, text, .. }
            if session_id == "parent" && text.contains("第一条回报"))
        );
        assert!(app.queued_messages.is_empty() && parent.try_recv().is_err());
        if parked {
            assert!(app.parallel_sessions["parent"].queued_messages.is_empty());
        }
        ready_and_finish_worker(&mut app, peer, &mut peer_rx, "peer-session", "第二条回报");
        assert!(
            matches!(parent.try_recv(), Ok(AcpCommand::Prompt { prompt_id: 0, session_id, text, .. })
            if session_id == "parent" && text.contains("第二条回报") && !text.contains("第一条回报"))
        );
        assert!(parent.try_recv().is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn grouped_fan_in_coalesces_callbacks_into_single_boss_wake() {
    let (primary_tx, mut primary_rx) = mpsc::unbounded_channel::<AcpCommand>();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(primary_tx)),
        "/repo".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("boss-s1".into());
    let temp_runs = std::env::temp_dir().join(format!(
        "agy_tui_group_test_{}_{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    app.workers.runs_root = temp_runs.clone();

    let (_, _, bid1, mut rx1) = inject_worker(
        &mut app,
        "architect",
        "boss-s1",
        Some("review-1"),
        WorkerPermissionPolicy::Readonly,
        None,
        None,
        Some("分析架构"),
    );
    let (_, _, bid2, mut rx2) = inject_worker(
        &mut app,
        "qa",
        "boss-s1",
        Some("review-1"),
        WorkerPermissionPolicy::Readonly,
        None,
        None,
        Some("排查风险"),
    );

    // 1. 第一个 Worker 完成：同组尚有 Worker 运行中，不应提前唤醒 Boss
    ready_and_finish_worker(&mut app, bid1, &mut rx1, "ws-1", "架构建议：事件状态机");
    assert!(
        primary_rx.try_recv().is_err(),
        "第一个同组 Worker 完成时应暂缓唤醒 Boss"
    );

    // 2. 第二个 Worker 完成：整组收齐，合并为单条 `[Worker 汇总]` 唤醒 Boss 一次
    ready_and_finish_worker(&mut app, bid2, &mut rx2, "ws-2", "安全建议：目录白名单");
    let mut prompt_texts = Vec::new();
    while let Ok(cmd) = primary_rx.try_recv() {
        if let AcpCommand::Prompt { text, .. } = cmd {
            prompt_texts.push(text);
        }
    }
    assert_eq!(
        prompt_texts.len(),
        1,
        "同组两个 Worker 只能触发一次合批回调"
    );
    assert!(prompt_texts[0].contains("[Worker 汇总] count=2 group=review-1"));
    assert!(prompt_texts[0].contains("架构建议：事件状态机"));
    assert!(prompt_texts[0].contains("安全建议：目录白名单"));

    let _ = std::fs::remove_dir_all(&temp_runs);
}

#[test]
fn worker_wait_barrier_and_status_last_deduplicate_async_callbacks() {
    let (primary_tx, mut primary_rx) = mpsc::unbounded_channel::<AcpCommand>();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(primary_tx)),
        "/repo".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("boss-s2".into());
    let temp_runs = std::env::temp_dir().join(format!(
        "agy_tui_wait_test_{}_{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    app.workers.runs_root = temp_runs.clone();

    let (wid1, _, bid1, mut rx1) = inject_worker(
        &mut app,
        "w-a",
        "boss-s2",
        Some("g-wait"),
        WorkerPermissionPolicy::Readonly,
        None,
        None,
        Some("任务 A"),
    );
    let (wid2, _, bid2, mut rx2) = inject_worker(
        &mut app,
        "w-b",
        "boss-s2",
        Some("g-wait"),
        WorkerPermissionPolicy::Readonly,
        None,
        None,
        Some("任务 B"),
    );

    // 1. 发起 `worker wait --group g-wait` 屏障等待
    let (wait_tx, mut wait_rx) = oneshot::channel();
    app.handle_worker_control_call(WorkerControlCall {
        guard: None,
        request: WorkerRpcRequest::Wait {
            targets: Vec::new(),
            group: Some("g-wait".into()),
            timeout_secs: Some(60),
        },
        reply: wait_tx,
    });
    assert!(wait_rx.try_recv().is_err());

    // 2. 两个 Worker 依次完成后，屏障立即返回全部结果，且绝不向 Boss 重复推送异步回调
    ready_and_finish_worker(&mut app, bid1, &mut rx1, "ws-a", "结果 A");
    assert!(wait_rx.try_recv().is_err());
    ready_and_finish_worker(&mut app, bid2, &mut rx2, "ws-b", "结果 B");

    let resp = wait_rx.try_recv().expect("屏障应在全员完成时唤醒");
    match resp {
        WorkerRpcResponse::Ok { workers, .. } => {
            assert_eq!(workers.len(), 2);
            assert!(
                workers
                    .iter()
                    .any(|w| w.worker_id == wid1 && w.last_reply.as_deref() == Some("结果 A"))
            );
            assert!(
                workers
                    .iter()
                    .any(|w| w.worker_id == wid2 && w.last_reply.as_deref() == Some("结果 B"))
            );
        }
        WorkerRpcResponse::Err { message } => panic!("unexpected err: {message}"),
        WorkerRpcResponse::Sessions { .. } => panic!("unexpected sessions response"),
    }
    assert!(
        primary_rx.try_recv().is_err(),
        "已被 worker wait 消费的结果不应再次推送异步回调"
    );

    // 3. 验证 `status --last` 已读去重：对合批缓冲中的未投递回执调用 `status --last` 后不再唤醒 Boss
    let (wid3, _, bid3, mut rx3) = inject_worker(
        &mut app,
        "w-c",
        "boss-s2",
        Some("g-dedup"),
        WorkerPermissionPolicy::Readonly,
        None,
        None,
        Some("任务 C"),
    );
    let (_, _, bid4, mut rx4) = inject_worker(
        &mut app,
        "w-d",
        "boss-s2",
        Some("g-dedup"),
        WorkerPermissionPolicy::Readonly,
        None,
        None,
        Some("任务 D"),
    );
    ready_and_finish_worker(&mut app, bid3, &mut rx3, "ws-c", "结果 C");
    let (st_tx, mut st_rx) = oneshot::channel();
    app.handle_worker_control_call(WorkerControlCall {
        guard: None,
        request: WorkerRpcRequest::Status {
            target: wid3,
            include_last: true,
        },
        reply: st_tx,
    });
    assert!(matches!(st_rx.try_recv(), Ok(WorkerRpcResponse::Ok { .. })));

    ready_and_finish_worker(&mut app, bid4, &mut rx4, "ws-d", "结果 D");
    let mut delivered = Vec::new();
    while let Ok(cmd) = primary_rx.try_recv() {
        if let AcpCommand::Prompt { text, .. } = cmd {
            delivered.push(text);
        }
    }
    assert_eq!(delivered.len(), 1);
    assert!(delivered[0].contains("结果 D"));
    assert!(
        !delivered[0].contains("结果 C"),
        "已通过 status --last 消费的 w-c 不应重复出现在异步回调中"
    );

    let _ = std::fs::remove_dir_all(&temp_runs);
}

#[test]
fn readonly_scope_timeout_and_artifact_externalization_work_end_to_end() {
    let (primary_tx, mut primary_rx) = mpsc::unbounded_channel::<AcpCommand>();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(primary_tx)),
        "/repo".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("boss-s3".into());
    let temp_runs = std::env::temp_dir().join(format!(
        "agy_tui_policy_test_{}_{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    app.workers.runs_root = temp_runs.clone();

    // 1. 验证 readonly 策略与 --scope 越界写拦截
    let (_, slot_key, bid, mut rx) = inject_worker(
        &mut app,
        "guard",
        "boss-s3",
        None,
        WorkerPermissionPolicy::Readonly,
        Some("/repo/src"),
        None,
        Some("检查权限"),
    );
    app.handle_worker_acp_event(
        bid,
        AcpEvent::PermissionRequested(PermissionRequest {
            rpc_id: json!(11),
            session_id: "ws-g".into(),
            tool_call_id: "tc-read".into(),
            title: "read_file src/main.rs".into(),
            kind: "read".into(),
            raw_input: Some(json!({ "path": "src/main.rs" })),
            options: vec![PermissionOption {
                option_id: "allow_once".into(),
                name: "Allow".into(),
                kind: "allow_once".into(),
            }],
            audit_escalation: None,
        }),
    );
    assert!(matches!(
        rx.try_recv(),
        Ok(AcpCommand::AnswerPermission {
            option_id: Some(ref id),
            ..
        }) if id == "allow_once"
    ));

    app.handle_worker_acp_event(
        bid,
        AcpEvent::PermissionRequested(PermissionRequest {
            rpc_id: json!(12),
            session_id: "ws-g".into(),
            tool_call_id: "tc-write-out".into(),
            title: "write_file".into(),
            kind: "write".into(),
            raw_input: Some(json!({ "path": "/etc/hosts" })),
            options: vec![PermissionOption {
                option_id: "allow_once".into(),
                name: "Allow".into(),
                kind: "allow_once".into(),
            }],
            audit_escalation: None,
        }),
    );
    assert!(matches!(
        rx.try_recv(),
        Ok(AcpCommand::AnswerPermission {
            option_id: None,
            ..
        })
    ));

    // 2. 验证超长正文自动落盘为 Artifact 并向 Boss 投递折叠摘要
    let long_reply = "详细分析报告正文。".repeat(300);
    ready_and_finish_worker(&mut app, bid, &mut rx, "ws-g", &long_reply);
    let boss_msg = match primary_rx.try_recv() {
        Ok(AcpCommand::Prompt { text, .. }) => text,
        other => panic!("expected boss prompt, got {other:?}"),
    };
    assert!(boss_msg.contains("artifact="));
    assert!(boss_msg.contains("完整产物:"));
    let summary = app.worker_summary_for_key(&slot_key, false).unwrap();
    let art_path = summary.artifact_path.expect("应持久化 Artifact 路径");
    assert_eq!(std::fs::read_to_string(&art_path).unwrap(), long_reply);

    // 3. 验证硬超时熔断（--timeout）自动发送 Cancel 并标记 exit_reason=timeout
    let (_, to_key, to_bid, mut to_rx) = inject_worker(
        &mut app,
        "slow-worker",
        "boss-s3",
        None,
        WorkerPermissionPolicy::Ask,
        None,
        Some(1),
        Some("慢任务"),
    );
    app.handle_worker_acp_event(
        to_bid,
        AcpEvent::SessionReady {
            session_id: "ws-slow".into(),
            config_options: Vec::new(),
            modes: Vec::new(),
            current_mode: None,
            current_model_name: None,
            tier: None,
            is_load: false,
        },
    );
    while to_rx.try_recv().is_ok() {}
    if let Some(slot) = app.parallel_sessions.get_mut(&to_key)
        && let Some(w) = &mut slot.worker
    {
        w.turn_started_at = Some(Instant::now() - Duration::from_secs(5));
    }
    assert!(app.tick_timers());
    let mut saw_cancel = false;
    while let Ok(cmd) = to_rx.try_recv() {
        if matches!(cmd, AcpCommand::Cancel { .. }) {
            saw_cancel = true;
        }
    }
    assert!(saw_cancel, "硬超时必须触发 AcpCommand::Cancel");
    let to_summary = app.worker_summary_for_key(&to_key, false).unwrap();
    assert_eq!(to_summary.exit_reason.as_deref(), Some("timeout"));

    // 4. 验证 backends 能力自省接口
    let (cap_tx, mut cap_rx) = oneshot::channel();
    app.handle_worker_control_call(WorkerControlCall {
        guard: None,
        request: WorkerRpcRequest::Backends,
        reply: cap_tx,
    });
    match cap_rx.try_recv().unwrap() {
        WorkerRpcResponse::Ok {
            capabilities: Some(cap),
            ..
        } => {
            assert!(cap.backends.iter().any(|b| b.alias == "agy"));
            assert!(cap.roles.iter().any(|r| r.name == "researcher"));
            assert!(cap.roles.iter().any(|r| r.name == "coder"));
        }
        other => panic!("expected capabilities snapshot, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&temp_runs);
}

#[test]
fn sidebar_pins_blocked_and_errored_workers_and_supports_alt_hotkeys() {
    theme::init(ThemePreset::CatppuccinMocha, true);
    let (primary_tx, _primary_rx) = mpsc::unbounded_channel::<AcpCommand>();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(primary_tx)),
        "/repo".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("boss-ux".into());

    let (_, run_key, run_bid, _rx1) = inject_worker(
        &mut app,
        "runner",
        "boss-ux",
        None,
        WorkerPermissionPolicy::Ask,
        None,
        None,
        Some("运行中"),
    );
    let (_, err_key, _err_bid, _rx2) = inject_worker(
        &mut app,
        "broken",
        "boss-ux",
        None,
        WorkerPermissionPolicy::Ask,
        None,
        None,
        None,
    );
    let (_, wait_key, wait_bid, _rx3) = inject_worker(
        &mut app,
        "needs-ok",
        "boss-ux",
        None,
        WorkerPermissionPolicy::Ask,
        None,
        None,
        Some("待审批"),
    );

    // 标记 broken 为报错态，needs-ok 为待审批态，runner 为运行中带动作心跳
    if let Some(slot) = app.parallel_sessions.get_mut(&err_key) {
        slot.connecting = false;
        if let Some(w) = &mut slot.worker {
            w.last_error = Some("模拟错误".into());
            w.exit_reason = Some("error".into());
        }
    }
    app.handle_worker_acp_event(
        run_bid,
        AcpEvent::Update {
            session_id: "ws-run".into(),
            update: SessionUpdate::ToolCall {
                call_id: "c1".into(),
                name: "grep".into(),
                title: "检索依赖图".into(),
                kind: "search".into(),
                status: "running".into(),
                raw_input: None,
                output: None,
                diffs: Vec::new(),
                images: Vec::new(),
            },
        },
    );
    app.handle_worker_acp_event(
        wait_bid,
        AcpEvent::PermissionRequested(PermissionRequest {
            rpc_id: json!(99),
            session_id: "ws-wait".into(),
            tool_call_id: "tc-w".into(),
            title: "run cargo test".into(),
            kind: "execute".into(),
            raw_input: None,
            options: vec![],
            audit_escalation: None,
        }),
    );

    let ordered = app.build_sidebar_workers();
    assert_eq!(ordered.len(), 3);
    assert_eq!(ordered[0].slot_key, wait_key, "待审 Worker 必须置顶第 1 位");
    assert_eq!(ordered[1].slot_key, err_key, "报错 Worker 必须排在第 2 位");
    assert_eq!(ordered[2].slot_key, run_key, "运行中 Worker 排在第 3 位");
    assert_eq!(ordered[2].current_action.as_deref(), Some("检索依赖图"));

    // 渲染侧边栏验证顶部总览锚点与热键提示
    let backend = TestBackend::new(120, 32);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let buf = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..32 {
        for x in 0..120 {
            text.push_str(buf[(x, y)].symbol());
        }
        text.push('\n');
    }
    assert!(text.contains("Workers"));
    assert!(text.contains("1审"));
    assert!(text.contains("1错"));
    assert!(text.contains("Alt+1..9"));

    // 按 Alt+1 一键切入置顶的待审 Worker
    app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::ALT));
    assert_eq!(
        app.active_worker.as_ref().map(|w| w.name.as_str()),
        Some("needs-ok")
    );
}

/// 【Worker 编排】【验证命令】发送命令保留多行消息原文，目标以外的会话不接收指令
#[test]
fn worker_send_command_only_targets_selected_worker() {
    let (tx, mut parent) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/repo".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("parent".into());
    let (wid, key, _, _) = inject_worker(
        &mut app,
        "tester",
        "parent",
        None,
        WorkerPermissionPolicy::Readonly,
        None,
        None,
        None,
    );
    let prompt = "分析 \"路径 A\"\n  追加检查";
    app.submit_text(format!("/worker send {wid} {prompt}"));
    let queue = &app.parallel_sessions[&key].queued_messages;
    assert_eq!(queue.len(), 1);
    assert_eq!(queue.front().unwrap().text, prompt);
    assert!(parent.try_recv().is_err());
    assert!(app.queued_messages.is_empty());
}
