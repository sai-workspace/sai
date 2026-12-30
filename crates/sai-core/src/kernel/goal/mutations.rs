//! 【目标管理】【用户变更】在会话锁内统一校验、结算并提交目标，避免客户端命令交错覆盖。

use super::accounting::BudgetLimitedGoalDisposition;
use super::runtime::GoalRuntimeHandle;
use super::steering::{build_objective_updated_message, build_user_goal_event_message};
use crate::acp::{
    AcpEvent, GoalCommandOp as Op, GoalDraft, SessionUpdate, ThreadGoal, ThreadGoalStatus as Status,
};
use crate::kernel::agent::loop_runner::{persist_entry_best_effort, persist_substantive_entry};
use crate::kernel::agent::{BuiltinSession, QueuedPromptEntry};
use crate::kernel::session::{SessionEntryKind, generate_entry_id};
use crate::kernel::tools::exposure::GOAL_TOOLS;

/// 【目标管理】【初始化】使用正文 objective 和预算 budget 构建独立目标，计时与轮次从零开始。
pub(super) fn new_goal(objective: String, budget: Option<u64>) -> ThreadGoal {
    let now = chrono::Utc::now().timestamp();
    ThreadGoal {
        goal_id: format!("goal-{}", generate_entry_id()),
        objective,
        status: Status::Active,
        token_budget: budget,
        tokens_used: 0,
        time_used_seconds: 0,
        created_at: now,
        updated_at: now,
        wake_at: None,
        wake_reason: None,
        continuation: Default::default(),
    }
}

/// 【目标管理】【校验草稿】按 draft 创建或编辑 current，编辑保留原有编号、累计时间和用量。
fn configure(current: Option<ThreadGoal>, draft: GoalDraft) -> Result<ThreadGoal, String> {
    if current.as_ref().map(|g| &g.goal_id) != draft.expected_goal_id.as_ref() {
        return Err("当前目标已变更，请重新打开 /goal".into());
    }
    let objective = draft.objective.trim().to_owned();
    ThreadGoal::validate_objective(&objective)?;
    if draft.token_budget == Some(0) || draft.max_turns == Some(0) {
        return Err("预算和轮次上限必须为正整数".into());
    }
    let mut goal = if draft.replace {
        if !matches!(draft.status, Status::Active | Status::Paused) {
            return Err("新目标只能启动或保存为暂停状态".into());
        }
        new_goal(objective, draft.token_budget)
    } else {
        let mut goal = current.ok_or("当前会话尚无目标")?;
        if draft.status != goal.status
            && !(goal.status.is_terminal() && draft.status == Status::Active)
        {
            return Err("目标状态已变更，请刷新后编辑或单独恢复目标".into());
        }
        goal.objective = objective;
        goal.token_budget = draft.token_budget;
        goal
    };
    goal.continuation.max_turns = draft.max_turns;
    goal.status = draft.status;
    Ok(goal)
}

/// 【目标管理】【状态转换】校验 op 的适用范围并返回新快照，None 表示清空。
fn transition(current: Option<ThreadGoal>, op: Op) -> Result<Option<ThreadGoal>, String> {
    let id = current.as_ref().map(|g| g.goal_id.clone());
    let mut goal = match op {
        Op::Control { goal_id, status } => {
            if id.as_ref() != Some(&goal_id) {
                return Err("目标已更换，请重新确认操作".into());
            }
            return transition(current, status.map_or(Op::Clear, Op::UpdateStatus));
        }
        Op::Clear => return Ok(None),
        Op::Configure(draft) => configure(current, draft)?,
        Op::Set {
            objective,
            token_budget,
        } => {
            if current
                .as_ref()
                .is_some_and(|g| g.status != Status::Complete)
            {
                return Err("已有未完成目标，请使用 /goal edit 或确认替换".into());
            }
            configure(
                current,
                GoalDraft {
                    expected_goal_id: id,
                    replace: true,
                    objective,
                    token_budget,
                    max_turns: None,
                    status: Status::Active,
                },
            )?
        }
        Op::Edit {
            objective,
            token_budget,
            status,
        } => {
            let max_turns = current.as_ref().and_then(|g| g.continuation.max_turns);
            configure(
                current,
                GoalDraft {
                    expected_goal_id: id,
                    replace: false,
                    objective,
                    token_budget,
                    max_turns,
                    status,
                },
            )?
        }
        Op::UpdateStatus(status) => {
            let mut g = current.ok_or("当前会话尚无目标")?;
            if status == Status::Active && g.remaining_tokens() == Some(0) {
                return Err("预算已用尽，请通过 /goal edit 调高预算".into());
            }
            if super::display::toggle(g.status) != Some(status)
                && !(g.status == Status::Sleeping && status == Status::Paused)
            {
                return Err("当前状态不支持此操作，请使用 /goal 查看".into());
            }
            if status == Status::Active {
                g.continuation.run_turns = 0;
            }
            g.status = status;
            g
        }
        Op::Sleep {
            wake_at,
            wake_reason,
        } => {
            let mut g = current.ok_or("当前会话尚无目标")?;
            if !g.status.is_active() {
                return Err("只有执行中的目标可以休眠".into());
            }
            g.status = Status::Sleeping;
            g.wake_at = wake_at;
            g.wake_reason = wake_reason;
            g
        }
    };
    if goal.remaining_tokens() == Some(0) {
        goal.status = Status::BudgetLimited;
    } else if goal.status.is_active() && goal.continuation.at_limit() {
        goal.status = Status::Paused;
    }
    if goal.status != Status::Sleeping {
        goal.wake_at = None;
        goal.wake_reason = None;
    }
    goal.updated_at = chrono::Utc::now().timestamp();
    Ok(Some(goal))
}

