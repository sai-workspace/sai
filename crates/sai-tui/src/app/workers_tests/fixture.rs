//! 【终端】【Worker 测试】创建带有独立输入区和模拟后端的会话。

use std::collections::{HashSet, VecDeque};
use std::time::Instant;

use tokio::sync::mpsc;

use crate::acp::AcpCommand;
use crate::app::session_slot::{SessionSlot, WorkerMeta};
use crate::app::{App, QueuedMessage};
use crate::backend::BackendHandle;
use crate::background::BackgroundTracker;
use crate::input::InputEditor;
use crate::transcript::Transcript;
use crate::worker::{WorkerPermissionPolicy, worker_slot_key};

/// 在测试中向 `App` 注入一个绑定模拟 `AcpClient` 的 Worker 槽位。
#[allow(clippy::too_many_arguments)]
pub(super) fn insert_test_worker(
    app: &mut App,
    name: &str,
    acp_label: &str,
    requested_model: Option<&str>,
    parent_session_id: &str,
    permission_policy: WorkerPermissionPolicy,
    oneshot: bool,
    initial_prompt: Option<&str>,
) -> (String, String, u64, mpsc::UnboundedReceiver<AcpCommand>) {
    let (worker_id, _) = app.workers.alloc_worker_id();
    let slot_key = worker_slot_key(&worker_id);
    let (tx, rx) = mpsc::unbounded_channel::<AcpCommand>();
    let backend_id = app
        .workers
        .register_test_backend(BackendHandle::dummy_for_test(tx), slot_key.clone());

    let mut queued = VecDeque::new();
    if let Some(p) = initial_prompt {
        queued.push_back(QueuedMessage {
            text: p.to_string(),
            images: Vec::new(),
            already_displayed: false,
            from_user: false,
        });
    }
    let meta = WorkerMeta {
        worker_id: worker_id.clone(),
        slot_key: slot_key.clone(),
        name: name.to_string(),
        parent_session_id: parent_session_id.to_string(),
        acp_label: acp_label.to_string(),
        acp_cmd: format!("{acp_label}-acp"),
        role: None,
        group: None,
        scope: None,
        requested_model: requested_model.map(ToOwned::to_owned),
        requested_effort: None,
        requested_mode: None,
        permission_policy,
        timeout_secs: None,
        oneshot,
        depth: 1,
        pending_config_acks: 0,
        closed: false,
        turns_completed: 0,
        consumed_turn: 0,
        turn_started_at: initial_prompt.map(|_| Instant::now()),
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
        backend_id,
        worker: Some(meta),
        worktree: None,
        active_bot: None,
        cwd: "/tmp/worker-proj".into(),
        transcript: transcript.into(),
        editor: InputEditor::new(),
        shell: None,
        pending_images: Vec::new(),
        image_seq: 0,
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: "default".into(),
        fallback_model_name: requested_model.unwrap_or("连接中…").into(),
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
    (worker_id, slot_key, backend_id, rx)
}
