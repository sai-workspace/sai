//! 【微信接入】【移动端只读观测指令回归测试】验证 `/now`、增强版 `/status` 与 `/todo`、
//! `/tail`、`/diff`、`/bg`、`/pending`、`/goal` 的解析、渲染、只读无副作用行为与透传边界。

use std::collections::{HashSet, VecDeque};
use std::time::Instant;

use serde_json::json;
use tokio::sync::mpsc;

use super::{App, GoalViewState, SessionSlot, WorkerMeta};
use crate::acp::{
    AcpCommand, AcpEvent, AuditEscalation, AuditEscalationKind, ElicitationField,
    ElicitationFieldKind, ElicitationRequest, PermissionOption, PermissionRequest, PlanItem,
    SessionUpdate, ThreadGoal, ThreadGoalStatus, ToolDiff,
};
use crate::backend::BackendHandle;
use crate::background::BackgroundTracker;
use crate::input::InputEditor;
use crate::transcript::Transcript;
use crate::wechat::commands::{WechatCommand, is_readonly_command, parse_wechat_command};
use crate::wechat::ipc::ClientToBroker;
use crate::wechat::{WechatBridgeHandle, WechatEvent};
use crate::worker::WorkerPermissionPolicy;

fn drain_direct_texts(rx: &mut mpsc::UnboundedReceiver<ClientToBroker>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let ClientToBroker::SendDirect { text, .. } = cmd {
            out.push(text);
        }
    }
    out
}

fn send_wx(app: &mut App, text: &str) {
    app.handle_wechat_event(WechatEvent::Inbound {
        from_user_id: "wx-u1".into(),
        context_token: Some("ctx-1".into()),
        text: text.into(),
        images: Vec::new(),
    });
}

fn make_app() -> (
    App,
    mpsc::UnboundedReceiver<AcpCommand>,
    mpsc::UnboundedReceiver<ClientToBroker>,
) {
    let (acp_tx, acp_rx) = mpsc::unbounded_channel();
    let (broker_tx, broker_rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(acp_tx)),
        "/repo/sai-agent".into(),
        None,
        false,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-insights".into());
    app.transcript.title = Some("微信体验优化".into());
    app.transcript.context_used = 42_000;
    app.transcript.context_window = 200_000;
    app.wechat.enabled = true;
    app.wechat.bridge = Some(WechatBridgeHandle::dummy_for_test(broker_tx));
    (app, acp_rx, broker_rx)
}

fn sample_permission(title: &str, timeout: bool) -> PermissionRequest {
    PermissionRequest {
        rpc_id: json!(88),
        session_id: "sess-insights".into(),
        tool_call_id: "tc-perm".into(),
        title: title.into(),
        kind: "execute".into(),
        raw_input: Some(json!({ "command": "cargo test --release" })),
        options: vec![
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
        ],
        audit_escalation: timeout.then(|| AuditEscalation {
            kind: AuditEscalationKind::Timeout,
            summary: "Jev 权限审计超时（超过 15000ms），已转人工确认".into(),
        }),
    }
}

fn sample_goal() -> ThreadGoal {
    ThreadGoal {
        goal_id: "g-1".into(),
        objective: "完成微信移动端观测指令与回归测试".into(),
        status: ThreadGoalStatus::Active,
        token_budget: Some(500_000),
        tokens_used: 120_000,
        time_used_seconds: 185,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_185,
        wake_at: None,
        wake_reason: None,
        continuation: Default::default(),
    }
}

#[test]
fn parses_new_readonly_commands_and_preserves_goal_subcommand_passthrough() {
    assert_eq!(parse_wechat_command("/now"), Some(WechatCommand::Now));
    assert_eq!(parse_wechat_command("/最新"), Some(WechatCommand::Now));
    assert_eq!(parse_wechat_command("/概览"), Some(WechatCommand::Now));
    assert_eq!(parse_wechat_command("/todos"), Some(WechatCommand::Todo));
    assert_eq!(parse_wechat_command("/tail"), Some(WechatCommand::Tail(8)));
    assert_eq!(
        parse_wechat_command("/tail 3"),
        Some(WechatCommand::Tail(3))
    );
    assert_eq!(
        parse_wechat_command("/末尾 99"),
        Some(WechatCommand::Tail(20))
    );
    assert_eq!(parse_wechat_command("/进度"), Some(WechatCommand::Tail(8)));
    assert_eq!(
        parse_wechat_command("/diff"),
        Some(WechatCommand::Diff(String::new()))
    );
    assert_eq!(
        parse_wechat_command("/改动 src/main.rs"),
        Some(WechatCommand::Diff("src/main.rs".into()))
    );
    assert_eq!(parse_wechat_command("/bg"), Some(WechatCommand::Bg));
    assert_eq!(parse_wechat_command("/workers"), Some(WechatCommand::Bg));
    assert_eq!(parse_wechat_command("/后台"), Some(WechatCommand::Bg));
    assert_eq!(
        parse_wechat_command("/pending"),
        Some(WechatCommand::Pending)
    );
    assert_eq!(parse_wechat_command("/审批"), Some(WechatCommand::Pending));
    assert_eq!(
        parse_wechat_command("/goal"),
        Some(WechatCommand::GoalStatus)
    );
    assert_eq!(
        parse_wechat_command("/目标"),
        Some(WechatCommand::GoalStatus)
    );

    // 带参 `/goal` 必须透传，不得被只读状态卡拦截
    assert_eq!(parse_wechat_command("/goal pause"), None);
    assert_eq!(
        parse_wechat_command("/goal 修复全部测试 --budget 200k"),
        None
    );

    for cmd in [
        WechatCommand::Now,
        WechatCommand::Tail(8),
        WechatCommand::Diff(String::new()),
        WechatCommand::Bg,
        WechatCommand::Pending,
        WechatCommand::GoalStatus,
    ] {
        assert!(is_readonly_command(&cmd), "{cmd:?} 应为只读安全指令");
    }
}

