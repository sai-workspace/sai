//! 【目标管理】【跨端展示】统一终端和图形界面的状态、计时、预算与可用操作。

use crate::acp::{ThreadGoal, ThreadGoalStatus as Status};
use std::time::Instant;

/// 【目标管理】【耗时】按秒数 seconds 返回最多两个有效单位的紧凑时长。
pub fn elapsed(seconds: u64) -> String {
    let (n, unit, rest, suffix) = match seconds {
        0..60 => return format!("{seconds}s"),
        60..3600 => (seconds / 60, "m", seconds % 60, "s"),
        3600..86400 => (seconds / 3600, "h", seconds / 60 % 60, "m"),
        _ => (seconds / 86400, "d", seconds / 3600 % 24, "h"),
    };
    if rest == 0 {
        format!("{n}{unit}")
    } else {
        format!("{n}{unit} {rest}{suffix}")
    }
}

/// 【目标管理】【实时计时】从快照 observed 与当前回合 started 较晚者补算到 now，仅执行中补算。
pub fn live_seconds(
    goal: &ThreadGoal,
    observed: Instant,
    started: Option<Instant>,
    now: Instant,
) -> u64 {
    let delta = started
        .filter(|_| goal.status.is_active())
        .map_or(0, |start| {
            now.saturating_duration_since(observed.max(start)).as_secs()
        });
    goal.time_used_seconds.saturating_add(delta)
}

/// 【目标管理】【预算占比】按 goal 的实际用量返回截断至 100 的百分比，无预算时返回空。
pub fn budget_percent(goal: &ThreadGoal) -> Option<u8> {
    goal.token_budget
        .filter(|b| *b > 0)
        .map(|b| ((u128::from(goal.tokens_used) * 100 / u128::from(b)).min(100)) as u8)
}

/// 【目标管理】【操作】按 status 返回可切换的目标状态，终态必须编辑或新建。
pub fn toggle(status: Status) -> Option<Status> {
    match status {
        Status::Active => Some(Status::Paused),
        Status::Sleeping | Status::Paused | Status::Blocked | Status::UsageLimited => {
            Some(Status::Active)
        }
        Status::BudgetLimited | Status::Complete => None,
    }
}

/// 【目标管理】【状态文案】根据 goal 与界面语言 english 返回运行阶段；轮次用尽不等于完成。
pub fn status_label(goal: &ThreadGoal, english: bool) -> &'static str {
    let (zh, en) = match goal.status {
        Status::Active => ("执行中", "Active"),
        Status::Paused if goal.continuation.at_limit() => ("已达轮次上限", "Turn limit"),
        Status::Paused => ("已暂停", "Paused"),
        Status::Sleeping => ("休眠中", "Sleeping"),
        Status::Blocked => ("受阻", "Blocked"),
        Status::UsageLimited => ("配额受限", "Usage limited"),
        Status::BudgetLimited => ("预算已用尽", "Budget reached"),
        Status::Complete => ("已完成", "Complete"),
    };
    if english { en } else { zh }
}

/// 【目标管理】【状态说明】根据目标 goal 和语言 english 返回可执行的下一步。
pub fn hint(goal: &ThreadGoal, english: bool) -> &'static str {
    let (zh, en) = match goal.status {
        Status::Active => (
            "空闲时自动继续，暂停后保留进度",
            "Continues when idle. Pause to keep progress.",
        ),
        Status::Paused if goal.continuation.at_limit() => (
            "恢复后重新计算连续轮次，保留累计用量",
            "Resume for another group of turns; usage is retained.",
        ),
        Status::Paused => (
            "普通消息不会重启目标，选择恢复后继续",
            "Resume explicitly to continue this goal.",
        ),
        Status::Sleeping => (
            "等待唤醒，也可以提前恢复",
            "Waiting for wake-up. Resume to start now.",
        ),
        Status::Blocked => (
            "检查阻塞原因，补充信息后恢复",
            "Resolve the blocker before resuming.",
        ),
        Status::UsageLimited => (
            "配额恢复或切换可用模型后再继续",
            "Wait for quota or switch models before resuming.",
        ),
        Status::BudgetLimited => (
            "调高或移除预算后再继续",
            "Raise or remove the budget to continue.",
        ),
        Status::Complete => (
            "目标已完成，新建目标将单独统计用量",
            "A new goal starts with fresh usage.",
        ),
    };
    if english { en } else { zh }
}
