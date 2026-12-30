//! 【目标管理】【运行时】在同一个会话临界区内读取目标、更新账本、持久化并发布快照。
//! 会话锁内不等待模型、审批或工具；回合和后台工具只持有会话的弱引用。

use super::accounting::{BudgetLimitedGoalDisposition as Disposition, GoalAccountingState};
use super::steering::{
    build_budget_limit_message, build_continuation_message, build_user_goal_event_message,
};
use crate::acp::{AcpEvent, SessionUpdate, ThreadGoal, ThreadGoalStatus as Status};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::loop_runner::persist_entry_best_effort;
use crate::kernel::agent::{ActiveTurnHandle, BuiltinSession, QueuedPromptEntry, TurnQueues};
use crate::kernel::session::SessionEntryKind;
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::tools::ToolRegistry;
use std::sync::{Arc, Weak};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, mpsc, watch};

/// 【目标管理】【运行句柄】请求副本绑定当时的目标版本，延迟返回的工具不能完成后来替换的目标。
#[derive(Clone)]
pub struct GoalRuntimeHandle {
    inner: Arc<GoalRuntimeInner>,
    epoch: Option<u64>,
}

struct GoalRuntimeInner {
    session_id: String,
    session: Weak<AsyncMutex<BuiltinSession>>,
    tools: Arc<ToolRegistry>,
    store: Option<JsonlSessionStore>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
    goal_idle_tx: mpsc::UnboundedSender<String>,
    accounting: Arc<GoalAccountingState>,
}

impl std::fmt::Debug for GoalRuntimeHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoalRuntimeHandle")
            .field("session_id", &self.inner.session_id)
            .finish_non_exhaustive()
    }
}

impl GoalRuntimeHandle {
    /// 【目标管理】【绑定会话】根据 session_id、会话 session、工具 tools、存储 store 及事件和空闲通道返回独立句柄。
    pub fn new(
        session_id: String,
        session: Arc<AsyncMutex<BuiltinSession>>,
        tools: Arc<ToolRegistry>,
        store: Option<JsonlSessionStore>,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
        goal_idle_tx: mpsc::UnboundedSender<String>,
    ) -> Self {
        Self {
            inner: Arc::new(GoalRuntimeInner {
                session_id,
                session: Arc::downgrade(&session),
                tools,
                store,
                event_tx,
                goal_idle_tx,
                accounting: Arc::default(),
            }),
            epoch: None,
        }
    }

    /// 【目标管理】【绑定请求】返回只允许修改版本 epoch 的工具句柄。
    pub(crate) fn for_request(&self, epoch: u64) -> Self {
        Self {
            inner: self.inner.clone(),
            epoch: Some(epoch),
        }
    }

    /// 【目标管理】【版本校验】根据 state 判定当前请求是否仍有权修改目标。
    pub(crate) fn is_current(&self, state: &BuiltinSession) -> bool {
        self.epoch.is_none_or(|v| v == state.goal_epoch)
    }

    /// 【目标管理】【工具目录】返回当前会话共享工具注册表。
    pub(super) fn tools(&self) -> &ToolRegistry {
        &self.inner.tools
    }
    /// 【目标管理】【读取账本】返回会话独立的共享计费状态。
    pub fn accounting(&self) -> Arc<GoalAccountingState> {
        self.inner.accounting.clone()
    }
    /// 【目标管理】【获取会话】仅在操作期间持有强引用，返回会话锁或已关闭错误。
    pub(super) async fn session_lock(&self) -> Result<OwnedMutexGuard<BuiltinSession>, String> {
        let session = self.inner.session.upgrade().ok_or("目标所属会话已关闭")?;
        let state = session.lock_owned().await;
        if !self.is_current(&state) {
            return Err("目标已被用户修改，请重新读取当前状态".into());
        }
        Ok(state)
    }
    /// 【目标管理】【存储】返回当前可选的会话存储。
    pub(super) fn store(&self) -> &Option<JsonlSessionStore> {
        &self.inner.store
    }
    /// 【目标管理】【事件通道】返回当前内核事件发送端。
    pub(super) fn event_tx(&self) -> &mpsc::UnboundedSender<AcpEvent> {
        &self.inner.event_tx
    }
    /// 【目标管理】【归属】返回绑定的会话编号。
    pub(super) fn session_id(&self) -> &str {
        &self.inner.session_id
    }
    /// 【目标管理】【读取进度】结算最新用量，返回当前目标，无目标时返回空。
    pub async fn current_goal(&self) -> Option<ThreadGoal> {
        let mut state = self.session_lock().await.ok()?;
        self.flush_progress(&mut state, Disposition::KeepActive);
        state.tree.current_goal()
    }
    /// 【目标管理】【空闲通知】只发送会话编号，接收时须再次检查会话与预算。
    pub fn notify_idle(&self) {
        let _ = self.inner.goal_idle_tx.send(self.inner.session_id.clone());
    }

