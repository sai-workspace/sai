//! 【微信接入】【Jev 超时/降级审计转发与后台/Worker 远程审批测试】验证：
//! 1. Jev 审计超时回退权限卡在微信启用时附带 `[Jev审计超时 · 权限确认]` 与原因推送，未启用时零外发；
//! 2. 后台并行会话触发超时审计权限请求时同步推送微信（含来源标签与 `WaitingPermission` 状态）并支持微信回复回写；
//! 3. 后台 Worker 触发需人工确认的权限请求时推送微信并精准回写至该 Worker 专属后端；
//! 4. TUI 权限抽屉顶栏与详情首行正确渲染 Jev 超时归因说明。

use std::collections::{HashSet, VecDeque};
use std::time::Instant;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

use super::{App, SessionSlot, WorkerMeta};
use crate::acp::{
    AcpCommand, AcpEvent, AuditEscalation, AuditEscalationKind, PermissionOption, PermissionRequest,
};
use crate::backend::BackendHandle;
use crate::background::BackgroundTracker;
use crate::input::InputEditor;
use crate::theme::{self, ThemePreset};
use crate::transcript::Transcript;
use crate::wechat::ipc::{ClientToBroker, InstanceActivity, OutboundKind};
use crate::wechat::{WechatBridgeHandle, WechatEvent};
use crate::worker::WorkerPermissionPolicy;

fn drain_broker_cmds(rx: &mut mpsc::UnboundedReceiver<ClientToBroker>) -> Vec<ClientToBroker> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        out.push(cmd);
    }
    out
}

fn sample_options() -> Vec<PermissionOption> {
    vec![
        PermissionOption {
            option_id: "allow_once".into(),
            name: "本次允许".into(),
            kind: "allow_once".into(),
        },
        PermissionOption {
            option_id: "reject_once".into(),
            name: "拒绝".into(),
            kind: "reject_once".into(),
        },
    ]
}

