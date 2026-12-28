//! 【内置内核】【会话回收】验证运行时句柄不会延长会话所有者的生命周期。

use super::agent::{BuiltinSession, hooks::ExecutionMode};
use super::ai::{ThinkingLevel, WireApi};
use super::goal::runtime::GoalRuntimeHandle;
use super::session::SessionTree;
use super::tests_unit_helpers::sample_model;
use super::tools::{ToolRegistry, history::SessionHistoryHandle};
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};

/// 【内置内核】【回收会话】移除最后一个所有者后，外部工具仍持有两个句柄也应释放会话。
#[tokio::test]
async fn runtime_handles_do_not_keep_closed_session_alive() {
    let session = Arc::new(Mutex::new(BuiltinSession::with_mode(
        SessionTree::new("/work".into(), None),
        None,
        "/work".into(),
        sample_model("test", "model", WireApi::OpenAiCompletions),
        ThinkingLevel::Off,
        ExecutionMode::Default,
    )));
    let weak = Arc::downgrade(&session);
    let (events, _rx) = mpsc::unbounded_channel();
    let (idle, _idle_rx) = mpsc::unbounded_channel();
    let goal = GoalRuntimeHandle::new(
        "test".into(),
        session.clone(),
        Arc::new(ToolRegistry::default_coding_tools()),
        None,
        events,
        idle,
    );
    let history = SessionHistoryHandle::new(session.clone());
    {
        let mut state = session.lock().await;
        state.goal_runtime = Some(goal.clone());
        state.history_handle = Some(history.clone());
    }
    drop(session);
    assert!(weak.upgrade().is_none(), "关闭后仍有句柄持有完整会话");
    assert!(goal.current_goal().await.is_none());
    assert!(history.snapshot_tree().await.is_none());
    assert!(
        goal.apply_external_goal_op(crate::acp::GoalCommandOp::Clear)
            .await
            .is_err()
    );
}
