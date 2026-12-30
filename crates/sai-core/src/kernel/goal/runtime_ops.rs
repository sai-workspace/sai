//! 【目标管理】【工具操作】执行模型发起的创建、结束、休眠和定时唤醒。

use crate::acp::{ThreadGoal, ThreadGoalStatus};
use crate::kernel::agent::BuiltinSession;
use crate::kernel::agent::loop_runner::{persist_entry_best_effort, persist_substantive_entry};
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::session::title::build_fallback_title;
use crate::kernel::session::{SessionEntryKind, SessionTitleSource};

use super::accounting::BudgetLimitedGoalDisposition;
use super::runtime::GoalRuntimeHandle;

impl GoalRuntimeHandle {
    /// 【目标管理】【创建目标】使用 objective 与可选 token_budget 创建目标，返回新快照或未完成目标冲突。
    pub async fn create_goal_from_tool(
        &self,
        objective: String,
        token_budget: Option<u64>,
    ) -> Result<ThreadGoal, String> {
        let objective = objective.trim().to_string();
        ThreadGoal::validate_objective(&objective)?;
        if let Some(0) = token_budget {
            return Err("goal token_budget must be positive when provided".into());
        }

        let mut state = self.session_lock().await?;
        if state
            .tree
            .current_goal()
            .is_some_and(|g| g.status != ThreadGoalStatus::Complete)
        {
            return Err(
                "cannot create a new goal because this thread has an unfinished goal".into(),
            );
        }
        let goal = super::mutations::new_goal(objective, token_budget);
        let entry = state.tree.append(SessionEntryKind::GoalSnapshot {
            goal: Some(goal.clone()),
        });
        let created = persist_substantive_entry(self.store(), &mut state, &entry);
        state.sync_goal_state(self.tools());
        self.publish_title(&mut state, &goal.objective, created);
        let a = self.accounting();
        a.reset_audit_counters();
        a.set_continuation_deferred(false);
        if a.mark_current_turn_goal_active(&goal.goal_id).is_none() {
            a.mark_idle_goal_active(&goal.goal_id);
        }
        self.emit_goal_updated(Some(goal.clone()));
        Ok(goal)
    }

    /// 执行来自模型的 `update_goal` 工具请求（严格限制仅允许 `complete`/`blocked`/`paused`，且 `BudgetLimited` 优先于 `paused`）。
    pub async fn update_goal_from_tool(
        &self,
        requested: ThreadGoalStatus,
    ) -> Result<ThreadGoal, String> {
        if !matches!(
            requested,
            ThreadGoalStatus::Complete | ThreadGoalStatus::Blocked | ThreadGoalStatus::Paused
        ) {
            return Err(
                "update_goal can only mark the existing goal complete, blocked, or paused at the user's explicit request; resume, budget-limited, and usage-limited status changes are controlled by the user or system"
                    .into(),
            );
        }

        let mut state = self.session_lock().await?;
        self.flush_progress(&mut state, BudgetLimitedGoalDisposition::KeepActive);
        let mut goal = state
            .tree
            .current_goal()
            .ok_or("no goal exists for this thread")?;
        if goal.status == ThreadGoalStatus::BudgetLimited {
            return Ok(goal);
        }
        if !goal.status.is_active() {
            return Err("only an active goal can be updated".into());
        }
        if requested == ThreadGoalStatus::Blocked && self.accounting().audit_turns() < 3 {
            return Err("Confirm the same obstacle on at least three consecutive goal turns before reporting blocked. Try safe alternatives first.".into());
        }
        goal.status = requested;
        self.stop(&mut state, &mut goal);
        Ok(goal)
    }