#[test]
fn now_status_todo_and_tail_render_live_progress_and_digest() {
    let (mut app, _acp_rx, mut broker_rx) = make_app();
    app.busy = true;
    app.current_goal = Some(GoalViewState::new(sample_goal()));
    app.transcript.latest_plan = vec![
        PlanItem {
            content: "扩展微信指令解析".into(),
            status: "completed".into(),
        },
        PlanItem {
            content: "实现移动端只读卡片".into(),
            status: "in_progress".into(),
        },
        PlanItem {
            content: "补齐回归测试".into(),
            status: "pending".into(),
        },
    ];
    app.transcript
        .push_user("帮我优化微信体验".to_string(), Vec::new());
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-insights".into(),
        update: SessionUpdate::ToolCall {
            call_id: "t1".into(),
            name: "edit_file".into(),
            title: "Edit src/wechat/commands.rs".into(),
            kind: "edit".into(),
            status: "completed".into(),
            raw_input: None,
            output: None,
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-insights".into(),
        update: SessionUpdate::ToolCallUpdate {
            call_id: "t1".into(),
            name: None,
            title: None,
            kind: None,
            status: Some("completed".into()),
            raw_input: None,
            output: None,
            diffs: vec![ToolDiff {
                path: "src/wechat/commands.rs".into(),
                old_text: "old_line\n".into(),
                new_text: "new_line_1\nnew_line_2\n".into(),
            }],
            images: Vec::new(),
        },
    });
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-insights".into(),
        update: SessionUpdate::ToolCall {
            call_id: "t2".into(),
            name: "bash".into(),
            title: "Run cargo test".into(),
            kind: "execute".into(),
            status: "in_progress".into(),
            raw_input: None,
            output: None,
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-insights".into(),
        update: SessionUpdate::ToolCallUpdate {
            call_id: "t2".into(),
            name: None,
            title: None,
            kind: None,
            status: Some("in_progress".into()),
            raw_input: None,
            output: Some("running 120 tests...".into()),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-insights".into(),
        update: SessionUpdate::AgentMessageChunk("正在流式汇总测试结果".into()),
    });
    drain_direct_texts(&mut broker_rx);

    // 1. `/now` 单屏汇总状态、进行中工具、目标、Todo 与末尾动态
    send_wx(&mut app, "/now");
    let now_reply = drain_direct_texts(&mut broker_rx).pop().unwrap();
    assert!(now_reply.contains("[最新概览]"));
    assert!(now_reply.contains("进行中: 工具: Run cargo test"));
    assert!(now_reply.contains("目标[运行中]: 完成微信移动端观测指令与回归测试"));
    assert!(now_reply.contains("Todo (1/3):"));
    assert!(now_reply.contains("[~] 实现移动端只读卡片"));
    assert!(now_reply.contains("[助手·输出中] 正在流式汇总测试结果"));

    // 2. 增强版 `/status` 展示当前进度、目标与正在做的 Todo 步骤
    send_wx(&mut app, "/status");
    let status_reply = drain_direct_texts(&mut broker_rx).pop().unwrap();
    assert!(status_reply.contains("[会话状态]"));
    assert!(status_reply.contains("当前进度: 工具: Run cargo test"));
    assert!(status_reply.contains("长程目标: [运行中]"));
    assert!(status_reply.contains("任务清单: 1/3 · 正在做: 实现移动端只读卡片"));

    // 3. `/todos` 别名展示目标标题与完成百分比
    send_wx(&mut app, "/todos");
    let todo_reply = drain_direct_texts(&mut broker_rx).pop().unwrap();
    assert!(todo_reply.contains("[目标] 运行中"));
    assert!(todo_reply.contains("[任务清单] 进度 1/3 (33%)"));
    assert!(todo_reply.contains("2. [~] 实现移动端只读卡片"));

    // 4. `/tail 3` 展示末尾 3 条且包含文件改动统计与运行中输出尾部
    send_wx(&mut app, "/tail 3");
    let tail_reply = drain_direct_texts(&mut broker_rx).pop().unwrap();
    assert!(tail_reply.contains("[末尾动态] 最近 3 条 · 生成中"));
    assert!(tail_reply.contains("[工具·完成]"));
    assert!(tail_reply.contains("commands.rs"));
    assert!(tail_reply.contains("(1文件 +2/-1)"));
    assert!(tail_reply.contains("[工具·执行中] Run cargo test | running 120 tests..."));
    assert!(tail_reply.contains("[助手·输出中] 正在流式汇总测试结果"));
}