fn make_bg_slot(
    app: &App,
    session_id: &str,
    backend_id: u64,
    title: &str,
    worker: Option<WorkerMeta>,
) -> SessionSlot {
    let mut transcript = Transcript::new();
    transcript.session_id = Some(session_id.into());
    transcript.title = Some(title.into());
    SessionSlot {
        session_id: session_id.into(),
        backend_id,
        worker,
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
        fallback_model_name: "TestModel".into(),
        background: BackgroundTracker::default(),
        subagents: app.subagents.fresh_with_same_root(),
        todo_call_ids: HashSet::new(),
        todo_bar_expanded: true,
        busy: true,
        queued_messages: VecDeque::new(),
        in_flight_prompts: Vec::new(),
        async_turn_last_event: None,
        async_turn_saw_usage: false,
        connecting: false,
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

#[test]
fn foreground_timeout_audit_forwards_to_wechat_only_when_enabled_and_renders_tui_drawer() {
    theme::init(ThemePreset::MiyuNight, true);
    let (acp_tx, _acp_rx) = mpsc::unbounded_channel();
    let (broker_tx, mut broker_rx) = mpsc::unbounded_channel();

    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(acp_tx)),
        "/repo".into(),
        None,
        false,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-fg".into());
    app.wechat.bridge = Some(WechatBridgeHandle::dummy_for_test(broker_tx));

    let timeout_req = PermissionRequest {
        rpc_id: json!("perm_timeout_1"),
        session_id: "sess-fg".into(),
        tool_call_id: "tc-1".into(),
        title: "bash: cargo test --release".into(),
        kind: "execute".into(),
        raw_input: Some(json!({ "command": "cargo test --release" })),
        options: sample_options(),
        audit_escalation: Some(AuditEscalation {
            kind: AuditEscalationKind::Timeout,
            summary: "Jev 审计超时（超过 10s），已安全降级转人工确认".into(),
        }),
    };

    // 1. 微信渠道未启用时绝不向 Broker 外发任何权限卡
    app.wechat.enabled = false;
    app.handle_acp_event(AcpEvent::PermissionRequested(timeout_req.clone()));
    assert!(
        drain_broker_cmds(&mut broker_rx).is_empty(),
        "微信未启用时不得外发超时审计卡片"
    );

    // 2. TUI 权限抽屉应展示顶栏 Jev审计超时 标签与详情首行审计归因
    let mut terminal = Terminal::new(TestBackend::new(96, 24)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let buf = terminal.backend().buffer();
    let screen: String = (0..24)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0u16;
            while x < 96 {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                x = x.saturating_add(sym.width().max(1) as u16);
            }
            row
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        screen.contains("Jev审计超时"),
        "TUI 抽屉顶栏应显示 Jev审计超时:\n{screen}"
    );
    assert!(
        screen.contains("超过 10s"),
        "TUI 抽屉详情首行应显示超时原因:\n{screen}"
    );

    // 3. 微信渠道启用时应转发含 [Jev审计超时 · 权限确认] 与审计说明的权限卡
    app.permission = None;
    app.wechat.enabled = true;
    app.handle_acp_event(AcpEvent::PermissionRequested(timeout_req));
    let cmds = drain_broker_cmds(&mut broker_rx);
    let card = cmds
        .iter()
        .find_map(|c| match c {
            ClientToBroker::SendOutbound {
                kind: OutboundKind::PermissionCard,
                text,
            } => Some(text.as_str()),
            _ => None,
        })
        .expect("启用微信时必须转发超时审计权限卡");
    assert!(card.contains("[Jev审计超时 · 权限确认]"));
    assert!(card.contains("审计: Jev 审计超时（超过 10s）"));
    assert!(card.contains("cargo test --release"));
}

#[test]
fn background_session_timeout_audit_forwards_to_wechat_and_routes_reply_back() {
    let (acp_tx, mut acp_rx) = mpsc::unbounded_channel();
    let (broker_tx, mut broker_rx) = mpsc::unbounded_channel();

    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(acp_tx)),
        "/repo".into(),
        None,
        false,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-fg".into());
    app.wechat.enabled = true;
    app.wechat.bridge = Some(WechatBridgeHandle::dummy_for_test(broker_tx));

    let bg_slot = make_bg_slot(&app, "sess-bg", 0, "修复构建任务", None);
    app.parallel_sessions.insert("sess-bg".into(), bg_slot);

    // 1. 后台并行会话收到 Jev 审计超时降级权限请求 -> 转发微信并同步 WaitingPermission 状态
    app.handle_acp_event(AcpEvent::PermissionRequested(PermissionRequest {
        rpc_id: json!("perm_bg_timeout"),
        session_id: "sess-bg".into(),
        tool_call_id: "tc-bg".into(),
        title: "write: Cargo.toml".into(),
        kind: "write".into(),
        raw_input: Some(json!({ "path": "Cargo.toml" })),
        options: sample_options(),
        audit_escalation: Some(AuditEscalation {
            kind: AuditEscalationKind::Timeout,
            summary: "Jev 审计超时（超过 10s），已安全降级转人工确认".into(),
        }),
    }));

    assert!(app.permission.is_none(), "前台不得被后台权限劫持");
    let cmds = drain_broker_cmds(&mut broker_rx);
    assert!(cmds.iter().any(|c| matches!(
        c,
        ClientToBroker::UpdateState {
            activity: InstanceActivity::WaitingPermission,
            ..
        }
    )));
    let card = cmds
        .iter()
        .find_map(|c| match c {
            ClientToBroker::SendOutbound {
                kind: OutboundKind::PermissionCard,
                text,
            } => Some(text.as_str()),
            _ => None,
        })
        .expect("后台会话超时审计必须转发到微信");
    assert!(card.contains("[Jev审计超时 · 权限确认]"));
    assert!(card.contains("来源: 后台会话「修复构建任务」"));

    // 2. 用户在微信端回复 "y" -> 精准回写后台会话的 rpc_id 并向微信反馈已提交
    app.handle_wechat_event(WechatEvent::Inbound {
        from_user_id: "wx-u1".into(),
        context_token: Some("ctx-1".into()),
        text: "y".into(),
        images: Vec::new(),
    });
    match acp_rx.try_recv().expect("must send AnswerPermission") {
        AcpCommand::AnswerPermission { rpc_id, option_id } => {
            assert_eq!(rpc_id, json!("perm_bg_timeout"));
            assert_eq!(option_id.as_deref(), Some("allow_once"));
        }
        other => panic!("expected AnswerPermission, got {other:?}"),
    }
    assert!(app.parallel_sessions["sess-bg"].permission.is_none());
    let after_cmds = drain_broker_cmds(&mut broker_rx);
    assert!(after_cmds.iter().any(|c| matches!(
        c,
        ClientToBroker::SendDirect { text, .. }
            if text.contains("修复构建任务") && text.contains("本次允许")
    )));
    assert!(after_cmds.iter().any(|c| matches!(
        c,
        ClientToBroker::UpdateState {
            activity: InstanceActivity::Idle,
            ..
        }
    )));
}

