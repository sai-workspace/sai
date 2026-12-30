//! 【共享服务】【事件层测试】验证接管回放、前后台加入回合、共享配置保护与已决审批/表单清理。

use std::sync::Arc;

use sai_core::transcript::Transcript;
use sai_core::worker::runtime::{WorkerDetailSnapshot, WorkerTranscriptLine};
use sai_core::worker::{WorkerPermissionPolicy, WorkerSummary};
use serde_json::json;
use tokio::sync::mpsc;

use crate::acp::{
    AcpCommand, AcpEvent, BackendHandle, ConfigChoice, ConfigOption, ElicitationRequest, ModeInfo,
    PermissionOption, PermissionRequest, SessionUpdate,
};
use crate::app::backend_prefs::BackendPrefs;
use crate::app::events::shared::is_joined_prompt;
use crate::app::worker_shared::shared_worker_slot_key;
use crate::app::{App, QueuedMessage, WorkerMeta};
use crate::transcript::EntryKind;

/// 构造带共享后端的测试 App 并返回命令接收端。
fn shared_app(session_id: Option<&str>) -> (App, mpsc::UnboundedReceiver<AcpCommand>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::shared(tx, true)),
        "/tmp".into(),
        None,
        true,
        false,
    );
    app.primary_host.is_builtin = false;
    app.connecting = false;
    app.transcript.session_id = session_id.map(str::to_owned);
    (app, rx)
}

/// 构造包含模型、思考等级与模式选项的能力列表。
fn config_options(model: &str, mode: &str) -> Vec<ConfigOption> {
    vec![
        ConfigOption {
            id: "model".into(),
            name: "Model".into(),
            category: "model".into(),
            current_value: model.into(),
            options: ["one", "two"]
                .into_iter()
                .map(|value| ConfigChoice {
                    value: value.into(),
                    name: match value {
                        "one" => "One".into(),
                        "two" => "Two".into(),
                        "default" => "Default".into(),
                        "plan" => "Plan".into(),
                        _ => value.into(),
                    },
                    description: String::new(),
                })
                .collect(),
        },
        ConfigOption {
            id: "mode".into(),
            name: "Mode".into(),
            category: "mode".into(),
            current_value: mode.into(),
            options: ["default", "plan"]
                .into_iter()
                .map(|value| ConfigChoice {
                    value: value.into(),
                    name: match value {
                        "one" => "One".into(),
                        "two" => "Two".into(),
                        "default" => "Default".into(),
                        "plan" => "Plan".into(),
                        _ => value.into(),
                    },
                    description: String::new(),
                })
                .collect(),
        },
    ]
}

/// 构造默认权限审批请求。
fn permission_request(session_id: &str, rpc_id: serde_json::Value) -> PermissionRequest {
    PermissionRequest {
        rpc_id,
        session_id: session_id.into(),
        tool_call_id: "tc-1".into(),
        title: "执行命令".into(),
        kind: "execute".into(),
        raw_input: None,
        options: vec![PermissionOption {
            option_id: "allow".into(),
            name: "允许".into(),
            kind: "allow_once".into(),
        }],
        audit_escalation: None,
    }
}

/// 构造默认提问表单请求。
fn elicitation_request(session_id: &str, rpc_id: serde_json::Value) -> ElicitationRequest {
    ElicitationRequest {
        rpc_id,
        session_id: session_id.into(),
        elicitation_id: "el-1".into(),
        mode: "form".into(),
        message: "请确认继续".into(),
        url: None,
        fields: Vec::new(),
    }
}

