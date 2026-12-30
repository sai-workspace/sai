//! 【内置内核】【Goal 变更操作集】承载模型工具（`create_goal`/`update_goal`）与外部 `/goal`
//! 指令的持久化变更；运行中回合一律走 steering 队列注入事件消息，严禁破坏工具调用/结果邻接与前缀缓存。

use crate::acp::{AcpEvent, GoalCommandOp, SessionUpdate, ThreadGoal, ThreadGoalStatus};
use crate::kernel::agent::BuiltinSession;
use crate::kernel::agent::loop_runner::{persist_entry_best_effort, persist_substantive_entry};
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::session::title::build_fallback_title;
use crate::kernel::session::{SessionEntryKind, SessionTitleSource, generate_entry_id};
use crate::kernel::tools::exposure::GOAL_TOOLS;

use super::accounting::BudgetLimitedGoalDisposition;
use super::runtime::GoalRuntimeHandle;
use super::steering::{build_objective_updated_message, build_user_goal_event_message};

impl GoalRuntimeHandle {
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
        let (goal, maybe_title, just_materialized) = {
            let mut guard = self.session_lock().await?;
            if let Some(existing) = guard.tree.current_goal()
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
                wake_at: None,
                wake_reason: None,
            };
            let entry = guard.tree.append(SessionEntryKind::GoalSnapshot {
                goal: Some(goal.clone()),
            });
            let materialized = persist_substantive_entry(self.store(), &mut guard, &entry);
            guard.sync_goal_state(self.tools());
            let title = fill_empty_session_title(&mut guard, self.store(), &objective);
            (goal, title, materialized)
        };

        self.accounting().set_continuation_deferred(false);
        self.accounting().reset_audit_counters();
        if self
            .accounting()
            .mark_current_turn_goal_active(goal.goal_id.clone())
            .is_none()
        {
            self.accounting()
                .mark_idle_goal_active(goal.goal_id.clone());
        }
        if let Some(title) = maybe_title {
            let _ = self.event_tx().send(AcpEvent::Update {
                session_id: self.session_id().to_string(),
                update: SessionUpdate::SessionTitle(title),
            });
        }
        if just_materialized && let Some(st) = self.store() {
            let _ = self
                .event_tx()
                .send(AcpEvent::SessionsListed(st.list(None)));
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
        if let Some(turn_id) = self.accounting().current_turn_id() {
            let _ = self
                .account_active_goal_progress(&turn_id, BudgetLimitedGoalDisposition::ClearActive)
                .await;
        } else {
            let _ = self
                .account_idle_goal_progress(BudgetLimitedGoalDisposition::ClearActive)
                .await;
        }

        let goal = {
            let mut guard = self.session_lock().await?;
            let Some(mut goal) = guard.tree.current_goal() else {
                return Err("no goal exists for this thread".into());
            };
            let final_status = if goal.status == ThreadGoalStatus::BudgetLimited
                && requested == ThreadGoalStatus::Paused
            {
                ThreadGoalStatus::BudgetLimited
            } else {
                requested
            };
            goal.status = final_status;
            if final_status != ThreadGoalStatus::Sleeping {
                goal.wake_at = None;
                goal.wake_reason = None;
            }
            goal.updated_at = chrono::Utc::now().timestamp();
            let entry = guard.tree.append(SessionEntryKind::GoalSnapshot {
                goal: Some(goal.clone()),
            });
            persist_entry_best_effort(self.store(), guard.file_path.as_deref(), &entry);
            guard.sync_goal_state(self.tools());
            goal
        };

        self.accounting().clear_active_goal();
        self.emit_goal_updated(Some(goal.clone()));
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
        let _permit = self.goal_state_permit().await?;
        if let Some(turn_id) = self.accounting().current_turn_id() {
            let _ = self
                .account_active_goal_progress(&turn_id, BudgetLimitedGoalDisposition::ClearActive)
                .await;
        } else {
            let _ = self
                .account_idle_goal_progress(BudgetLimitedGoalDisposition::ClearActive)
                .await;
        }

        let goal = {
            let mut guard = self.session_lock().await?;
            let Some(mut goal) = guard.tree.current_goal() else {
                return Err("no goal exists for this thread".into());
            };
            if goal.status.is_terminal() {
                return Err("cannot sleep a terminal goal".into());
            }
            goal.status = ThreadGoalStatus::Sleeping;
            goal.wake_at = Some(wake_at_ms);
            goal.wake_reason = Some(trimmed_reason);
            goal.updated_at = chrono::Utc::now().timestamp();
            let entry = guard.tree.append(SessionEntryKind::GoalSnapshot {
                goal: Some(goal.clone()),
            });
            persist_entry_best_effort(self.store(), guard.file_path.as_deref(), &entry);
            guard.sync_goal_state(self.tools());
            goal
        };

        self.accounting().set_continuation_deferred(true);
        self.accounting().clear_active_goal();
        self.emit_goal_updated(Some(goal.clone()));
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
        let _permit = self.goal_state_permit().await?;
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
        } else {
            ThreadGoalStatus::Active
        };
        goal.wake_at = None;
        goal.wake_reason = None;
        goal.updated_at = now_epoch_ms.div_euclid(1000);
        let entry = guard.tree.append(SessionEntryKind::GoalSnapshot {
            goal: Some(goal.clone()),
        });
        persist_entry_best_effort(self.store(), guard.file_path.as_deref(), &entry);
        guard.sync_goal_state(self.tools());
        if goal.status == ThreadGoalStatus::Active {
            self.accounting().set_continuation_deferred(false);
            self.accounting()
                .mark_idle_goal_active(goal.goal_id.clone());
        }
        self.emit_goal_updated(Some(goal.clone()));
        if goal.status == ThreadGoalStatus::Active {
            self.notify_idle();
        }
        Ok(Some(goal))
    }

    /// 执行来自用户或 TUI 的结构化 `/goal` 操作（创建 / 编辑 / 暂停 / 恢复 / 清空）。
    pub async fn apply_external_goal_op(
        &self,
        op: GoalCommandOp,
    ) -> Result<Option<ThreadGoal>, String> {
        let _permit = self.goal_state_permit().await?;

        // 1. 变更前先结算旧进度，避免旧目标消耗混入新目标
        self.accounting().reset_audit_counters();
        if let Some(turn_id) = self.accounting().current_turn_id() {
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
                let (goal, maybe_title, has_active_turn, just_materialized) = {
                    let mut guard = self.session_lock().await?;
                    let goal = ThreadGoal {
                        goal_id: format!("goal-{}", generate_entry_id()),
                        objective: objective.clone(),
                        status: ThreadGoalStatus::Active,
                        token_budget,
                        tokens_used: 0,
                        time_used_seconds: 0,
                        created_at: now,
                        updated_at: now,
                        wake_at: None,
                        wake_reason: None,
                    };
                    let snap = guard.tree.append(SessionEntryKind::GoalSnapshot {
                        goal: Some(goal.clone()),
                    });
                    let materialized = persist_substantive_entry(self.store(), &mut guard, &snap);
                    guard.sync_goal_state(self.tools());
                    let running = guard.active_turn.is_some();
                    if !running {
                        let ev_msg = guard.tree.append(SessionEntryKind::Message {
                            message: build_user_goal_event_message(Some(&goal)),
                        });
                        persist_entry_best_effort(
                            self.store(),
                            guard.file_path.as_deref(),
                            &ev_msg,
                        );
                    }
                    let title = fill_empty_session_title(&mut guard, self.store(), &objective);
                    (goal, title, running, materialized)
                };
                self.accounting().set_continuation_deferred(false);
                if has_active_turn {
                    let _ = self
                        .accounting()
                        .mark_current_turn_goal_active(goal.goal_id.clone());
                    self.inject_active_turn_steering(build_objective_updated_message(&goal))
                        .await;
                } else {
                    self.accounting()
                        .mark_idle_goal_active(goal.goal_id.clone());
                }
                if let Some(title) = maybe_title {
                    let _ = self.event_tx().send(AcpEvent::Update {
                        session_id: self.session_id().to_string(),
                        update: SessionUpdate::SessionTitle(title),
                    });
                }
                if just_materialized && let Some(st) = self.store() {
                    let _ = self
                        .event_tx()
                        .send(AcpEvent::SessionsListed(st.list(None)));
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
                    let mut guard = self.session_lock().await?;
                    let mut goal = guard.tree.current_goal().ok_or_else(|| {
                        "当前会话尚无目标，请先使用 `/goal <目标>` 创建".to_string()
                    })?;
                    let changed = goal.objective != objective;
                    goal.objective = objective;
                    goal.token_budget = token_budget;
                    goal.status = if status == ThreadGoalStatus::Active
                        && goal.token_budget.is_some_and(|b| goal.tokens_used >= b)
                    {
                        ThreadGoalStatus::BudgetLimited
                    } else {
                        status
                    };
                    goal.updated_at = now;
                    let snap = guard.tree.append(SessionEntryKind::GoalSnapshot {
                        goal: Some(goal.clone()),
                    });
                    persist_entry_best_effort(self.store(), guard.file_path.as_deref(), &snap);
                    guard.sync_goal_state(self.tools());
                    let running = guard.active_turn.is_some();
                    if !running {
                        let ev_msg = guard.tree.append(SessionEntryKind::Message {
                            message: build_user_goal_event_message(Some(&goal)),
                        });
                        persist_entry_best_effort(
                            self.store(),
                            guard.file_path.as_deref(),
                            &ev_msg,
                        );
                    }
                    (goal, changed, running)
                };
                match goal.status {
                    ThreadGoalStatus::Active => {
                        self.accounting().set_continuation_deferred(false);
                        if has_active_turn {
                            let _ = self
                                .accounting()
                                .mark_current_turn_goal_active(goal.goal_id.clone());
                            let steer_msg = if objective_changed {
                                build_objective_updated_message(&goal)
                            } else {
                                build_user_goal_event_message(Some(&goal))
                            };
                            self.inject_active_turn_steering(steer_msg).await;
                        } else {
                            self.accounting()
                                .mark_idle_goal_active(goal.goal_id.clone());
                        }
                    }
                    _ => {
                        self.accounting().clear_active_goal();
                        if has_active_turn {
                            self.inject_active_turn_steering(build_user_goal_event_message(Some(
                                &goal,
                            )))
                            .await;
                        }
                    }
                }
                self.emit_goal_updated(Some(goal.clone()));
                if goal.status == ThreadGoalStatus::Active && !has_active_turn {
                    self.notify_idle();
                }
                Ok(Some(goal))
            }
            GoalCommandOp::UpdateStatus(target_status) => {
                let (goal, has_active_turn) = {
                    let mut guard = self.session_lock().await?;
                    let mut goal = guard
                        .tree
                        .current_goal()
                        .ok_or_else(|| "当前会话尚无目标".to_string())?;
                    if target_status == ThreadGoalStatus::Active
                        && goal.status == ThreadGoalStatus::BudgetLimited
                        && goal.token_budget.is_some_and(|b| goal.tokens_used >= b)
                    {
                        return Err(
                            "该目标已耗尽 Token 预算，请先通过 `/goal edit` 调高预算或开启新目标"
                                .into(),
                        );
                    }
                    goal.status = target_status;
                    if target_status != ThreadGoalStatus::Sleeping {
                        goal.wake_at = None;
                        goal.wake_reason = None;
                    }
                    goal.updated_at = now;
                    let snap = guard.tree.append(SessionEntryKind::GoalSnapshot {
                        goal: Some(goal.clone()),
                    });
                    persist_entry_best_effort(self.store(), guard.file_path.as_deref(), &snap);
                    guard.sync_goal_state(self.tools());
                    let running = guard.active_turn.is_some();
                    if !running {
                        let ev_msg = guard.tree.append(SessionEntryKind::Message {
                            message: build_user_goal_event_message(Some(&goal)),
                        });
                        persist_entry_best_effort(
                            self.store(),
                            guard.file_path.as_deref(),
                            &ev_msg,
                        );
                    }
                    (goal, running)
                };
                match goal.status {
                    ThreadGoalStatus::Active => {
                        self.accounting().set_continuation_deferred(false);
                        self.accounting().reset_audit_counters();
                        if has_active_turn {
                            let _ = self
                                .accounting()
                                .mark_current_turn_goal_active(goal.goal_id.clone());
                        } else {
                            self.accounting()
                                .mark_idle_goal_active(goal.goal_id.clone());
                        }
                    }
                    ThreadGoalStatus::Paused | ThreadGoalStatus::Sleeping => {
                        self.accounting().set_continuation_deferred(true);
                        self.accounting().clear_active_goal();
                    }
                    _ => self.accounting().clear_active_goal(),
                }
                if has_active_turn {
                    self.inject_active_turn_steering(build_user_goal_event_message(Some(&goal)))
                        .await;
                }
                self.emit_goal_updated(Some(goal.clone()));
                if goal.status == ThreadGoalStatus::Active && !has_active_turn {
                    self.notify_idle();
                }
                Ok(Some(goal))
            }
            GoalCommandOp::Sleep {
                wake_at,
                wake_reason,
            } => {
                let (goal, has_active_turn) = {
                    let mut guard = self.session_lock().await?;
                    let mut goal = guard
                        .tree
                        .current_goal()
                        .ok_or_else(|| "当前会话尚无目标".to_string())?;
                    if goal.status.is_terminal() {
                        return Err("已结束的目标无法进入休眠态".into());
                    }
                    goal.status = ThreadGoalStatus::Sleeping;
                    goal.wake_at = wake_at;
                    goal.wake_reason = wake_reason;
                    goal.updated_at = now;
                    let snap = guard.tree.append(SessionEntryKind::GoalSnapshot {
                        goal: Some(goal.clone()),
                    });
                    persist_entry_best_effort(self.store(), guard.file_path.as_deref(), &snap);
                    guard.sync_goal_state(self.tools());
                    let running = guard.active_turn.is_some();
                    (goal, running)
                };
                self.accounting().set_continuation_deferred(true);
                self.accounting().clear_active_goal();
                if has_active_turn {
                    self.inject_active_turn_steering(build_user_goal_event_message(Some(&goal)))
                        .await;
                }
                self.emit_goal_updated(Some(goal.clone()));
                Ok(Some(goal))
            }
            GoalCommandOp::Clear => {
                let has_active_turn = {
                    let mut guard = self.session_lock().await?;
                    let snap = guard
                        .tree
                        .append(SessionEntryKind::GoalSnapshot { goal: None });
                    persist_entry_best_effort(self.store(), guard.file_path.as_deref(), &snap);
                    let mut vis_changed = false;
                    for name in GOAL_TOOLS {
                        if guard.tool_visibility.loaded_tools.remove(*name) {
                            vis_changed = true;
                        }
                    }
                    if vis_changed {
                        let vis_snap = guard.tool_visibility.clone();
                        let vis_entry = guard.tree.append(SessionEntryKind::ToolVisibility {
                            visibility: vis_snap,
                        });
                        persist_entry_best_effort(
                            self.store(),
                            guard.file_path.as_deref(),
                            &vis_entry,
                        );
                    }
                    guard.sync_goal_state(self.tools());
                    let running = guard.active_turn.is_some();
                    if !running {
                        let ev_msg = guard.tree.append(SessionEntryKind::Message {
                            message: build_user_goal_event_message(None),
                        });
                        persist_entry_best_effort(
                            self.store(),
                            guard.file_path.as_deref(),
                            &ev_msg,
                        );
                    }
                    running
                };
                self.accounting().set_continuation_deferred(false);
                self.accounting().clear_active_goal();
                if has_active_turn {
                    self.inject_active_turn_steering(build_user_goal_event_message(None))
                        .await;
                }
                self.emit_goal_updated(None);
                Ok(None)
            }
        }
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
