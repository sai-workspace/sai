//! 【内置内核】【Goal 协调运行时】负责目标状态持久化读写、增量入账与预算截断 steering、
//! 熔断停机、会话恢复以及线程空闲自动续跑调度。
//!
//! 严格锁序（严禁颠倒）：
//! `goal_state_lock` -> `progress_accounting_lock` -> `BuiltinSession` -> `GoalAccountingState::inner`。

use std::sync::{Arc, Weak};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, Semaphore, SemaphorePermit, mpsc, watch};

use crate::acp::{AcpEvent, SessionUpdate, ThreadGoal, ThreadGoalStatus};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::loop_runner::persist_entry_best_effort;
use crate::kernel::agent::{ActiveTurnHandle, BuiltinSession, QueuedPromptEntry, TurnQueues};
use crate::kernel::session::SessionEntryKind;
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::tools::ToolRegistry;

use super::accounting::{ActiveGoalStopReason, BudgetLimitedGoalDisposition, GoalAccountingState};
use super::steering::{build_budget_limit_message, build_continuation_message};

/// 进度入账后的最新目标快照。
#[derive(Debug, Clone)]
pub struct AccountedGoalProgress {
    pub goal: ThreadGoal,
}

/// 单个内置会话持有的 Goal 运行时句柄（挂在 `BuiltinSession` 与 `ToolContext` 上共享）。
#[derive(Clone)]
pub struct GoalRuntimeHandle {
    inner: Arc<GoalRuntimeInner>,
}

struct GoalRuntimeInner {
    session_id: String,
    session: Weak<AsyncMutex<BuiltinSession>>,
    tools: Arc<ToolRegistry>,
    store: Option<JsonlSessionStore>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
    goal_idle_tx: mpsc::UnboundedSender<String>,
    accounting: Arc<GoalAccountingState>,
    goal_state_lock: Semaphore,
}

impl std::fmt::Debug for GoalRuntimeHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoalRuntimeHandle")
            .field("session_id", &self.inner.session_id)
            .finish_non_exhaustive()
    }
}