/// 构造测试用 Worker 元数据。
fn worker_meta(
    slot_key: &str,
    requested_model: Option<&str>,
    requested_mode: Option<&str>,
) -> WorkerMeta {
    WorkerMeta {
        worker_id: "w-1".into(),
        slot_key: slot_key.into(),
        name: "worker".into(),
        parent_session_id: "session-a".into(),
        acp_label: "builtin".into(),
        acp_cmd: "builtin".into(),
        role: None,
        group: None,
        scope: None,
        requested_model: requested_model.map(str::to_owned),
        requested_effort: None,
        requested_mode: requested_mode.map(str::to_owned),
        permission_policy: WorkerPermissionPolicy::Ask,
        timeout_secs: None,
        oneshot: false,
        depth: 1,
        pending_config_acks: 0,
        closed: false,
        turns_completed: 0,
        consumed_turn: 0,
        turn_started_at: None,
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
    }
}

/// 构造测试用 Worker 详情快照。
fn worker_snapshot(parent: &str, worker_id: &str, name: &str) -> WorkerDetailSnapshot {
    let session_id = format!("shared-{parent}-{worker_id}");
    let mut transcript = Transcript::new();
    transcript.session_id = Some(session_id.clone());
    transcript.title = Some(name.into());
    transcript.push_user("执行任务".into(), Vec::new());
    transcript.append_assistant("任务进展");
    WorkerDetailSnapshot {
        summary: WorkerSummary {
            worker_id: worker_id.into(),
            name: name.into(),
            status: "running".into(),
            acp: "builtin".into(),
            acp_cmd: "builtin".into(),
            model: "test-model".into(),
            cwd: "/tmp".into(),
            parent_session_id: parent.into(),
            session_id: Some(session_id),
            permission: WorkerPermissionPolicy::Ask,
            oneshot: false,
            depth: 1,
            turns_completed: 0,
            progress: None,
            role: None,
            group: None,
            scope: None,
            worktree_branch: None,
            worktree_path: None,
            timeout_secs: None,
            duration_ms: Some(1000),
            tool_calls_count: 0,
            changed_files: Vec::new(),
            diff_stat: None,
            exit_reason: None,
            artifact_path: None,
            last_reply: None,
            last_error: None,
        },
        busy: true,
        pending_permission: None,
        config_options: Vec::new(),
        recent_lines: vec![WorkerTranscriptLine {
            kind: "tool".into(),
            title: "运行测试".into(),
            text: "cargo test".into(),
            status: Some("running".into()),
        }],
        transcript: Arc::new(transcript),
    }
}

/// 检查接收端未出现重新提交、工具答复或配置重置命令，忽略列表查询等只读命令。
fn assert_no_mutating_commands(rx: &mut mpsc::UnboundedReceiver<AcpCommand>) {
    while let Ok(cmd) = rx.try_recv() {
        assert!(
            !matches!(
                cmd,
                AcpCommand::Prompt { .. }
                    | AcpCommand::SetConfigOption { .. }
                    | AcpCommand::SetMode { .. }
                    | AcpCommand::AnswerPermission { .. }
                    | AcpCommand::AnswerElicitation { .. }
            ),
            "shared replay must not send mutating command: {cmd:?}"
        );
    }
}

/// 【共享服务】【回显与加入】回显用户消息后收到 TurnJoined 只登记占位在途回合，不重复写气泡也不重发 Prompt。
#[test]
fn echo_then_turn_joined_registers_without_duplicate_bubble_or_prompt() {
    let (mut app, mut rx) = shared_app(Some("sess-shared"));
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-shared".into(),
        update: SessionUpdate::UserMessageChunk {
            text: "来自另一端的请求".into(),
            images: Vec::new(),
            sent_at_ms: Some(1700000000000),
        },
    });
    let user_count = |app: &App| {
        app.transcript
            .entries
            .iter()
            .filter(|entry| matches!(entry.kind, EntryKind::User { .. }))
            .count()
    };
    assert_eq!(user_count(&app), 1);

    let global_id = 1u64 << 62;
    app.handle_acp_event(AcpEvent::TurnJoined {
        session_id: "sess-shared".into(),
        prompt_id: global_id,
    });
    assert!(app.busy);
    assert_eq!(app.in_flight_prompts.len(), 1);
    assert_eq!(app.in_flight_prompts[0].id, global_id);
    assert!(is_joined_prompt(&app.in_flight_prompts[0]));
    assert_no_mutating_commands(&mut rx);

    app.handle_acp_event(AcpEvent::TurnJoined {
        session_id: "sess-shared".into(),
        prompt_id: global_id,
    });
    assert_eq!(app.in_flight_prompts.len(), 1);
    assert_eq!(user_count(&app), 1);

    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: global_id,
        stop_reason: "end_turn".into(),
        usage: None,
    });
    assert!(!app.busy);
    assert!(app.in_flight_prompts.is_empty());
    assert_eq!(user_count(&app), 1);
    assert_no_mutating_commands(&mut rx);
}

