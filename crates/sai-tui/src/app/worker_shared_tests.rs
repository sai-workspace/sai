//! 【共享服务】【Worker 测试】验证跨父会话短 ID 隔离、本地 Worker 保留以及共享快照驱动子标签与回执。

use std::sync::Arc;

use sai_core::acp::{ConfigChoice, ConfigOption, PermissionOption, PermissionRequest};
use sai_core::transcript::Transcript;
use sai_core::worker::runtime::{WorkerDetailSnapshot, WorkerTranscriptLine};
use sai_core::worker::{WorkerPermissionPolicy, WorkerRpcRequest, WorkerSummary, worker_slot_key};
use serde_json::json;

use super::App;
use super::session_slot::WorkerMeta;
use super::worker_shared::{
    normalize_shared_worker_request, parse_shared_worker_slot_key, shared_worker_slot_key,
};

/// 构造测试用 Worker 摘要。
fn summary(worker_id: &str, name: &str, parent: &str, session_id: &str) -> WorkerSummary {
    WorkerSummary {
        worker_id: worker_id.into(),
        name: name.into(),
        status: "running".into(),
        acp: "builtin".into(),
        acp_cmd: "builtin".into(),
        model: "test-model".into(),
        cwd: "/workspace/demo".into(),
        parent_session_id: parent.into(),
        session_id: Some(session_id.into()),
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
        duration_ms: Some(3000),
        tool_calls_count: 0,
        changed_files: Vec::new(),
        diff_stat: None,
        exit_reason: None,
        artifact_path: None,
        last_reply: None,
        last_error: None,
    }
}