    /// 【目标管理】【保存进度】把 goal 追加至 state 当前分支，同步通知所有订阅端。
    pub(super) fn save_goal(&self, state: &mut BuiltinSession, goal: &ThreadGoal) {
        let entry = state.tree.append(SessionEntryKind::GoalSnapshot {
            goal: Some(goal.clone()),
        });
        persist_entry_best_effort(self.store(), state.file_path.as_deref(), &entry);
        self.emit_goal_updated(Some(goal.clone()));
    }

    /// 【目标管理】【发布目标】发布当前会话的 goal 快照，空值表示已清除。
    pub(super) fn emit_goal_updated(&self, goal: Option<ThreadGoal>) {
        let _ = self.event_tx().send(AcpEvent::Update {
            session_id: self.session_id().to_owned(),
            update: SessionUpdate::GoalUpdated(goal),
        });
    }

    /// 【目标管理】【增量结算】在会话锁内结算 state 的有效回合或空闲子任务，disposition 控制超预算后的绑定。
    pub(super) fn flush_progress(&self, state: &mut BuiltinSession, disposition: Disposition) {
        let a = &self.inner.accounting;
        if let Some(id) = a.current_turn_id() {
            let Some(snap) = a.progress_snapshot(&id) else {
                return;
            };
            if let Some(status) = self.apply_delta(
                state,
                &snap.expected_goal_id,
                snap.token_delta,
                snap.time_delta_seconds,
            ) {
                a.mark_progress_accounted(&id, &snap, status, disposition);
            }
        } else if let Some(snap) = a.idle_progress_snapshot()
            && let Some(status) = self.apply_delta(
                state,
                &snap.expected_goal_id,
                snap.token_delta,
                snap.time_delta_seconds,
            )
        {
            a.mark_idle_progress_accounted(&snap, status, disposition);
        }
    }

    /// 【目标管理】【写入增量】将 tokens 与 seconds 记到 state 内编号 id 的目标，返回结算后的状态。
    fn apply_delta(
        &self,
        state: &mut BuiltinSession,
        id: &str,
        tokens: u64,
        seconds: u64,
    ) -> Option<Status> {
        let mut g = state.tree.current_goal()?;
        if g.goal_id != id || !matches!(g.status, Status::Active | Status::BudgetLimited) {
            return None;
        }
        if tokens != 0 || seconds != 0 {
            g.tokens_used = g.tokens_used.saturating_add(tokens);
            g.time_used_seconds = g.time_used_seconds.saturating_add(seconds);
            if g.remaining_tokens() == Some(0) {
                g.status = Status::BudgetLimited;
            }
            g.updated_at = chrono::Utc::now().timestamp();
            self.save_goal(state, &g);
        }
        Some(g.status)
    }

    /// 【目标管理】【工具结算】记录 turn_id 中 tool_name 的结果 is_error，超预算时只注入一次收尾提示。
    pub async fn on_tool_finished_progress(&self, turn_id: &str, tool_name: &str, is_error: bool) {
        let Ok(mut state) = self.session_lock().await else {
            return;
        };
        let a = &self.inner.accounting;
        if a.current_active_goal_id_for_turn(turn_id).is_none() {
            return;
        }
        a.record_tool_outcome(turn_id, tool_name, is_error);
        self.flush_progress(&mut state, Disposition::KeepActive);
        if let Some(g) = state.tree.current_goal()
            && g.status == Status::BudgetLimited
            && let Some(turn) = &state.active_turn
            && a.mark_budget_limit_reported_if_new(&g.goal_id)
        {
            turn.queues
                .push_steer(QueuedPromptEntry::new(0, build_budget_limit_message(&g)));
        }
    }