/// 【共享服务】【前后台路由】后台加入回合按会话路由完成/拒绝且不生成空队列消息，前台加入回合独立路由。
#[test]
fn turn_joined_routes_foreground_and_background_prompt_lifecycle() {
    let (mut app, mut rx) = shared_app(Some("bg-1"));
    app.transcript.push_user("后台问题".into(), Vec::new());
    app.park_foreground_session(true);
    assert!(app.parallel_sessions.contains_key("bg-1"));
    app.transcript.session_id = Some("fg-1".into());
    app.transcript.push_user("前台问题".into(), Vec::new());
    app.connecting = false;

    app.handle_acp_event(AcpEvent::TurnJoined {
        session_id: "bg-1".into(),
        prompt_id: 700,
    });
    assert!(!app.busy);
    let bg = app.parallel_sessions.get("bg-1").unwrap();
    assert!(bg.busy);
    assert_eq!(bg.in_flight_prompts.len(), 1);
    assert!(is_joined_prompt(&bg.in_flight_prompts[0]));
    assert_no_mutating_commands(&mut rx);

    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: 700,
        stop_reason: "end_turn".into(),
        usage: None,
    });
    let bg = app.parallel_sessions.get("bg-1").unwrap();
    assert!(!bg.busy);
    assert!(bg.in_flight_prompts.is_empty());
    assert!(app.in_flight_prompts.is_empty());
    assert!(!app.busy);

    app.handle_acp_event(AcpEvent::TurnJoined {
        session_id: "fg-1".into(),
        prompt_id: 701,
    });
    assert!(app.busy);
    assert_eq!(app.in_flight_prompts.len(), 1);
    assert_eq!(app.in_flight_prompts[0].id, 701);
    assert!(is_joined_prompt(&app.in_flight_prompts[0]));

    app.handle_acp_event(AcpEvent::TurnJoined {
        session_id: "bg-1".into(),
        prompt_id: 702,
    });
    app.handle_acp_event(AcpEvent::PromptRejected {
        prompt_id: 702,
        message: "turn rejected".into(),
    });
    let bg = app.parallel_sessions.get("bg-1").unwrap();
    assert!(!bg.busy);
    assert!(bg.in_flight_prompts.is_empty());
    assert!(bg.queued_messages.is_empty());

    let fg_users = app
        .transcript
        .entries
        .iter()
        .filter(|entry| matches!(entry.kind, EntryKind::User { .. }))
        .count();
    app.handle_acp_event(AcpEvent::PromptRejected {
        prompt_id: 701,
        message: "turn rejected".into(),
    });
    assert!(!app.busy);
    assert!(app.in_flight_prompts.is_empty());
    assert!(app.queued_messages.is_empty());
    let fg_users_after = app
        .transcript
        .entries
        .iter()
        .filter(|entry| matches!(entry.kind, EntryKind::User { .. }))
        .count();
    assert_eq!(fg_users, fg_users_after);
    assert_no_mutating_commands(&mut rx);
}

