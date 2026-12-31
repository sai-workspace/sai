//! 【目标管理】【内核时钟】仅检查本地已打开的会话，调度器不直接发起模型请求。

use super::{Arc, AsyncMutex, BuiltinSession, HashMap};
use crate::kernel::agent::loop_runner::{LoopRuntime, run_agent_turn_with_options};
use crate::kernel::personal::{BotRuntimeScheduler, is_sleeping_goal_due, session_binding};

/// 【目标管理】【扫描休眠】接收当前会话池和个人助手配置，跳过忙碌、未绑定或授权已改变的会话，无返回值。
pub(super) async fn tick(
    sessions: &HashMap<String, Arc<AsyncMutex<BuiltinSession>>>,
    scheduler: &BotRuntimeScheduler,
) {
    let now = chrono::Utc::now().timestamp_millis();
    for session in sessions.values() {
        let goal = {
            let Ok(state) = session.try_lock() else {
                continue;
            };
            if !state.has_goal
                || state.mode == super::ExecutionMode::Plan
                || state.active_turn.is_some()
                || !state
                    .tree
                    .current_goal()
                    .is_some_and(|g| is_sleeping_goal_due(&g, now))
            {
                continue;
            }
            // 1. 恢复历史时不能将尚未重新绑定的 Bot 当作普通会话执行
            if let Some(bound) = &state.bot_guard {
                if state.active_bot_id.as_ref() != Some(&bound.bot_id) {
                    continue;
                }
                let Ok(Some(profile)) = scheduler.bots.load_bot(&bound.bot_id) else {
                    continue;
                };
                if !profile.config.enabled
                    || profile.config.workspaces != bound.workspaces
                    || profile.config.permission_mode != bound.policy.mode
                    || profile.config.policy_rules != bound.policy.rules
                    || profile.config.grants != bound.policy.grants
                    || profile.config.egress != bound.policy.egress
                    || profile.config.max_concurrent_workers != bound.max_concurrent_workers
                    || profile.config.max_daily_worker_spawns != bound.max_daily_worker_spawns
                    || state.base_tool_policy.as_ref().is_none_or(|base| {
                        crate::kernel::personal::build_coordinator_tool_policy(
                            base,
                            &profile.config,
                        ) != state.tool_policy
                    })
                {
                    continue;
                }
            } else if session_binding::has_active_bot_binding_in_tree(&state.tree) {
                continue;
            }
            state.goal_runtime.clone()
        };
        // 2. 唤醒逻辑再次获取目标锁和会话锁，不能在持有会话锁时调用
        if let Some(goal) = goal {
            let _ = goal.wake_sleeping_goal_if_due(now).await;
        }
    }
}

/// 【目标管理】【切换执行模式】按 mode 更新会话 state，计划模式不推进目标，退出后重新申请空闲回合。
pub(super) fn change_mode(state: &mut BuiltinSession, mode: super::ExecutionMode) {
    let previous = state.mode;
    state.mode = mode;
    if previous == mode || !state.has_goal {
        return;
    }
    if let Some(gr) = state.goal_runtime.clone() {
        if mode == super::ExecutionMode::Plan {
            gr.suspend_for_plan(state);
        } else if previous == super::ExecutionMode::Plan {
            gr.notify_idle();
        }
    }
}

/// 【目标管理】【空闲续行】按 runtime 和 session 检查准入，使用 host 为自动回合单独绑定交互取消信号。
pub(super) async fn resume(
    runtime: &LoopRuntime,
    host: &super::AdapterHost,
    session: Arc<AsyncMutex<BuiltinSession>>,
) {
    let goal = session.lock().await.goal_runtime.clone();
    if let Some(goal) = goal
        && let Some((entry, queues, cancel)) = goal.try_admit_idle_continuation(true).await
    {
        let mut runtime = runtime.clone();
        runtime.host = Arc::new(host.for_turn(cancel.clone()));
        tokio::spawn(run_agent_turn_with_options(
            runtime, session, entry, queues, cancel, true,
        ));
    }
}