    /// 【目标管理】【恢复准入】在当前会话空闲时占位，返回含计划提示的首条消息、队列和取消端；条件不符时返回空。
    pub async fn try_admit_idle_continuation(
        &self,
        update_plan_enabled: bool,
    ) -> Option<(QueuedPromptEntry, Arc<TurnQueues>, watch::Receiver<bool>)> {
        let mut state = self.session_lock().await.ok()?;
        let a = &self.inner.accounting;
        if state.active_turn.is_some()
            || state.manual_compaction_cancel.is_some()
            || state.mode == ExecutionMode::Plan
            || a.is_continuation_deferred()
            || !state.has_goal
        {
            return None;
        }
        self.flush_progress(&mut state, Disposition::ClearActive);
        let mut goal = state.tree.current_goal().filter(|g| g.status.is_active())?;
        if goal.remaining_tokens() == Some(0) {
            goal.status = Status::BudgetLimited;
        } else if goal.continuation.at_limit() {
            goal.status = Status::Paused;
        } else if state.tool_router.get("update_goal").is_none() {
            goal.status = Status::Blocked;
        }
        if !goal.status.is_active() {
            self.stop(&mut state, &mut goal);
            return None;
        }
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let queues = Arc::new(TurnQueues::for_goal(state.goal_epoch));
        state.active_turn = Some(ActiveTurnHandle {
            cancel_tx,
            queues: queues.clone(),
        });
        let plan = update_plan_enabled && state.tool_router.get("update_plan").is_some();
        let entry = QueuedPromptEntry::new(0, build_continuation_message(&goal, plan));
        Some((entry, queues, cancel_rx))
    }

    /// 【目标管理】【暂停执行】在 state 中保存停止后的 goal，撤销在途请求对后续目标的访问。
    pub(super) fn stop(&self, state: &mut BuiltinSession, goal: &mut ThreadGoal) {
        goal.updated_at = chrono::Utc::now().timestamp();
        state.goal_epoch = state.goal_epoch.wrapping_add(1);
        self.accounting().clear_active_goal();
        self.save_goal(state, goal);
    }

    /// 【目标管理】【计划模式】结算 state 的既有执行，停止自动回合；计划对话不推进目标。
    pub(crate) fn suspend_for_plan(&self, state: &mut BuiltinSession) {
        self.flush_progress(state, Disposition::ClearActive);
        self.accounting().clear_current_turn_goal();
        state.goal_epoch = state.goal_epoch.wrapping_add(1);
        if state
            .active_turn
            .as_ref()
            .is_some_and(|turn| turn.queues.automatic_goal)
        {
            state.cancel_active_turn();
        }
    }
    /// 【目标管理】【用户中断】按当前 state 清除自动续行资格，仅暂停正在推进的目标，保留已耗尽的预算。
    pub(crate) fn interrupt(&self, state: &mut BuiltinSession) {
        self.flush_progress(state, Disposition::ClearActive);
        if let Some(mut goal) = state.tree.current_goal().filter(|g| g.status.is_active()) {
            goal.status = Status::Paused;
            self.stop(state, &mut goal);
        }
    }
}

impl BuiltinSession {
    /// 【目标管理】【冷恢复】只对磁盘恢复或分支跳转执行，保留旧进度，以暂停状态等待明确恢复。store 为可选持久化目录。
    pub(crate) fn defer_restored_goal(&mut self, store: &Option<JsonlSessionStore>) {
        self.goal_epoch = self.goal_epoch.wrapping_add(1);
        if let Some(gr) = &self.goal_runtime {
            gr.accounting().clear_active_goal();
        }
        let Some(mut goal) = self.tree.current_goal().filter(|g| g.status.is_active()) else {
            return;
        };
        goal.status = if goal.remaining_tokens() == Some(0) {
            Status::BudgetLimited
        } else {
            Status::Paused
        };
        let message = build_user_goal_event_message(Some(&goal));
        for kind in [
            SessionEntryKind::GoalSnapshot { goal: Some(goal) },
            SessionEntryKind::Message { message },
        ] {
            let entry = self.tree.append(kind);
            persist_entry_best_effort(store, self.file_path.as_deref(), &entry);
        }
    }
}