/// 【共享服务】【接管回放】历史 Update 先于 SessionReady(is_load=true) 保留展示，随后 TurnJoined、待决请求与 WorkerSnapshots 正确接管。
#[test]
fn takeover_replay_preserves_history_and_installs_active_turn_requests_and_workers() {
    let (mut app, mut rx) = shared_app(None);
    app.clear_foreground_for_new_load(Some("sess-takeover".into()), "/tmp".into());

    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-takeover".into(),
        update: SessionUpdate::UserMessageChunk {
            text: "恢复的历史问题".into(),
            images: Vec::new(),
            sent_at_ms: Some(1700000000000),
        },
    });
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-takeover".into(),
        update: SessionUpdate::AgentMessageChunk("恢复的历史回答".into()),
    });
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-takeover".into(),
        config_options: config_options("one", "default"),
        modes: vec![ModeInfo {
            id: "plan".into(),
            name: "Plan".into(),
            description: String::new(),
        }],
        current_mode: Some("default".into()),
        current_model_name: Some("Server Model".into()),
        tier: None,
        is_load: true,
    });
    let global_id = (1u64 << 62) + 1;
    app.handle_acp_event(AcpEvent::TurnJoined {
        session_id: "sess-takeover".into(),
        prompt_id: global_id,
    });
    app.handle_acp_event(AcpEvent::PermissionRequested(permission_request(
        "sess-takeover",
        json!("req_p"),
    )));
    app.handle_acp_event(AcpEvent::ElicitationRequested(elicitation_request(
        "sess-takeover",
        json!("req_e"),
    )));
    app.handle_acp_event(AcpEvent::WorkerSnapshots {
        session_id: "sess-takeover".into(),
        workers: vec![worker_snapshot("sess-takeover", "w-1", "shared-worker")],
    });

    assert!(
        app.transcript
            .entries
            .iter()
            .any(|entry| entry.text.contains("恢复的历史问题"))
    );
    assert!(
        app.transcript
            .entries
            .iter()
            .any(|entry| entry.text.contains("恢复的历史回答"))
    );
    assert_eq!(app.transcript.session_id.as_deref(), Some("sess-takeover"));
    assert!(app.busy);
    assert_eq!(app.in_flight_prompts.len(), 1);
    assert_eq!(app.in_flight_prompts[0].id, global_id);
    assert!(is_joined_prompt(&app.in_flight_prompts[0]));
    assert_eq!(
        app.permission.as_ref().map(|(req, _)| req.rpc_id.clone()),
        Some(json!("req_p"))
    );
    assert_eq!(
        app.elicitation
            .as_ref()
            .map(|state| state.req.rpc_id.clone()),
        Some(json!("req_e"))
    );
    assert!(
        app.workers
            .shared
            .snapshot_for("sess-takeover", "w-1")
            .is_some()
    );
    assert_eq!(app.current_mode, "default");
    assert_eq!(app.model_label(), "One");
    assert_no_mutating_commands(&mut rx);
}