#[test]
fn diff_lists_all_files_and_filters_by_index_or_name() {
    let (mut app, _acp_rx, mut broker_rx) = make_app();
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-insights".into(),
        update: SessionUpdate::ToolCall {
            call_id: "d1".into(),
            name: "edit_file".into(),
            title: "Edit files".into(),
            kind: "edit".into(),
            status: "completed".into(),
            raw_input: None,
            output: None,
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-insights".into(),
        update: SessionUpdate::ToolCallUpdate {
            call_id: "d1".into(),
            name: None,
            title: None,
            kind: None,
            status: Some("completed".into()),
            raw_input: None,
            output: None,
            diffs: vec![
                ToolDiff {
                    path: "src/a.rs".into(),
                    old_text: "let x = 1;\n".into(),
                    new_text: "let x = 2;\nlet y = 3;\n".into(),
                },
                ToolDiff {
                    path: "src/b.rs".into(),
                    old_text: "old_a\nold_b\n".into(),
                    new_text: "new_a\n".into(),
                },
            ],
            images: Vec::new(),
        },
    });
    drain_direct_texts(&mut broker_rx);

    send_wx(&mut app, "/diff");
    let list_reply = drain_direct_texts(&mut broker_rx).pop().unwrap();
    assert!(list_reply.contains("[文件改动] 共 2 个文件"));
    assert!(list_reply.contains("1. src/a.rs (+2 / -1)"));
    assert!(list_reply.contains("2. src/b.rs (+1 / -2)"));
    assert!(list_reply.contains("合计: +3 / -3 行"));

    send_wx(&mut app, "/diff 1");
    let by_idx = drain_direct_texts(&mut broker_rx).pop().unwrap();
    assert!(by_idx.contains("[改动预览] src/a.rs (+2 / -1)"));
    assert!(by_idx.contains("- let x = 1;"));
    assert!(by_idx.contains("+ let y = 3;"));

    send_wx(&mut app, "/改动 b.rs");
    let by_name = drain_direct_texts(&mut broker_rx).pop().unwrap();
    assert!(by_name.contains("[改动预览] src/b.rs (+1 / -2)"));
    assert!(by_name.contains("- old_b"));
}