#[test]
fn background_worker_audit_escalation_forwards_to_wechat_and_answers_worker_backend() {
    let (main_tx, _main_rx) = mpsc::unbounded_channel();
    let (worker_tx, mut worker_rx) = mpsc::unbounded_channel();
    let (broker_tx, mut broker_rx) = mpsc::unbounded_channel();

    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(main_tx)),
        "/repo".into(),
        None,
        false,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-main".into());
    app.wechat.enabled = true;
    app.wechat.bridge = Some(WechatBridgeHandle::dummy_for_test(broker_tx));

    let slot_key = "worker:w-audit".to_string();
    let worker_bid = app
        .workers
        .register_test_backend(BackendHandle::dummy_for_test(worker_tx), slot_key.clone());
    let meta = WorkerMeta {
        worker_id: "w-audit".into(),
        slot_key: slot_key.clone(),
        name: "reviewer".into(),
        parent_session_id: "sess-main".into(),
        acp_label: "sai".into(),
        acp_cmd: "sai".into(),
        role: None,
        group: None,
        scope: None,
        requested_model: None,
        requested_effort: None,
        requested_mode: None,
        permission_policy: WorkerPermissionPolicy::Ask,
        timeout_secs: None,
        oneshot: false,
        depth: 1,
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
    let worker_slot = make_bg_slot(&app, "sess-worker", worker_bid, "reviewer", Some(meta));
    app.parallel_sessions.insert(slot_key.clone(), worker_slot);

    // 1. 后台 Worker 收到 Jev 审计弃权权限请求 -> 转发微信并附带 Worker 来源标签
    app.handle_worker_acp_event(
        worker_bid,
        AcpEvent::PermissionRequested(PermissionRequest {
            rpc_id: json!("perm_worker_1"),
            session_id: "sess-worker".into(),
            tool_call_id: "tc-w1".into(),
            title: "bash: git push".into(),
            kind: "execute".into(),
            raw_input: Some(json!({ "command": "git push" })),
            options: sample_options(),
            audit_escalation: Some(AuditEscalation {
                kind: AuditEscalationKind::Abstain,
                summary: "Jev 审计弃权（p=0.55, confidence=0.52），需人工确认".into(),
            }),
        }),
    );

    let cmds = drain_broker_cmds(&mut broker_rx);
    let card = cmds
        .iter()
        .find_map(|c| match c {
            ClientToBroker::SendOutbound {
                kind: OutboundKind::PermissionCard,
                text,
            } => Some(text.as_str()),
            _ => None,
        })
        .expect("后台 Worker 权限请求必须转发微信");
    assert!(card.contains("[Jev审计降级 · 权限确认]"));
    assert!(card.contains("来源: Worker [reviewer]"));
    assert!(card.contains("Jev 审计弃权"));

    // 2. 用户在微信端回复 "2"（拒绝） -> 精准投递给 Worker 后端句柄
    app.handle_wechat_event(WechatEvent::Inbound {
        from_user_id: "wx-u1".into(),
        context_token: Some("ctx-w".into()),
        text: "2".into(),
        images: Vec::new(),
    });
    match worker_rx.try_recv().expect("must route to worker backend") {
        AcpCommand::AnswerPermission { rpc_id, option_id } => {
            assert_eq!(rpc_id, json!("perm_worker_1"));
            assert_eq!(option_id.as_deref(), Some("reject_once"));
        }
        other => panic!("expected worker AnswerPermission, got {other:?}"),
    }
    assert!(app.parallel_sessions[&slot_key].permission.is_none());
}