/// 【共享服务】【配置保护】共享 SessionReady 与配置更新不发送模型/模式重置；Worker 共享接管也不抢跑队列任务。
#[test]
fn shared_session_and_config_events_do_not_reset_mode_model_or_replay_queue() {
    let (mut app, mut rx) = shared_app(None);
    app.bind_backend_prefs(
        "builtin".into(),
        BackendPrefs {
            model: Some("two".into()),
            thought_level: Some("high".into()),
            execution_mode: Some("plan".into()),
        },
    );
    app.connecting = true;
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-new".into(),
        config_options: config_options("one", "default"),
        modes: vec![
            ModeInfo {
                id: "default".into(),
                name: "Default".into(),
                description: String::new(),
            },
            ModeInfo {
                id: "plan".into(),
                name: "Plan".into(),
                description: String::new(),
            },
        ],
        current_mode: Some("default".into()),
        current_model_name: Some("One".into()),
        tier: None,
        is_load: false,
    });
    assert_no_mutating_commands(&mut rx);
    assert_eq!(app.model_label(), "One");
    assert_eq!(app.current_mode, "default");

    app.handle_acp_event(AcpEvent::ConfigUpdated(config_options("one", "default")));
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-new".into(),
        update: SessionUpdate::ConfigOptions(config_options("one", "default")),
    });
    assert_no_mutating_commands(&mut rx);

    let (worker_tx, mut worker_rx) = mpsc::unbounded_channel();
    let mut worker_app = App::new(
        Some(BackendHandle::shared(worker_tx.clone(), true)),
        "/tmp".into(),
        None,
        true,
        false,
    );
    worker_app.primary_host.is_builtin = false;
    worker_app
        .workers
        .clients
        .insert(1, BackendHandle::shared(worker_tx, true));
    worker_app
        .workers
        .backend_to_slot
        .insert(1, "worker:w-1".into());
    worker_app.active_backend_id = 1;
    worker_app.active_worker = Some(worker_meta("worker:w-1", Some("two"), Some("plan")));
    worker_app.transcript.session_id = Some("worker:w-1".into());
    worker_app.connecting = true;
    worker_app.queued_messages.push_back(QueuedMessage {
        text: "接管后待发消息".into(),
        images: Vec::new(),
        already_displayed: true,
        from_user: true,
    });
    worker_app.handle_worker_acp_event(
        1,
        AcpEvent::SessionReady {
            session_id: "sess-worker".into(),
            config_options: config_options("one", "default"),
            modes: vec![ModeInfo {
                id: "plan".into(),
                name: "Plan".into(),
                description: String::new(),
            }],
            current_mode: Some("default".into()),
            current_model_name: Some("One".into()),
            tier: None,
            is_load: true,
        },
    );
    assert_eq!(worker_app.current_mode, "default");
    assert_eq!(worker_app.model_label(), "One");
    assert_eq!(worker_app.queued_messages.len(), 1);
    assert_eq!(
        worker_app
            .active_worker
            .as_ref()
            .map(|worker| worker.pending_config_acks),
        Some(0)
    );
    while let Ok(cmd) = worker_rx.try_recv() {
        assert!(
            !matches!(
                cmd,
                AcpCommand::Prompt { .. }
                    | AcpCommand::SetConfigOption { .. }
                    | AcpCommand::SetMode { .. }
            ),
            "shared worker takeover must not reset or replay: {cmd:?}"
        );
    }
}

/// 【共享服务】【已决清理】精准关闭当前审批与表单，等工具结果到达再更新问答记录。
#[test]
fn permission_resolved_clears_matching_permission_and_pending_form_only() {
    let (mut app, _rx) = shared_app(Some("sess-other"));
    app.handle_acp_event(AcpEvent::PermissionRequested(permission_request(
        "sess-other",
        json!("other_p"),
    )));
    app.handle_acp_event(AcpEvent::ElicitationRequested(elicitation_request(
        "sess-other",
        json!("other_e"),
    )));
    app.park_foreground_session(true);

    app.transcript.session_id = Some("sess-el".into());
    app.connecting = false;
    let entry_id = app.transcript.upsert_tool(
        "ask-1".into(),
        Some("ask_question".into()),
        Some("等待确认".into()),
        Some("question".into()),
        Some("in_progress".into()),
        None,
        None,
        Vec::new(),
    );
    app.handle_acp_event(AcpEvent::PermissionRequested(permission_request(
        "sess-el",
        json!("req_p"),
    )));
    app.handle_acp_event(AcpEvent::ElicitationRequested(elicitation_request(
        "sess-el",
        json!("req_e"),
    )));
    assert!(
        app.transcript
            .question_record(entry_id)
            .is_some_and(|record| record.pending)
    );

    app.handle_acp_event(AcpEvent::PermissionResolved {
        session_id: "sess-el".into(),
        rpc_id: json!("req_p"),
    });
    assert!(app.permission.is_none());
    assert_eq!(
        app.elicitation
            .as_ref()
            .map(|state| state.req.rpc_id.clone()),
        Some(json!("req_e"))
    );
    assert!(
        app.transcript
            .question_record(entry_id)
            .is_some_and(|record| record.pending)
    );

    app.handle_acp_event(AcpEvent::PermissionResolved {
        session_id: "sess-el".into(),
        rpc_id: json!("req_e"),
    });
    assert!(app.elicitation.is_none());
    let record = app.transcript.question_record(entry_id).unwrap();
    assert!(record.pending && !record.cancelled);
    app.transcript.upsert_tool(
        "ask-1".into(),
        None,
        None,
        None,
        Some("completed".into()),
        None,
        Some("accepted".into()),
        Vec::new(),
    );
    assert!(app.transcript.question_record(entry_id).is_none());

    let other = app
        .parallel_sessions
        .get("sess-other")
        .expect("background slot");
    assert_eq!(
        other.permission.as_ref().map(|(req, _)| req.rpc_id.clone()),
        Some(json!("other_p"))
    );
    assert_eq!(
        other
            .elicitation
            .as_ref()
            .map(|state| state.req.rpc_id.clone()),
        Some(json!("other_e"))
    );
}

