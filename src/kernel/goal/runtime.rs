//! 【内置内核】【Goal 协调运行时】负责目标状态持久化读写、增量入账与预算截断 steering、
//! 熔断停机、外部 `/goal` 指令处理、会话恢复以及线程空闲自动续跑调度。
//!
//! 严格锁序（严禁颠倒）：
//! `goal_state_lock` -> `progress_accounting_lock` -> `BuiltinSession` -> `GoalAccountingState::inner`。

use std::sync::Arc;

use tokio::sync::{Mutex as AsyncMutex, Semaphore, SemaphorePermit, mpsc, watch};

use crate::acp::{AcpEvent, GoalCommandOp, SessionUpdate, ThreadGoal, ThreadGoalStatus};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::loop_runner::persist_entry_best_effort;
use crate::kernel::agent::{ActiveTurnHandle, BuiltinSession, QueuedPromptEntry, TurnQueues};
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::session::{SessionEntryKind, generate_entry_id};

use super::accounting::{
    ActiveGoalStopReason, BudgetLimitedGoalDisposition, GoalAccountingState,
};
use super::steering::{
    build_budget_limit_message, build_continuation_message, build_objective_updated_message,
    build_user_goal_event_message,
};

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
    session: Arc<AsyncMutex<BuiltinSession>>,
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
        store: Option<JsonlSessionStore>,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
        goal_idle_tx: mpsc::UnboundedSender<String>,
    ) -> Self {
        Self {
            inner: Arc::new(GoalRuntimeInner {
                session_id,
                session,
                store,
                event_tx,
                goal_idle_tx,
                accounting: Arc::new(GoalAccountingState::default()),
                goal_state_lock: Semaphore::new(1),
            }),
        }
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

    /// 读取当前会话树最新持久化的 Goal 快照。
    pub async fn current_goal(&self) -> Option<ThreadGoal> {
        let guard = self.inner.session.lock().await;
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
                // 恢复刚打开的历史会话默认先延后自动续跑，直到用户发消息或显式 /goal resume，防止意外自启动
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

        self.inner.accounting.mark_progress_accounted(
            turn_id,
            &snapshot,
            goal.status,
            disposition,
        );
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
        let Some(accounting_goal_id) = self.inner.accounting.current_active_goal_id_for_turn(turn_id)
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
            let mut guard = self.inner.session.lock().await;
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

    /// 执行来自模型的 `create_goal` 工具请求（存在未完成目标时拒绝，允许替换 `Complete`/`BudgetLimited`）。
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

        let _permit = self.goal_state_permit().await?;
        let now = chrono::Utc::now().timestamp();
        let (goal, maybe_title) = {
            let mut guard = self.inner.session.lock().await;
            if let Some(existing) = guard.tree.build_context().goal
                && !existing.status.is_terminal()
            {
                return Err(
                    "cannot create a new goal because this thread has an unfinished goal; complete the existing goal first"
                        .into(),
                );
            }
            let goal = ThreadGoal {
                goal_id: format!("goal-{}", generate_entry_id()),
                objective: objective.clone(),
                status: ThreadGoalStatus::Active,
                token_budget,
                tokens_used: 0,
                time_used_seconds: 0,
                created_at: now,
                updated_at: now,
            };
            let entry = guard.tree.append(SessionEntryKind::GoalSnapshot {
                goal: Some(goal.clone()),
            });
            persist_entry_best_effort(&self.inner.store, guard.file_path.as_deref(), &entry);
            let title = fill_empty_session_title(&mut guard, &self.inner.store, &objective);
            (goal, title)
        };

        self.inner.accounting.set_continuation_deferred(false);
        self.inner.accounting.reset_audit_counters();
        if self
            .inner
            .accounting
            .mark_current_turn_goal_active(goal.goal_id.clone())
            .is_none()
        {
            self.inner
                .accounting
                .mark_idle_goal_active(goal.goal_id.clone());
        }
        if let Some(title) = maybe_title {
            let _ = self.inner.event_tx.send(AcpEvent::Update {
                session_id: self.inner.session_id.clone(),
                update: SessionUpdate::SessionTitle(title),
            });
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

        let _permit = self.goal_state_permit().await?;
        if let Some(turn_id) = self.inner.accounting.current_turn_id() {
            let _ = self
                .account_active_goal_progress(&turn_id, BudgetLimitedGoalDisposition::ClearActive)
                .await;
        } else {
            let _ = self
                .account_idle_goal_progress(BudgetLimitedGoalDisposition::ClearActive)
                .await;
        }

        let goal = {
            let mut guard = self.inner.session.lock().await;
            let Some(mut goal) = guard.tree.build_context().goal else {
                return Err("no goal exists for this thread".into());
            };
            // Codex 契约：BudgetLimited 优先级高于 paused（但若模型已验证目标完成则允许升为 Complete）
            let final_status = if goal.status == ThreadGoalStatus::BudgetLimited
                && requested == ThreadGoalStatus::Paused
            {
                ThreadGoalStatus::BudgetLimited
            } else {
                requested
            };
            goal.status = final_status;
            goal.updated_at = chrono::Utc::now().timestamp();
            let entry = guard.tree.append(SessionEntryKind::GoalSnapshot {
                goal: Some(goal.clone()),
            });
            persist_entry_best_effort(&self.inner.store, guard.file_path.as_deref(), &entry);
            goal
        };

        self.inner.accounting.clear_active_goal();
        self.emit_goal_updated(Some(goal.clone()));
        Ok(goal)
    }

    /// 执行来自用户或 TUI 的结构化 `/goal` 操作（创建 / 编辑 / 暂停 / 恢复 / 清空）。
    pub async fn apply_external_goal_op(&self, op: GoalCommandOp) -> Result<Option<ThreadGoal>, String> {
        let _permit = self.goal_state_permit().await?;

        // 1. 变更前先结算旧进度，避免旧目标消耗混入新目标
        self.inner.accounting.reset_audit_counters();
        if let Some(turn_id) = self.inner.accounting.current_turn_id() {
            let _ = self
                .account_active_goal_progress(&turn_id, BudgetLimitedGoalDisposition::ClearActive)
                .await;
        } else {
            let _ = self
                .account_idle_goal_progress(BudgetLimitedGoalDisposition::ClearActive)
                .await;
        }

        let now = chrono::Utc::now().timestamp();
        match op {
            GoalCommandOp::Set {
                objective,
                token_budget,
            } => {
                let objective = objective.trim().to_string();
                ThreadGoal::validate_objective(&objective)?;
                if let Some(0) = token_budget {
                    return Err("目标 Token 预算必须为正整数".into());
                }
                let (goal, maybe_title, has_active_turn) = {
                    let mut guard = self.inner.session.lock().await;
                    let goal = ThreadGoal {
                        goal_id: format!("goal-{}", generate_entry_id()),
                        objective: objective.clone(),
                        status: ThreadGoalStatus::Active,
                        token_budget,
                        tokens_used: 0,
                        time_used_seconds: 0,
                        created_at: now,
                        updated_at: now,
                    };
                    let snap = guard.tree.append(SessionEntryKind::GoalSnapshot {
                        goal: Some(goal.clone()),
                    });
                    persist_entry_best_effort(&self.inner.store, guard.file_path.as_deref(), &snap);
                    let ev_msg = guard.tree.append(SessionEntryKind::Message {
                        message: build_user_goal_event_message(Some(&goal)),
                    });
                    persist_entry_best_effort(&self.inner.store, guard.file_path.as_deref(), &ev_msg);
                    let title = fill_empty_session_title(&mut guard, &self.inner.store, &objective);
                    let running = guard.active_turn.is_some();
                    (goal, title, running)
                };
                self.inner.accounting.set_continuation_deferred(false);
                if has_active_turn {
                    let _ = self
                        .inner
                        .accounting
                        .mark_current_turn_goal_active(goal.goal_id.clone());
                    self.inject_active_turn_steering(build_objective_updated_message(&goal))
                        .await;
                } else {
                    self.inner
                        .accounting
                        .mark_idle_goal_active(goal.goal_id.clone());
                }
                if let Some(title) = maybe_title {
                    let _ = self.inner.event_tx.send(AcpEvent::Update {
                        session_id: self.inner.session_id.clone(),
                        update: SessionUpdate::SessionTitle(title),
                    });
                }
                self.emit_goal_updated(Some(goal.clone()));
                if !has_active_turn {
                    self.notify_idle();
                }
                Ok(Some(goal))
            }
            GoalCommandOp::Edit {
                objective,
                token_budget,
                status,
            } => {
                let objective = objective.trim().to_string();
                ThreadGoal::validate_objective(&objective)?;
                if let Some(0) = token_budget {
                    return Err("目标 Token 预算必须为正整数".into());
                }
                let (goal, objective_changed, has_active_turn) = {
                    let mut guard = self.inner.session.lock().await;
                    let mut goal = guard
                        .tree
                        .build_context()
                        .goal
                        .ok_or_else(|| "当前会话尚无目标，请先使用 `/goal <目标>` 创建".to_string())?;
                    let changed = goal.objective != objective;
                    goal.objective = objective;
                    goal.token_budget = token_budget;
                    // 若原处于 BudgetLimited 但用户调高或清空预算，允许恢复 Active
                    goal.status = if status == ThreadGoalStatus::Active
                        && goal
                            .token_budget
                            .is_some_and(|b| goal.tokens_used >= b)
                    {
                        ThreadGoalStatus::BudgetLimited
                    } else {
                        status
                    };
                    goal.updated_at = now;
                    let snap = guard.tree.append(SessionEntryKind::GoalSnapshot {
                        goal: Some(goal.clone()),
                    });
                    persist_entry_best_effort(&self.inner.store, guard.file_path.as_deref(), &snap);
                    let ev_msg = guard.tree.append(SessionEntryKind::Message {
                        message: build_user_goal_event_message(Some(&goal)),
                    });
                    persist_entry_best_effort(&self.inner.store, guard.file_path.as_deref(), &ev_msg);
                    (goal, changed, guard.active_turn.is_some())
                };
                match goal.status {
                    ThreadGoalStatus::Active => {
                        self.inner.accounting.set_continuation_deferred(false);
                        if has_active_turn {
                            let _ = self
                                .inner
                                .accounting
                                .mark_current_turn_goal_active(goal.goal_id.clone());
                            if objective_changed {
                                self.inject_active_turn_steering(build_objective_updated_message(
                                    &goal,
                                ))
                                .await;
                            }
                        } else {
                            self.inner
                                .accounting
                                .mark_idle_goal_active(goal.goal_id.clone());
                        }
                    }
                    _ => self.inner.accounting.clear_active_goal(),
                }
                self.emit_goal_updated(Some(goal.clone()));
                if goal.status == ThreadGoalStatus::Active && !has_active_turn {
                    self.notify_idle();
                }
                Ok(Some(goal))
            }
            GoalCommandOp::UpdateStatus(target_status) => {
                let (goal, has_active_turn) = {
                    let mut guard = self.inner.session.lock().await;
                    let mut goal = guard
                        .tree
                        .build_context()
                        .goal
                        .ok_or_else(|| "当前会话尚无目标".to_string())?;
                    if target_status == ThreadGoalStatus::Active
                        && goal.status == ThreadGoalStatus::BudgetLimited
                        && goal
                            .token_budget
                            .is_some_and(|b| goal.tokens_used >= b)
                    {
                        return Err(
                            "该目标已耗尽 Token 预算，请先通过 `/goal edit` 调高预算或开启新目标"
                                .into(),
                        );
                    }
                    goal.status = target_status;
                    goal.updated_at = now;
                    let snap = guard.tree.append(SessionEntryKind::GoalSnapshot {
                        goal: Some(goal.clone()),
                    });
                    persist_entry_best_effort(&self.inner.store, guard.file_path.as_deref(), &snap);
                    let ev_msg = guard.tree.append(SessionEntryKind::Message {
                        message: build_user_goal_event_message(Some(&goal)),
                    });
                    persist_entry_best_effort(&self.inner.store, guard.file_path.as_deref(), &ev_msg);
                    (goal, guard.active_turn.is_some())
                };
                match goal.status {
                    ThreadGoalStatus::Active => {
                        self.inner.accounting.set_continuation_deferred(false);
                        self.inner.accounting.reset_audit_counters();
                        if has_active_turn {
                            let _ = self
                                .inner
                                .accounting
                                .mark_current_turn_goal_active(goal.goal_id.clone());
                        } else {
                            self.inner
                                .accounting
                                .mark_idle_goal_active(goal.goal_id.clone());
                        }
                    }
                    ThreadGoalStatus::Paused => {
                        self.inner.accounting.set_continuation_deferred(true);
                        self.inner.accounting.clear_active_goal();
                    }
                    _ => {
                        self.inner.accounting.clear_active_goal();
                    }
                }
                self.emit_goal_updated(Some(goal.clone()));
                if goal.status == ThreadGoalStatus::Active && !has_active_turn {
                    self.notify_idle();
                }
                Ok(Some(goal))
            }
            GoalCommandOp::Clear => {
                {
                    let mut guard = self.inner.session.lock().await;
                    let snap = guard
                        .tree
                        .append(SessionEntryKind::GoalSnapshot { goal: None });
                    persist_entry_best_effort(&self.inner.store, guard.file_path.as_deref(), &snap);
                    let ev_msg = guard.tree.append(SessionEntryKind::Message {
                        message: build_user_goal_event_message(None),
                    });
                    persist_entry_best_effort(&self.inner.store, guard.file_path.as_deref(), &ev_msg);
                }
                self.inner.accounting.set_continuation_deferred(false);
                self.inner.accounting.clear_active_goal();
                self.emit_goal_updated(None);
                Ok(None)
            }
        }
    }

    /// 线程空闲时在原子锁保护下检查是否应启动下一轮自动续跑；若满足则直接占位并返回待执行载荷。
    pub async fn try_admit_idle_continuation(
        &self,
        update_plan_enabled: bool,
    ) -> Option<(QueuedPromptEntry, Arc<TurnQueues>, watch::Receiver<bool>)> {
        let _permit = self.goal_state_permit().await.ok()?;

        // 若上次被人工打断延后，先收敛可能遗留的空中断计数并停止自动拉起
        if let Some(interrupted_id) = self.inner.accounting.interrupted_turn_id() {
            self.inner.accounting.finish_turn(&interrupted_id);
        }
        if self.inner.accounting.is_continuation_deferred() {
            return None;
        }

        let mut guard = self.inner.session.lock().await;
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
        // 预算兜底检查：若已达到预算，不再启动新一轮续跑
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
        let entry = QueuedPromptEntry {
            prompt_id: 0,
            message: build_continuation_message(&goal, update_plan_enabled),
        };
        Some((entry, queues, cancel_rx))
    }

    /// 往正在运行的回合注入一条即时 steering 消息（预算耗尽或中途改目标时调用）。
    pub async fn inject_active_turn_steering(&self, message: crate::kernel::ai::LlmMessage) {
        let guard = self.inner.session.lock().await;
        if let Some(turn) = &guard.active_turn {
            turn.queues.push_steer(QueuedPromptEntry {
                prompt_id: 0,
                message,
            });
        }
    }

    async fn apply_progress_delta(
        &self,
        expected_goal_id: &str,
        token_delta: u64,
        time_delta_seconds: u64,
    ) -> Option<(ThreadGoal, bool)> {
        let mut guard = self.inner.session.lock().await;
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

    fn emit_goal_updated(&self, goal: Option<ThreadGoal>) {
        let _ = self.inner.event_tx.send(AcpEvent::Update {
            session_id: self.inner.session_id.clone(),
            update: SessionUpdate::GoalUpdated(goal),
        });
    }
}

/// 当会话尚无标题时，按 Codex 逻辑自动截取目标首行作为会话标题。
fn fill_empty_session_title(
    guard: &mut BuiltinSession,
    store: &Option<JsonlSessionStore>,
    objective: &str,
) -> Option<String> {
    if !guard.tree.derived_title().is_empty() {
        return None;
    }
    let first_line = objective
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if first_line.is_empty() {
        return None;
    }
    let mut title: String = first_line.chars().take(48).collect();
    if first_line.chars().count() > 48 {
        title.push('…');
    }
    let info = guard.tree.append(SessionEntryKind::SessionInfo {
        title: title.clone(),
    });
    persist_entry_best_effort(store, guard.file_path.as_deref(), &info);
    Some(title)
}
