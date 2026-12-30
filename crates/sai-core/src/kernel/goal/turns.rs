//! 【目标管理】【回合边界】只在会话锁内登记开始与结算，下一回合不能观察到半结算的目标。

use super::accounting::BudgetLimitedGoalDisposition;
use super::runtime::GoalRuntimeHandle;
use crate::acp::{AcpEvent, SessionUpdate, ThreadGoalStatus as Status};
use crate::kernel::agent::{BuiltinSession, hooks::ExecutionMode};

impl GoalRuntimeHandle {
    /// 【目标管理】【开始回合】把 state 当前目标绑定到 id，automatic 只统计已写入续行消息的回合。
    pub(crate) fn begin_turn(&self, state: &mut BuiltinSession, id: &str, automatic: bool) {
        let a = self.accounting();
        a.start_turn(id, state.mode, &Default::default(), automatic);
        if state.mode == ExecutionMode::Plan || !state.has_goal {
            return;
        }
        let Some(mut goal) = state.tree.current_goal().filter(|g| g.status.is_active()) else {
            return;
        };
        a.mark_turn_goal_active(id, &goal.goal_id);
        if !automatic {
            return;
        }
        // 1. 【目标管理】【轮次迁移】旧会话从历史消息还原首次计数，之后只累加快照
        let c = &mut goal.continuation;
        c.round = if c.round == 0 {
            state.tree.active_goal_continuation_round().max(1)
        } else {
            c.round.saturating_add(1)
        };
        c.run_turns = c.run_turns.saturating_add(1);
        self.save_goal(state, &goal);
        // 2. 【目标管理】【回合标记】实时轮次和恢复后的历史编号使用同一计数
        let _ = self.event_tx().send(AcpEvent::Update {
            session_id: self.session_id().into(),
            update: SessionUpdate::GoalTurnStarted {
                round: goal.continuation.round,
                objective: goal.objective,
                tokens_used: goal.tokens_used,
                token_budget: goal.token_budget,
                time_used_seconds: goal.time_used_seconds,
            },
        });
    }

    /// 【目标管理】【回合收尾】按 state、回合 id、结束原因 reason 和配额信号 limited 结算；返回是否应申请下一轮。
    pub(crate) fn finish_turn(
        &self,
        state: &mut BuiltinSession,
        id: &str,
        reason: &str,
        limited: bool,
    ) -> bool {
        let a = self.accounting();
        self.flush_progress(state, BudgetLimitedGoalDisposition::ClearActive);
        let bound = a.current_active_goal_id_for_turn(id);
        if let Some(mut goal) = state
            .tree
            .current_goal()
            .filter(|g| g.status.is_active() && Some(&g.goal_id) == bound.as_ref())
        {
            goal.status = if limited {
                Status::UsageLimited
            } else if reason == "error"
                || a.execution_failure_goal(id).is_some()
                || a.empty_response_goal(id).is_some()
            {
                Status::Blocked
            } else if reason == "cancelled" || goal.continuation.at_limit() {
                Status::Paused
            } else {
                Status::Active
            };
            if !goal.status.is_active() {
                self.stop(state, &mut goal);
            }
        }
        a.finish_turn(id);
        state.has_goal
            && state.mode != ExecutionMode::Plan
            && state
                .tree
                .current_goal()
                .is_some_and(|g| g.status.is_active())
    }
}