#[test]
fn bg_pending_and_goal_work_safely_without_mutating_active_approval() {
    let (mut app, mut acp_rx, mut broker_rx) = make_app();
    app.current_goal = Some(GoalViewState::new(sample_goal()));

    // 1. 注入一条已转入后台的 Shell 命令
    app.background.on_tool_event(
        "bg-shell-1",
        10,
        Some("run_command"),
        Some("cargo watch -x test"),
        Some("execute"),
        Some("in_progress"),
        Some(&json!({ "is_daemon": true })),
    );
    app.background.on_prompt_finished("end_turn");

    // 2. 注入一个待审批的后台 Worker 槽位，同时前台也存在 Jev 超时待审批权限
    let mut worker_transcript = Transcript::new();
    worker_transcript.session_id = Some("sess-worker-1".into());
    let worker_meta = WorkerMeta {
        worker_id: "w-1".into(),
        slot_key: "worker:w-1".into(),
        name: "reviewer".into(),
        parent_session_id: "sess-insights".into(),
        acp_label: "codex".into(),
        acp_cmd: "codex".into(),
        role: Some("audit".into()),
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
        tool_calls_count: 1,
        exit_reason: None,
        last_artifact_path: None,
        changed_files: Vec::new(),
        diff_stat: None,
        waiting_approval_since: Some(Instant::now()),
        approval_alerted: false,
        current_action: Some("检查 git diff".into()),
        last_reply: None,
        last_error: None,
        recent_human_messages: Vec::new(),
    };
    let mut bg_slot = SessionSlot {
        session_id: "sess-worker-1".into(),
        backend_id: 2,
        worker: Some(worker_meta),
        worktree: None,
        active_bot: None,
        cwd: "/repo/sai-agent".into(),
        transcript: worker_transcript.into(),
        editor: InputEditor::new(),
        shell: None,
        pending_images: Vec::new(),
        image_seq: 0,
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: "default".into(),
        fallback_model_name: "Codex".into(),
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
        permission: Some((sample_permission("git push origin main", false), 0)),
        elicitation: None,
        current_goal: None,
        has_unread_done: false,
        last_activity_at: Instant::now(),
        updated_at: String::new(),
    };
    bg_slot.has_unread_done = false;
    app.parallel_sessions
        .insert("sess-worker-1".into(), bg_slot);
    app.permission = Some((sample_permission("bash: cargo test --release", true), 0));
    drain_direct_texts(&mut broker_rx);

    // 3. 在待审批状态下执行 `/bg`、`/pending`、`/goal` 均应立即可用且不清除权限卡
    send_wx(&mut app, "/bg");
    let bg_reply = drain_direct_texts(&mut broker_rx).pop().unwrap();
    assert!(bg_reply.contains("[后台与并行任务]"));
    assert!(bg_reply.contains("cargo watch -x test"));
    assert!(bg_reply.contains("Worker [reviewer/audit] [待审批]"));
    assert!(bg_reply.contains("发送 /pending 重看待审批卡片"));

    send_wx(&mut app, "/pending");
    let pending_fg = drain_direct_texts(&mut broker_rx).pop().unwrap();
    assert!(pending_fg.contains("[Jev审计超时 · 权限确认] bash: cargo test --release"));
    assert!(app.permission.is_some(), "/pending 不应清空前台待审批权限");

    // 4. 若最近推送的是后台 Worker 权限卡，`/pending` 应优先重发该后台 Worker 卡片
    app.wechat.pending_permission_slot = Some("sess-worker-1".into());
    send_wx(&mut app, "/pending");
    let pending_bg = drain_direct_texts(&mut broker_rx).pop().unwrap();
    assert!(pending_bg.contains("来源: Worker [reviewer]"));
    assert!(pending_bg.contains("git push origin main"));
    app.wechat.pending_permission_slot = None;

    // 5. 无参 `/goal` 在待审批期间直接返回只读目标卡片
    send_wx(&mut app, "/goal");
    let goal_reply = drain_direct_texts(&mut broker_rx).pop().unwrap();
    assert!(goal_reply.contains("[长程目标] 状态: 运行中"));
    assert!(goal_reply.contains("Token 消耗: 120.0k / 500.0k (24%)"));
    assert!(app.permission.is_some());

    // 6. 随后用户回复 `y` 仍可正常批准前台权限卡，再发 `/goal pause` 正常透传给内核
    send_wx(&mut app, "y");
    assert!(app.permission.is_none());
    let ans = acp_rx.try_recv().unwrap();
    assert!(matches!(
        ans,
        AcpCommand::AnswerPermission {
            option_id: Some(ref id),
            ..
        } if id == "allow_once"
    ));

    // 清掉后台权限后再验证 `/goal pause` 透传
    app.parallel_sessions.clear();
    send_wx(&mut app, "/goal pause");
    let passthrough = acp_rx.try_recv().unwrap();
    assert!(matches!(
        passthrough,
        AcpCommand::Prompt { ref text, .. } if text == "/goal pause"
    ));
}

#[test]
fn pending_resends_active_elicitation_and_reports_empty_when_idle() {
    let (mut app, _acp_rx, mut broker_rx) = make_app();
    send_wx(&mut app, "/pending");
    let empty_reply = drain_direct_texts(&mut broker_rx).pop().unwrap();
    assert_eq!(empty_reply, "当前没有待确认的权限卡或提问卡。");

    app.elicitation = Some(super::ElicitationState::new(ElicitationRequest {
        rpc_id: json!(99),
        session_id: "sess-insights".into(),
        elicitation_id: "el-1".into(),
        mode: "form".into(),
        message: "请选择部署环境".into(),
        url: None,
        fields: vec![ElicitationField {
            key: "env".into(),
            title: "目标环境".into(),
            description: String::new(),
            required: true,
            kind: ElicitationFieldKind::Text {
                default: "staging".into(),
            },
            other_key: None,
            other_title: String::new(),
        }],
    }));
    send_wx(&mut app, "/pending");
    let card = drain_direct_texts(&mut broker_rx).pop().unwrap();
    assert!(card.contains("[提问] 目标环境"));
    assert!(app.elicitation.is_some(), "/pending 不应清空活跃提问卡");
}