/// 【Worker 编排】【已决清理】只关闭输入控件，不把其他入口的裁决当成工具取消。
#[test]
fn worker_permission_resolved_clears_permission_and_elicitation() {
    let (mut app, _rx) = shared_app(Some("worker:w-1"));
    app.workers.backend_to_slot.insert(1, "worker:w-1".into());
    app.active_backend_id = 1;
    app.active_worker = Some(worker_meta("worker:w-1", None, None));
    app.connecting = false;
    let entry_id = app.transcript.upsert_tool(
        "ask-w1".into(),
        Some("ask_question".into()),
        Some("等待确认".into()),
        Some("question".into()),
        Some("in_progress".into()),
        None,
        None,
        Vec::new(),
    );
    app.handle_worker_acp_event(
        1,
        AcpEvent::PermissionRequested(permission_request("sess-w1", json!("w_p"))),
    );
    app.handle_worker_acp_event(
        1,
        AcpEvent::ElicitationRequested(elicitation_request("sess-w1", json!("w_e"))),
    );
    assert!(app.permission.is_some());
    assert!(app.elicitation.is_some());
    assert!(
        app.transcript
            .question_record(entry_id)
            .is_some_and(|record| record.pending)
    );

    app.handle_worker_acp_event(
        1,
        AcpEvent::PermissionResolved {
            session_id: "sess-w1".into(),
            rpc_id: json!("w_p"),
        },
    );
    assert!(app.permission.is_none());
    assert!(app.elicitation.is_some());

    app.handle_worker_acp_event(
        1,
        AcpEvent::PermissionResolved {
            session_id: "sess-w1".into(),
            rpc_id: json!("w_e"),
        },
    );
    assert!(app.elicitation.is_none());
    let record = app.transcript.question_record(entry_id).unwrap();
    assert!(record.pending && !record.cancelled);
}

/// 【共享服务】【快照事件】AcpEvent::WorkerSnapshots 同步共享 Worker 状态并保留本地独立 Worker。
#[test]
fn worker_snapshots_event_syncs_shared_and_preserves_local_worker() {
    let (mut app, _rx) = shared_app(Some("session-a"));
    app.active_worker = Some(worker_meta("worker:w-local", None, None));
    app.active_worker.as_mut().unwrap().worker_id = "w-local".into();
    app.handle_acp_event(AcpEvent::WorkerSnapshots {
        session_id: "session-a".into(),
        workers: vec![worker_snapshot("session-a", "w-1", "shared-worker")],
    });
    assert!(
        app.workers
            .shared
            .snapshot_for("session-a", "w-1")
            .is_some()
    );
    assert_eq!(
        app.active_worker
            .as_ref()
            .map(|worker| worker.worker_id.as_str()),
        Some("w-local")
    );
    let keys: Vec<String> = app
        .build_sidebar_workers()
        .into_iter()
        .map(|worker| worker.slot_key)
        .collect();
    assert!(keys.iter().any(|key| key == "worker:w-local"));
    let shared_key = shared_worker_slot_key("session-a", "w-1");
    assert!(keys.iter().any(|key| key == &shared_key));
}