    /// 执行来自模型的 `schedule_wake` 工具请求：将当前活跃目标置入 `Sleeping` 态并登记唤醒时刻与等待原因。
    ///
    /// 参数:
    /// - `wake_at_ms`: 计划唤醒的 Unix 毫秒时间戳
    /// - `reason`: 休眠等待原因说明
    ///
    /// 返回:
    /// - 更新后的 [`ThreadGoal`] 快照
    pub async fn sleep_goal_from_tool(
        &self,
        wake_at_ms: i64,
        reason: String,
    ) -> Result<ThreadGoal, String> {
        let trimmed_reason = reason.trim().to_string();
        if trimmed_reason.is_empty() {
            return Err("wake reason must not be empty".into());
        }
        let mut state = self.session_lock().await?;
        self.flush_progress(&mut state, BudgetLimitedGoalDisposition::ClearActive);
        let mut goal = state
            .tree
            .current_goal()
            .ok_or("no goal exists for this thread")?;
        if !goal.status.is_active() {
            return Err("only an active goal can sleep".into());
        }
        goal.status = ThreadGoalStatus::Sleeping;
        goal.wake_at = Some(wake_at_ms);
        goal.wake_reason = Some(trimmed_reason);
        self.stop(&mut state, &mut goal);
        Ok(goal)
    }

    /// 若当前目标处于 `Sleeping` 且已到达 `wake_at`，则自动唤醒回 `Active` 并触发续跑调度。
    ///
    /// 参数:
    /// - `now_epoch_ms`: 当前 UTC 毫秒时间戳
    ///
    /// 返回:
    /// - 发生唤醒时返回 `Ok(Some(ThreadGoal))`，未到期或非休眠态返回 `Ok(None)`
    pub async fn wake_sleeping_goal_if_due(
        &self,
        now_epoch_ms: i64,
    ) -> Result<Option<ThreadGoal>, String> {
        // 1. 【目标管理】【到期复核】在同一临界区读取当前分支并更新快照，不能复活已清除或暂停的目标
        let mut guard = self.session_lock().await?;
        if guard.active_turn.is_some()
            || guard.manual_compaction_cancel.is_some()
            || guard.mode == crate::kernel::agent::hooks::ExecutionMode::Plan
            || self.accounting().current_turn_id().is_some()
        {
            return Ok(None);
        }
        let Some(mut goal) = guard
            .tree
            .current_goal()
            .filter(|goal| crate::kernel::personal::is_sleeping_goal_due(goal, now_epoch_ms))
        else {
            return Ok(None);
        };
        // 2. 【目标管理】【恢复执行】预算耗尽直接停机，正常目标仍经空闲队列申请执行
        goal.status = if goal.token_budget.is_some_and(|b| goal.tokens_used >= b) {
            ThreadGoalStatus::BudgetLimited
        } else if goal.continuation.at_limit() {
            ThreadGoalStatus::Paused
        } else {
            ThreadGoalStatus::Active
        };
        goal.wake_at = None;
        goal.wake_reason = None;
        goal.updated_at = now_epoch_ms.div_euclid(1000);
        guard.goal_epoch = guard.goal_epoch.wrapping_add(1);
        if goal.status.is_active() {
            self.accounting().set_continuation_deferred(false);
            self.accounting().mark_idle_goal_active(&goal.goal_id);
        }
        self.save_goal(&mut guard, &goal);
        if goal.status == ThreadGoalStatus::Active {
            self.notify_idle();
        }
        Ok(Some(goal))
    }
}

/// 当会话尚无标题时，按 Codex 逻辑自动截取目标首行作为会话标题。
pub(super) fn fill_empty_session_title(
    guard: &mut BuiltinSession,
    store: &Option<JsonlSessionStore>,
    objective: &str,
) -> Option<String> {
    if !guard.tree.derived_title().is_empty() {
        return None;
    }
    let title = build_fallback_title(objective);
    if title.is_empty() {
        return None;
    }
    let info = guard.tree.append(SessionEntryKind::SessionInfo {
        title: title.clone(),
        source: Some(SessionTitleSource::Fallback),
    });
    persist_entry_best_effort(store, guard.file_path.as_deref(), &info);
    Some(title)
}