impl GoalRuntimeHandle {
    /// 【目标管理】【用户指令】按 op 结算原目标并广播新状态，失败返回校验错误，不重置审计记录。
    pub async fn apply_external_goal_op(&self, op: Op) -> Result<Option<ThreadGoal>, String> {
        let mut state = self.session_lock().await?;
        self.flush_progress(&mut state, BudgetLimitedGoalDisposition::ClearActive);
        let previous = state.tree.current_goal();
        let next = transition(previous.clone(), op)?;
        let changed = next.as_ref().is_some_and(|g| {
            previous
                .as_ref()
                .is_none_or(|old| old.objective != g.objective || old.goal_id != g.goal_id)
        });
        self.commit_external(&mut state, next.as_ref(), changed);
        Ok(next)
    }

    /// 【目标管理】【提交变更】将目标 next 写入 state，changed 表示正文或目标身份已变化；仅空闲时请求续行。
    pub(super) fn commit_external(
        &self,
        state: &mut BuiltinSession,
        next: Option<&ThreadGoal>,
        changed: bool,
    ) {
        // 1. 【目标管理】【保存快照】首次明确设置目标才物化会话，清空时回收工具可见性
        state.goal_epoch = state.goal_epoch.wrapping_add(1);
        let entry = state.tree.append(SessionEntryKind::GoalSnapshot {
            goal: next.cloned(),
        });
        if let Some(goal) = next {
            let created = persist_substantive_entry(self.store(), state, &entry);
            self.publish_title(state, &goal.objective, created);
        } else {
            persist_entry_best_effort(self.store(), state.file_path.as_deref(), &entry);
            let loaded = &mut state.tool_visibility.loaded_tools;
            let count = loaded.len();
            loaded.retain(|n| !GOAL_TOOLS.contains(&n.as_str()));
            if count != loaded.len() {
                let entry = state.tree.append(SessionEntryKind::ToolVisibility {
                    visibility: state.tool_visibility.clone(),
                });
                persist_entry_best_effort(self.store(), state.file_path.as_deref(), &entry);
            }
        }
        state.sync_goal_state(self.tools());
        // 2. 【目标管理】【更新计费】编辑和恢复不追溯普通对话的用量
        let accounting = self.accounting();
        let active = next.filter(|g| g.status.is_active());
        accounting.reset_audit_counters();
        accounting.set_continuation_deferred(active.is_none());
        if let Some(goal) = active {
            if state
                .active_turn
                .as_ref()
                .is_some_and(|t| *t.cancel_tx.borrow())
                || accounting
                    .mark_current_turn_goal_active(&goal.goal_id)
                    .is_none()
            {
                accounting.mark_idle_goal_active(&goal.goal_id);
            }
        } else {
            accounting.clear_active_goal();
        }
        // 3. 【目标管理】【转向】工具结果尚未配对时只排队；暂停或清空自动回合时显式取消
        let message = match active {
            Some(goal) if changed && state.active_turn.is_some() => {
                build_objective_updated_message(goal)
            }
            _ => build_user_goal_event_message(next),
        };
        if let Some(turn) = &state.active_turn {
            if active.is_none() && turn.queues.automatic_goal {
                state.cancel_active_turn();
            } else if !*turn.cancel_tx.borrow() {
                turn.queues.push_steer(QueuedPromptEntry::new(0, message));
            }
        } else {
            let entry = state.tree.append(SessionEntryKind::Message { message });
            persist_entry_best_effort(self.store(), state.file_path.as_deref(), &entry);
        }
        self.emit_goal_updated(next.cloned());
        if active.is_some() && state.active_turn.is_none() {
            self.notify_idle();
        }
    }

    /// 【目标管理】【广播标题】用 objective 补齐 state 的空标题，created 表示首次写盘并需要刷新会话列表。
    pub(super) fn publish_title(&self, state: &mut BuiltinSession, objective: &str, created: bool) {
        if let Some(title) =
            super::runtime_ops::fill_empty_session_title(state, self.store(), objective)
        {
            let _ = self.event_tx().send(AcpEvent::Update {
                session_id: self.session_id().to_owned(),
                update: SessionUpdate::SessionTitle(title),
            });
        }
        if created && let Some(store) = self.store() {
            let _ = self
                .event_tx()
                .send(AcpEvent::SessionsListed(store.list(None)));
        }
    }
}