impl GoalRuntimeHandle {
    /// 构造并绑定至目标会话的 `GoalRuntimeHandle`。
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
                accounting: Arc::new(GoalAccountingState::default()),
                goal_state_lock: Semaphore::new(1),
            }),
        }
    }

    pub(super) fn tools(&self) -> &ToolRegistry {
        &self.inner.tools
    }

    pub fn accounting(&self) -> Arc<GoalAccountingState> {
        Arc::clone(&self.inner.accounting)
    }

    pub async fn goal_state_permit(&self) -> Result<SemaphorePermit<'_>, String> {
        self.inner
            .goal_state_lock
            .acquire()
            .await
            .map_err(|err| err.to_string())
    }

    /// 【目标管理】【获取会话】仅在操作期间持有强引用，返回会话锁或已关闭错误。
    pub(super) async fn session_lock(&self) -> Result<OwnedMutexGuard<BuiltinSession>, String> {
        let session = self
            .inner
            .session
            .upgrade()
            .ok_or_else(|| "目标所属会话已关闭".to_owned())?;
        Ok(session.lock_owned().await)
    }

    pub(super) fn store(&self) -> &Option<JsonlSessionStore> {
        &self.inner.store
    }

    pub(super) fn event_tx(&self) -> &mpsc::UnboundedSender<AcpEvent> {
        &self.inner.event_tx
    }

    pub(super) fn session_id(&self) -> &str {
        &self.inner.session_id
    }

    /// 读取当前会话树最新持久化的 Goal 快照。
    pub async fn current_goal(&self) -> Option<ThreadGoal> {
        let guard = self.session_lock().await.ok()?;
        guard.tree.build_context().goal
    }

    /// 通知外层内核调度循环当前会话已回到空闲态，尝试触发自动续跑。
    pub fn notify_idle(&self) {
        let _ = self.inner.goal_idle_tx.send(self.inner.session_id.clone());
    }

    /// 恢复历史会话时同步激活态内存账本（对应 Codex `restore_after_resume`）。
    pub async fn restore_after_resume(&self) {
        match self.current_goal().await {
            Some(goal) if goal.status == ThreadGoalStatus::Active => {
                self.inner.accounting.mark_idle_goal_active(goal.goal_id);
                self.inner.accounting.set_continuation_deferred(true);
            }
            _ => self.inner.accounting.clear_active_goal(),
        }
    }

    /// 将当前在途回合积累的增量 Token 与墙钟耗时入账至持久化 `GoalSnapshot`，并检查预算上限。
    pub async fn account_active_goal_progress(
        &self,
        turn_id: &str,
        disposition: BudgetLimitedGoalDisposition,
    ) -> Result<Option<AccountedGoalProgress>, String> {
        let _permit = self
            .inner
            .accounting
            .progress_accounting_permit()
            .await
            .map_err(|err| err.to_string())?;
        let Some(snapshot) = self.inner.accounting.progress_snapshot(turn_id) else {
            return Ok(None);
        };

        let updated = self
            .apply_progress_delta(
                &snapshot.expected_goal_id,
                snapshot.token_delta,
                snapshot.time_delta_seconds,
            )
            .await;

        let Some((goal, persisted_change)) = updated else {
            self.inner.accounting.clear_active_goal();
            return Ok(None);
        };

        self.inner
            .accounting
            .mark_progress_accounted(turn_id, &snapshot, goal.status, disposition);
        if persisted_change {
            self.emit_goal_updated(Some(goal.clone()));
        }
        Ok(Some(AccountedGoalProgress { goal }))
    }

    /// 工具执行结束后立即增量入账；若刚触及预算上限则当场向在途回合注入 `budget_limit` steering。
    pub async fn on_tool_finished_progress(&self, turn_id: &str, tool_name: &str, is_error: bool) {
        self.inner
            .accounting
            .record_tool_outcome(turn_id, tool_name, is_error);
        if tool_name == "update_goal" {
            return;
        }
        let Ok(Some(progress)) = self
            .account_active_goal_progress(turn_id, BudgetLimitedGoalDisposition::KeepActive)
            .await
        else {
            return;
        };
        if progress.goal.status != ThreadGoalStatus::BudgetLimited {
            return;
        }
        if !self
            .inner
            .accounting
            .mark_budget_limit_reported_if_new(&progress.goal.goal_id)
        {
            return;
        }
        self.inject_active_turn_steering(build_budget_limit_message(&progress.goal))
            .await;
    }

    /// 将线程空闲期积累的子代理消耗与墙钟耗时入账。
    pub async fn account_idle_goal_progress(
        &self,
        disposition: BudgetLimitedGoalDisposition,
    ) -> Result<Option<AccountedGoalProgress>, String> {
        let _permit = self
            .inner
            .accounting
            .progress_accounting_permit()
            .await
            .map_err(|err| err.to_string())?;
        let Some(snapshot) = self.inner.accounting.idle_progress_snapshot() else {
            return Ok(None);
        };
        let updated = self
            .apply_progress_delta(
                &snapshot.expected_goal_id,
                snapshot.token_delta,
                snapshot.time_delta_seconds,
            )
            .await;
        let Some((goal, persisted_change)) = updated else {
            self.inner.accounting.clear_active_goal();
            return Ok(None);
        };
        self.inner
            .accounting
            .mark_idle_progress_accounted(&snapshot, goal.status, disposition);
        if persisted_change {
            self.emit_goal_updated(Some(goal.clone()));
        }
        Ok(Some(AccountedGoalProgress { goal }))
    }

    /// 命中硬熔断（报错 / 限流 / 连续 3 轮执行失败 / 连续 3 轮空回复）时结账并停机。
    pub async fn stop_active_goal_for_turn(
        &self,
        turn_id: &str,
        reason: ActiveGoalStopReason,
    ) -> Result<(), String> {
        let _goal_permit = self.goal_state_permit().await?;
        let Some(accounting_goal_id) = self
            .inner
            .accounting
            .current_active_goal_id_for_turn(turn_id)
        else {
            return Ok(());
        };
        let (target_status, expected_goal_id) = match reason {
            ActiveGoalStopReason::TurnError => (ThreadGoalStatus::Blocked, None),
            ActiveGoalStopReason::UsageLimit => (ThreadGoalStatus::UsageLimited, None),
            ActiveGoalStopReason::ExecutionUnavailable { expected_goal_id } => {
                if accounting_goal_id != expected_goal_id {
                    return Ok(());
                }
                (ThreadGoalStatus::Blocked, Some(expected_goal_id))
            }
            ActiveGoalStopReason::EmptyResponse => {
                let Some(expected_goal_id) = self.inner.accounting.empty_response_goal(turn_id)
                else {
                    return Ok(());
                };
                if accounting_goal_id != expected_goal_id {
                    return Ok(());
                }
                (ThreadGoalStatus::Blocked, Some(expected_goal_id))
            }
        };

        let _ = self
            .account_active_goal_progress(turn_id, BudgetLimitedGoalDisposition::ClearActive)
            .await;

        let updated_goal = {
            let mut guard = self.session_lock().await?;
            let Some(mut goal) = guard.tree.build_context().goal else {
                self.inner.accounting.clear_active_goal();
                return Ok(());
            };
            if expected_goal_id
                .as_deref()
                .is_some_and(|exp| goal.goal_id != exp)
            {
                return Ok(());
            }
            let can_stop = goal.status == ThreadGoalStatus::Active
                || (goal.status == ThreadGoalStatus::BudgetLimited
                    && target_status == ThreadGoalStatus::UsageLimited);
            if !can_stop {
                self.inner.accounting.clear_active_goal();
                return Ok(());
            }
            goal.status = target_status;
            goal.updated_at = chrono::Utc::now().timestamp();
            let entry = guard.tree.append(SessionEntryKind::GoalSnapshot {
                goal: Some(goal.clone()),
            });
            persist_entry_best_effort(&self.inner.store, guard.file_path.as_deref(), &entry);
            goal
        };

        self.inner.accounting.clear_active_goal();
        self.emit_goal_updated(Some(updated_goal));
        Ok(())
    }

    /// 线程空闲时在原子锁保护下检查是否应启动下一轮自动续跑；若满足则直接占位并返回待执行载荷。
    pub async fn try_admit_idle_continuation(
        &self,
        update_plan_enabled: bool,
    ) -> Option<(QueuedPromptEntry, Arc<TurnQueues>, watch::Receiver<bool>)> {
        let _permit = self.goal_state_permit().await.ok()?;

        if let Some(interrupted_id) = self.inner.accounting.interrupted_turn_id() {
            self.inner.accounting.finish_turn(&interrupted_id);
        }
        if self.inner.accounting.is_continuation_deferred() {
            return None;
        }

        let mut guard = self.session_lock().await.ok()?;
        if guard.active_turn.is_some() || guard.mode == ExecutionMode::Plan {
            return None;
        }
        let Some(goal) = guard.tree.build_context().goal else {
            self.inner.accounting.clear_active_goal();
            return None;
        };
        if goal.status != ThreadGoalStatus::Active {
            self.inner.accounting.clear_active_goal();
            return None;
        }
        if let Some(budget) = goal.token_budget
            && goal.tokens_used >= budget
        {
            let mut capped = goal;
            capped.status = ThreadGoalStatus::BudgetLimited;
            capped.updated_at = chrono::Utc::now().timestamp();
            let entry = guard.tree.append(SessionEntryKind::GoalSnapshot {
                goal: Some(capped.clone()),
            });
            persist_entry_best_effort(&self.inner.store, guard.file_path.as_deref(), &entry);
            drop(guard);
            self.inner.accounting.clear_active_goal();
            self.emit_goal_updated(Some(capped));
            return None;
        }

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let queues = Arc::new(TurnQueues::default());
        guard.active_turn = Some(ActiveTurnHandle {
            cancel_tx,
            queues: Arc::clone(&queues),
        });
        let entry =
            QueuedPromptEntry::new(0, build_continuation_message(&goal, update_plan_enabled));
        Some((entry, queues, cancel_rx))
    }

    /// 往正在运行的回合注入一条即时 steering 消息（预算耗尽或中途改目标时调用）。
    pub async fn inject_active_turn_steering(&self, message: crate::kernel::ai::LlmMessage) {
        let Ok(guard) = self.session_lock().await else {
            return;
        };
        if let Some(turn) = &guard.active_turn {
            turn.queues.push_steer(QueuedPromptEntry::new(0, message));
        }
    }

    async fn apply_progress_delta(
        &self,
        expected_goal_id: &str,
        token_delta: u64,
        time_delta_seconds: u64,
    ) -> Option<(ThreadGoal, bool)> {
        let mut guard = self.session_lock().await.ok()?;
        let mut goal = guard.tree.build_context().goal?;
        if goal.goal_id != expected_goal_id {
            return None;
        }
        if !matches!(
            goal.status,
            ThreadGoalStatus::Active | ThreadGoalStatus::BudgetLimited
        ) {
            return None;
        }
        if token_delta == 0 && time_delta_seconds == 0 {
            return Some((goal, false));
        }

        goal.tokens_used = goal.tokens_used.saturating_add(token_delta);
        goal.time_used_seconds = goal.time_used_seconds.saturating_add(time_delta_seconds);
        if goal.status == ThreadGoalStatus::Active
            && let Some(budget) = goal.token_budget
            && goal.tokens_used >= budget
        {
            goal.status = ThreadGoalStatus::BudgetLimited;
        }
        goal.updated_at = chrono::Utc::now().timestamp();
        let entry = guard.tree.append(SessionEntryKind::GoalSnapshot {
            goal: Some(goal.clone()),
        });
        persist_entry_best_effort(&self.inner.store, guard.file_path.as_deref(), &entry);
        Some((goal, true))
    }

    pub(super) fn emit_goal_updated(&self, goal: Option<ThreadGoal>) {
        let _ = self.inner.event_tx.send(AcpEvent::Update {
            session_id: self.inner.session_id.clone(),
            update: SessionUpdate::GoalUpdated(goal),
        });
    }
}