/// 构造测试用共享 Worker 详情快照。
fn snapshot(
    worker_id: &str,
    name: &str,
    parent: &str,
    session_id: &str,
    busy: bool,
    pending_permission: Option<PermissionRequest>,
) -> WorkerDetailSnapshot {
    let mut transcript = Transcript::new();
    transcript.session_id = Some(session_id.into());
    transcript.title = Some(name.into());
    transcript.push_user("执行任务".into(), Vec::new());
    transcript.append_assistant("任务进展");
    WorkerDetailSnapshot {
        summary: summary(worker_id, name, parent, session_id),
        busy,
        pending_permission,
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

/// 构造测试用审批请求。
fn permission_request(rpc: i64) -> PermissionRequest {
    PermissionRequest {
        rpc_id: json!(rpc),
        session_id: "worker-session".into(),
        tool_call_id: "call-1".into(),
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

/// 构造测试用本地独立 Worker 元数据。
fn local_worker_meta(worker_id: &str, parent: &str) -> WorkerMeta {
    WorkerMeta {
        worker_id: worker_id.into(),
        slot_key: worker_slot_key(worker_id),
        name: "local-worker".into(),
        parent_session_id: parent.into(),
        acp_label: "builtin".into(),
        acp_cmd: "builtin".into(),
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

/// 构造带本地独立 Worker 的 App。
fn app_with_local_worker() -> App {
    let mut app = App::new(None, "/workspace/demo".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("session-a".into());
    app.active_worker = Some(local_worker_meta("w-local", "session-a"));
    app
}

/// 【共享服务】【槽位隔离】同一短 ID 在不同父会话下生成不同槽位键并可正确解析。
#[test]
fn shared_slot_key_isolates_parent_sessions() {
    let a = shared_worker_slot_key("session-a", "w-1");
    let b = shared_worker_slot_key("session-b", "w-1");
    assert_ne!(a, b);
    assert_eq!(parse_shared_worker_slot_key(&a), Some(("session-a", "w-1")));
    assert_eq!(parse_shared_worker_slot_key(&b), Some(("session-b", "w-1")));
    let colon = shared_worker_slot_key("sess:with:colon", "w-9");
    assert_eq!(
        parse_shared_worker_slot_key(&colon),
        Some(("sess:with:colon", "w-9"))
    );
    assert_eq!(parse_shared_worker_slot_key("worker:w-1"), None);
}

/// 【共享服务】【侧栏合并】同步快照只展示当前父会话共享 Worker，同时保留本地独立 Worker。
#[test]
fn sync_snapshots_preserve_local_worker_and_keep_parents_isolated() {
    let mut app = app_with_local_worker();
    app.sync_shared_workers(
        "session-a".into(),
        vec![snapshot(
            "w-1",
            "shared-a",
            "session-a",
            "shared-session-a",
            true,
            None,
        )],
    );
    app.sync_shared_workers(
        "session-b".into(),
        vec![snapshot(
            "w-1",
            "shared-b",
            "session-b",
            "shared-session-b",
            true,
            None,
        )],
    );
    assert_eq!(
        app.workers
            .shared
            .snapshot_for("session-a", "w-1")
            .map(|s| s.summary.name.as_str()),
        Some("shared-a")
    );
    assert_eq!(
        app.workers
            .shared
            .snapshot_for("session-b", "w-1")
            .map(|s| s.summary.name.as_str()),
        Some("shared-b")
    );

    let workers = app.build_sidebar_workers();
    let keys: Vec<&str> = workers.iter().map(|w| w.slot_key.as_str()).collect();
    assert!(keys.contains(&"worker:w-local"), "{keys:?}");
    let shared_a = shared_worker_slot_key("session-a", "w-1");
    assert!(keys.contains(&shared_a.as_str()), "{keys:?}");
    let shared_b = shared_worker_slot_key("session-b", "w-1");
    assert!(!keys.contains(&shared_b.as_str()), "{keys:?}");
    assert_eq!(workers.len(), 2);
}

/// 【共享服务】【快照驱动详情】点击共享 Worker 打开子标签，后续快照同步更新时间线与审批抽屉。
#[test]
fn sync_updates_open_shared_tab_and_approval() {
    let mut app = App::new(None, "/workspace/demo".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("session-a".into());
    app.sync_shared_workers(
        "session-a".into(),
        vec![snapshot(
            "w-1",
            "shared-a",
            "session-a",
            "shared-session-a",
            true,
            None,
        )],
    );
    let key = shared_worker_slot_key("session-a", "w-1");
    app.switch_or_load_session(key.clone());
    let tab = app.child_tabs.current().expect("共享 Worker 子标签");
    assert_eq!(tab.shared_parent.as_deref(), Some("session-a"));
    assert_eq!(tab.worker_id.as_deref(), Some("w-1"));
    assert!(tab.busy);

    app.sync_shared_workers(
        "session-a".into(),
        vec![snapshot(
            "w-1",
            "shared-a",
            "session-a",
            "shared-session-a",
            false,
            Some(permission_request(7)),
        )],
    );
    let tab = app.child_tabs.current().expect("共享 Worker 子标签");
    assert!(!tab.busy);
    assert_eq!(
        tab.controls
            .permission
            .as_ref()
            .map(|(req, _)| req.rpc_id.clone()),
        Some(json!(7))
    );

    app.sync_shared_workers("session-a".into(), Vec::new());
    let tab = app.child_tabs.current().expect("共享 Worker 子标签");
    assert!(matches!(tab.kind, super::child_tabs::ChildKind::ReadOnly));
    assert!(tab.status.contains("已移除"));
    assert!(tab.controls.permission.is_none());
}

/// 【共享服务】【请求规范化】共享槽位键还原为 Worker 短 ID，派生请求补全父会话且不触碰 guard 字段。
#[test]
fn normalize_request_rewrites_shared_targets_and_parent() {
    let key = shared_worker_slot_key("session-a", "w-1");
    let mut send = WorkerRpcRequest::Send {
        target: key.clone(),
        prompt: "继续".into(),
        timeout_secs: None,
        wait: false,
    };
    assert!(normalize_shared_worker_request("session-b", &mut send).is_err());
    normalize_shared_worker_request("session-a", &mut send).unwrap();
    match send {
        WorkerRpcRequest::Send { target, .. } => assert_eq!(target, "w-1"),
        _ => panic!("expected send"),
    }

    let mut spawn = WorkerRpcRequest::Spawn {
        cwd: "/workspace/demo".into(),
        acp: None,
        model: None,
        effort: None,
        mode: None,
        name: None,
        role: None,
        group: None,
        prompt: None,
        permission: None,
        readonly: false,
        scope: None,
        timeout_secs: None,
        worktree: false,
        oneshot: false,
        wait: false,
        parent_session_id: None,
        depth: 0,
    };
    normalize_shared_worker_request("session-a", &mut spawn).unwrap();
    assert!(normalize_shared_worker_request("session-b", &mut spawn).is_err());
    match spawn {
        WorkerRpcRequest::Spawn {
            parent_session_id, ..
        } => assert_eq!(parent_session_id.as_deref(), Some("session-a")),
        _ => panic!("expected spawn"),
    }
}

/// 【共享服务】【操作回执】消费异步审批与消息回执时清理标签等待态并展示结果。
#[test]
fn drain_actions_updates_child_controls_and_toast() {
    let mut app = App::new(None, "/workspace/demo".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("session-a".into());
    app.sync_shared_workers(
        "session-a".into(),
        vec![snapshot(
            "w-1",
            "shared-a",
            "session-a",
            "shared-session-a",
            true,
            Some(permission_request(9)),
        )],
    );
    let key = shared_worker_slot_key("session-a", "w-1");
    app.switch_or_load_session(key);
    let tab = app.child_tabs.current_mut().unwrap();
    tab.controls.sending = Some(json!(9));
    tab.editor.set_text("继续执行");
    tab.pending_send = Some(3);

    let tx = app.workers.shared.action_sender();
    tx.send(
        super::worker_shared::SharedWorkerAction::PermissionFinished {
            parent: "session-a".into(),
            worker_id: "w-1".into(),
            rpc_id: json!(9),
            error: None,
        },
    )
    .unwrap();
    tx.send(super::worker_shared::SharedWorkerAction::SendFinished {
        parent: "session-a".into(),
        worker_id: "w-1".into(),
        request_id: 3,
        prompt: "继续执行".into(),
        ok: true,
        message: "已向 Worker 发送任务".into(),
    })
    .unwrap();
    assert!(app.drain_shared_worker_actions());
    let tab = app.child_tabs.current().unwrap();
    assert!(tab.controls.sending.is_none());
    assert!(tab.controls.permission.is_none());
    assert!(tab.pending_send.is_none());
    assert!(tab.editor.text().is_empty());
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(msg, err, _)| !*err && msg.contains("已向 Worker"))
    );
}

/// 【共享服务】【配置项】同步模型选项后子标签可读取最新配置值。
#[test]
fn sync_refreshes_shared_tab_options() {
    let mut app = App::new(None, "/workspace/demo".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("session-a".into());
    let mut first = snapshot(
        "w-1",
        "shared-a",
        "session-a",
        "shared-session-a",
        true,
        None,
    );
    app.sync_shared_workers("session-a".into(), vec![first.clone()]);
    let key = shared_worker_slot_key("session-a", "w-1");
    app.switch_or_load_session(key);
    first.config_options = vec![ConfigOption {
        id: "model".into(),
        name: "Model".into(),
        category: String::new(),
        current_value: "m2".into(),
        options: vec![ConfigChoice {
            value: "m2".into(),
            name: "Model 2".into(),
            description: String::new(),
        }],
    }];
    app.sync_shared_workers("session-a".into(), vec![first]);
    let tab = app.child_tabs.current().unwrap();
    assert_eq!(
        tab.controls
            .option("model")
            .map(|o| o.current_value.as_str()),
        Some("m2")
    );
}
