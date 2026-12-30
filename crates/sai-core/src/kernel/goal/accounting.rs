//! 【内置内核】【目标计费】按实际回合结算非缓存 Token 和有效时长，跟踪连续空回复及执行失败。

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::acp::ThreadGoalStatus;
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::LlmUsage;

/// 达到 `BudgetLimited` 后的内存活跃态处置策略：
/// - 工具结束时保留 `KeepActive`（让当前回合优雅收尾，但只注入一次 steering）；
/// - 回合结束/取消/外部变更时 `ClearActive`（彻底解除活跃态并停止自动续跑）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetLimitedGoalDisposition {
    KeepActive,
    ClearActive,
}

/// 回合内已累计尚未落盘的目标进度快照。
#[derive(Debug, Clone)]
pub struct GoalProgressSnapshot {
    pub current_token_usage: LlmUsage,
    pub current_descendant_token_usage: u64,
    pub expected_goal_id: String,
    pub time_delta_seconds: u64,
    pub token_delta: u64,
}

/// 线程空闲期（如子代理或人工编辑前）尚未落盘的目标进度快照。
#[derive(Debug, Clone)]
pub struct IdleGoalProgressSnapshot {
    pub current_descendant_token_usage: u64,
    pub expected_goal_id: String,
    pub time_delta_seconds: u64,
    pub token_delta: u64,
}

/// 单会话的 Goal 计费与熔断状态机（线程安全，供主循环、工具与后台子代理共享）。
#[derive(Debug, Default)]
pub struct GoalAccountingState {
    inner: Mutex<GoalAccountingInner>,
    descendant_token_usage: AtomicU64,
}

#[derive(Debug, Default)]
struct GoalAccountingInner {
    current_turn_id: Option<String>,
    audit_turns: u32,
    turns: HashMap<String, GoalTurnAccounting>,
    wall_clock: GoalWallClockAccounting,
    budget_limit_reported_goal_id: Option<String>,
    execution_failure_goal_id: Option<String>,
    consecutive_execution_failure_turns: u8,
    automatic_goal_turn_id: Option<String>,
    consecutive_empty_turns: u8,
    last_accounted_descendant_token_usage: u64,
    continuation_deferred: bool,
}

#[derive(Debug, Clone)]
struct GoalTurnAccounting {
    current_token_usage: LlmUsage,
    last_accounted_token_usage: LlmUsage,
    active_goal_id: Option<String>,
    account_tokens: bool,
    failed_execution: bool,
    successful_tool: bool,
    empty_final: bool,
    has_activity: bool,
}

impl GoalTurnAccounting {
    fn new(current_token_usage: LlmUsage, account_tokens: bool) -> Self {
        Self {
            last_accounted_token_usage: current_token_usage.clone(),
            current_token_usage,
            active_goal_id: None,
            account_tokens,
            failed_execution: false,
            successful_tool: false,
            empty_final: false,
            has_activity: false,
        }
    }

    fn token_delta_since_last_accounting(&self) -> u64 {
        token_delta_since_last_accounting(
            &self.last_accounted_token_usage,
            &self.current_token_usage,
        )
    }

    fn reset_baseline_to_current(&mut self) {
        self.last_accounted_token_usage = self.current_token_usage.clone();
    }
}

/// 【目标管理】【有效时钟】仅在回合内累计时间，保留不足一秒的余量，不跨目标结转。
#[derive(Default, Debug)]
struct GoalWallClockAccounting {
    active_goal_id: Option<String>,
    start: Option<Instant>,
    pending: Duration,
}

impl GoalWallClockAccounting {
    /// 【目标管理】【未结算时间】返回已累计时间与当前连续工作时长之和。
    fn elapsed(&self) -> Duration {
        self.pending
            .saturating_add(self.start.map_or(Duration::ZERO, |t| t.elapsed()))
    }

    /// 【目标管理】【进度计时】返回尚未提交的完整秒数。
    fn time_delta_since_last_accounting(&self) -> u64 {
        self.elapsed().as_secs()
    }

    /// 【目标管理】【结算时间】从累计工作时长扣除已保存的 seconds，保留余量。
    fn mark_accounted(&mut self, seconds: u64) {
        self.pending = self.elapsed().saturating_sub(Duration::from_secs(seconds));
        if self.start.is_some() {
            self.start = Some(Instant::now());
        }
    }

    /// 【目标管理】【计时起点】切换到 goal_id，running 为真时开始或继续本段计时。
    fn bind(&mut self, goal_id: String, running: bool) {
        if self.active_goal_id.as_ref() != Some(&goal_id) {
            self.clear_active_goal();
            self.active_goal_id = Some(goal_id);
        }
        if running {
            self.start.get_or_insert_with(Instant::now);
        } else {
            self.freeze();
        }
    }

    /// 【目标管理】【停止计时】在回合结束时保存精确余量，等待下次开始。
    fn freeze(&mut self) {
        self.pending = self.elapsed();
        self.start = None;
    }

    /// 【目标管理】【重置时间】清除当前目标及剩余时间。
    fn clear_active_goal(&mut self) {
        *self = Self::default();
    }
}

/// 计算单次增量中应计入 Goal 预算的 Token 数：非缓存输入 + 输出（与 Codex 口径一致）。
pub fn goal_token_delta_for_usage(usage: &LlmUsage) -> u64 {
    usage.input.saturating_add(usage.output)
}

fn token_delta_since_last_accounting(last: &LlmUsage, current: &LlmUsage) -> u64 {
    let delta = LlmUsage {
        input: current.input.saturating_sub(last.input),
        output: current.output.saturating_sub(last.output),
        cache_read: current.cache_read.saturating_sub(last.cache_read),
        cache_write: current.cache_write.saturating_sub(last.cache_write),
        thought: current.thought.saturating_sub(last.thought),
        total_tokens: current.total_tokens.saturating_sub(last.total_tokens),
        cost_usd: (current.cost_usd - last.cost_usd).max(0.0),
    };
    goal_token_delta_for_usage(&delta)
}

/// 判断给定错误文本是否属于模型配额/限流耗尽（应切 `UsageLimited` 而非 `Blocked`）。
pub fn is_usage_limit_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("usage_limit")
        || lower.contains("usage limit")
        || lower.contains("rate_limit")
        || lower.contains("rate limit")
        || lower.contains("insufficient_quota")
        || lower.contains("quota exceeded")
        || lower.contains("billing")
        || lower.contains("429")
}

/// 按状态与处置策略决定入账后是否解除内存活跃 Goal 绑定。
pub fn should_clear_active_goal(
    status: ThreadGoalStatus,
    disposition: BudgetLimitedGoalDisposition,
) -> bool {
    match status {
        ThreadGoalStatus::Active => false,
        ThreadGoalStatus::BudgetLimited => {
            matches!(disposition, BudgetLimitedGoalDisposition::ClearActive)
        }
        ThreadGoalStatus::Paused
        | ThreadGoalStatus::Sleeping
        | ThreadGoalStatus::Blocked
        | ThreadGoalStatus::UsageLimited
        | ThreadGoalStatus::Complete => true,
    }
}

impl GoalAccountingState {
    fn inner(&self) -> std::sync::MutexGuard<'_, GoalAccountingInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 记录新回合开始（`Plan` 模式下禁用 Goal 计费与续跑）。
    pub fn start_turn(
        &self,
        turn_id: impl Into<String>,
        mode: ExecutionMode,
        token_usage_at_turn_start: &LlmUsage,
        is_automatic_continuation: bool,
    ) {
        let turn_id = turn_id.into();
        let mut inner = self.inner();
        inner.automatic_goal_turn_id = is_automatic_continuation.then(|| turn_id.clone());
        inner.current_turn_id = Some(turn_id.clone());
        inner.turns.insert(
            turn_id,
            GoalTurnAccounting::new(
                token_usage_at_turn_start.clone(),
                mode != ExecutionMode::Plan,
            ),
        );
    }

    pub fn current_turn_id(&self) -> Option<String> {
        self.inner().current_turn_id.clone()
    }

    /// 【目标管理】【阻塞审计】返回当前目标自上次明确恢复以来参与的执行轮数。
    pub fn audit_turns(&self) -> u32 {
        self.inner().audit_turns
    }

    pub fn set_continuation_deferred(&self, deferred: bool) {
        self.inner().continuation_deferred = deferred;
    }

    pub fn is_continuation_deferred(&self) -> bool {
        self.inner().continuation_deferred
    }

    /// 将当前回合绑定到指定活跃 Goal（同步初始化墙钟与子代理计费基线）。
    pub fn mark_turn_goal_active(&self, turn_id: &str, goal_id: impl Into<String>) {
        let mut inner = self.inner();
        let goal_id = goal_id.into();
        if inner.budget_limit_reported_goal_id.as_deref() != Some(goal_id.as_str()) {
            inner.budget_limit_reported_goal_id = None;
        }
        if let Some(turn) = inner.turns.get_mut(turn_id) {
            turn.active_goal_id = Some(goal_id.clone());
            if inner.current_turn_id.as_deref() == Some(turn_id) {
                if inner.wall_clock.active_goal_id.as_deref() != Some(goal_id.as_str()) {
                    inner.consecutive_empty_turns = 0;
                    inner.last_accounted_descendant_token_usage =
                        self.descendant_token_usage.load(Ordering::Relaxed);
                }
                inner.wall_clock.bind(goal_id, true);
                inner.audit_turns = inner.audit_turns.saturating_add(1);
            }
        }
    }

    /// 将当前在途回合绑定到指定活跃 Goal（如模型在回合中调用 `create_goal` 或外部 `/goal` 启动）。
    pub fn mark_current_turn_goal_active(&self, goal_id: impl Into<String>) -> Option<String> {
        let mut inner = self.inner();
        let turn_id = inner.current_turn_id.clone()?;
        let goal_id = goal_id.into();
        if inner.budget_limit_reported_goal_id.as_deref() != Some(goal_id.as_str()) {
            inner.budget_limit_reported_goal_id = None;
        }
        let mut goal_changed = false;
        if let Some(turn) = inner.turns.get_mut(&turn_id) {
            if !turn.account_tokens {
                return None;
            }
            if turn.active_goal_id.as_deref() != Some(goal_id.as_str()) {
                turn.reset_baseline_to_current();
                goal_changed = true;
            }
            turn.active_goal_id = Some(goal_id.clone());
        }
        if goal_changed {
            inner.consecutive_empty_turns = 0;
            inner.consecutive_execution_failure_turns = 0;
            inner.execution_failure_goal_id = None;
            inner.last_accounted_descendant_token_usage =
                self.descendant_token_usage.load(Ordering::Relaxed);
        }
        inner.wall_clock.bind(goal_id, true);
        inner.audit_turns = inner.audit_turns.max(1);
        Some(turn_id)
    }

    /// 线程空闲时绑定活跃 Goal（如 `/goal resume` 或 `LoadSession` 恢复后）。
    pub fn mark_idle_goal_active(&self, goal_id: impl Into<String>) {
        let mut inner = self.inner();
        let goal_id = goal_id.into();
        if inner.budget_limit_reported_goal_id.as_deref() != Some(goal_id.as_str()) {
            inner.budget_limit_reported_goal_id = None;
        }
        if inner.wall_clock.active_goal_id.as_deref() != Some(goal_id.as_str()) {
            inner.consecutive_empty_turns = 0;
            inner.consecutive_execution_failure_turns = 0;
            inner.execution_failure_goal_id = None;
            inner.last_accounted_descendant_token_usage =
                self.descendant_token_usage.load(Ordering::Relaxed);
        }
        inner.wall_clock.bind(goal_id, false);
    }

    /// 在 `Plan` 模式下解除当前回合的 Goal 绑定，不计费也不续跑。
    pub fn clear_current_turn_goal(&self) {
        let mut inner = self.inner();
        if let Some(tid) = inner.current_turn_id.clone()
            && let Some(turn) = inner.turns.get_mut(&tid)
        {
            turn.active_goal_id = None;
        }
        inner.wall_clock.clear_active_goal();
    }

    /// 清除所有活跃 Goal 绑定并重置基线（暂停/完成/阻塞/清空时调用）。
    pub fn clear_active_goal(&self) {
        let mut inner = self.inner();
        for turn in inner.turns.values_mut() {
            turn.active_goal_id = None;
        }
        inner.wall_clock.clear_active_goal();
        inner.budget_limit_reported_goal_id = None;
        inner.execution_failure_goal_id = None;
        inner.consecutive_execution_failure_turns = 0;
        inner.consecutive_empty_turns = 0;
        inner.audit_turns = 0;
        inner.last_accounted_descendant_token_usage =
            self.descendant_token_usage.load(Ordering::Relaxed);
    }

    /// 返回指定回合当前绑定的活跃 Goal ID（`Plan` 模式下返回 `None`）。
    pub fn current_active_goal_id_for_turn(&self, turn_id: &str) -> Option<String> {
        let inner = self.inner();
        if inner.current_turn_id.as_deref() != Some(turn_id) {
            return None;
        }
        let turn = inner.turns.get(turn_id)?;
        if !turn.account_tokens {
            return None;
        }
        turn.active_goal_id.clone()
    }

    /// 记录主线程本回合最新累计 Token 用量。
    pub fn record_token_usage(&self, turn_id: &str, total_usage: &LlmUsage) -> u64 {
        let mut inner = self.inner();
        let Some(turn) = inner.turns.get_mut(turn_id) else {
            return 0;
        };
        turn.current_token_usage = total_usage.clone();
        if !turn.account_tokens {
            return 0;
        }
        turn.token_delta_since_last_accounting()
    }

    /// 【目标管理】【忽略旧请求】按 id 对齐当前 Token 基线，不累计切换目标前发出的模型请求。
    pub(crate) fn skip_obsolete_request(&self, id: &str) {
        if let Some(turn) = self.inner().turns.get_mut(id) {
            turn.reset_baseline_to_current();
        }
    }

    /// 将子代理消耗的增量 Token 原子汇总到根会话 Goal 预算。
    #[allow(dead_code)]
    pub fn record_descendant_token_usage(&self, usage: &LlmUsage) {
        let delta = goal_token_delta_for_usage(usage);
        if delta > 0 {
            self.descendant_token_usage
                .fetch_add(delta, Ordering::Relaxed);
        }
    }

    /// 记录单次工具执行结果，维护连续 `bash` 执行失败熔断状态。
    pub fn record_tool_outcome(&self, turn_id: &str, tool_name: &str, is_error: bool) {
        let mut inner = self.inner();

        let Some(turn) = inner.turns.get_mut(turn_id) else {
            return;
        };
        turn.has_activity = true;
        if turn.active_goal_id.is_none() {
            return;
        }
        if !is_error {
            turn.successful_tool = true;
            inner.execution_failure_goal_id = None;
            inner.consecutive_execution_failure_turns = 0;
        } else if matches!(tool_name, "bash" | "exec") {
            turn.failed_execution = true;
        }
    }

    /// 记录本回合存在非空正文/思考输出或空终态响应（供空回复熔断器判定）。
    pub fn record_assistant_step(
        &self,
        turn_id: &str,
        has_non_empty_content: bool,
        has_tools: bool,
    ) {
        let mut inner = self.inner();
        let Some(turn) = inner.turns.get_mut(turn_id) else {
            return;
        };
        if has_non_empty_content || has_tools {
            turn.has_activity = true;
            inner.consecutive_empty_turns = 0;
        } else {
            turn.empty_final = true;
        }
    }

    /// 回合结束时评估是否触发「连续 3 轮执行失败」硬熔断。
    pub fn execution_failure_goal(&self, turn_id: &str) -> Option<String> {
        let mut inner = self.inner();
        let turn = inner.turns.get(turn_id)?;
        let goal_id = turn.active_goal_id.clone()?;
        if turn.successful_tool || !turn.failed_execution {
            inner.consecutive_execution_failure_turns = 0;
            inner.execution_failure_goal_id = None;
            return None;
        }
        if inner.execution_failure_goal_id.as_deref() != Some(goal_id.as_str()) {
            inner.execution_failure_goal_id = Some(goal_id.clone());
            inner.consecutive_execution_failure_turns = 0;
        }
        inner.consecutive_execution_failure_turns =
            inner.consecutive_execution_failure_turns.saturating_add(1);
        (inner.consecutive_execution_failure_turns >= 3).then_some(goal_id)
    }

    /// 回合结束时评估是否触发「自动续跑连续 3 轮空回复」硬熔断。
    pub fn empty_response_goal(&self, turn_id: &str) -> Option<String> {
        let mut inner = self.inner();
        let automatic = inner.automatic_goal_turn_id.as_deref() == Some(turn_id);
        let turn = inner.turns.get_mut(turn_id)?;
        let goal_id = turn.active_goal_id.clone()?;
        let empty = automatic && !turn.has_activity && turn.empty_final;
        turn.empty_final = false;
        if !empty {
            inner.consecutive_empty_turns = 0;
            return None;
        }
        inner.consecutive_empty_turns = inner.consecutive_empty_turns.saturating_add(1);
        (inner.consecutive_empty_turns >= 3).then_some(goal_id)
    }

    /// 重置连续空回复与执行失败审计计数（用户手动恢复或外部修改目标时调用）。
    pub fn reset_audit_counters(&self) {
        let mut inner = self.inner();
        inner.audit_turns = 0;
        inner.consecutive_empty_turns = 0;
        inner.execution_failure_goal_id = None;
        inner.consecutive_execution_failure_turns = 0;
    }

    /// 仅首次为该 Goal 报告预算耗尽 steering 时返回 `true`，防止同回合重复注入。
    pub fn mark_budget_limit_reported_if_new(&self, goal_id: &str) -> bool {
        let mut inner = self.inner();
        if inner.budget_limit_reported_goal_id.as_deref() == Some(goal_id) {
            return false;
        }
        inner.budget_limit_reported_goal_id = Some(goal_id.to_string());
        true
    }

    /// 采集当前在途回合的未落盘 Token 与墙钟增量快照。
    pub fn progress_snapshot(&self, turn_id: &str) -> Option<GoalProgressSnapshot> {
        let inner = self.inner();
        let turn = inner.turns.get(turn_id)?;
        if !turn.account_tokens {
            return None;
        }
        let expected_goal_id = turn.active_goal_id.clone()?;
        let turn_delta = turn.token_delta_since_last_accounting();
        let current_descendant = self.descendant_token_usage.load(Ordering::Relaxed);
        let descendant_delta =
            current_descendant.saturating_sub(inner.last_accounted_descendant_token_usage);
        let time_delta_seconds =
            if inner.wall_clock.active_goal_id.as_deref() == Some(expected_goal_id.as_str()) {
                inner.wall_clock.time_delta_since_last_accounting()
            } else {
                0
            };
        Some(GoalProgressSnapshot {
            current_token_usage: turn.current_token_usage.clone(),
            current_descendant_token_usage: current_descendant,
            expected_goal_id,
            time_delta_seconds,
            token_delta: turn_delta.saturating_add(descendant_delta),
        })
    }

    /// 在进度成功写入持久化后推进内存基线，并按策略决定是否解除活跃态。
    pub fn mark_progress_accounted(
        &self,
        turn_id: &str,
        snapshot: &GoalProgressSnapshot,
        resulting_status: ThreadGoalStatus,
        disposition: BudgetLimitedGoalDisposition,
    ) {
        let mut inner = self.inner();
        if let Some(turn) = inner.turns.get_mut(turn_id) {
            turn.last_accounted_token_usage = snapshot.current_token_usage.clone();
            if should_clear_active_goal(resulting_status, disposition) {
                turn.active_goal_id = None;
            }
        }
        inner.last_accounted_descendant_token_usage = snapshot.current_descendant_token_usage;
        if inner.wall_clock.active_goal_id.as_deref() == Some(snapshot.expected_goal_id.as_str()) {
            inner.wall_clock.mark_accounted(snapshot.time_delta_seconds);
        }
        if should_clear_active_goal(resulting_status, disposition) {
            inner.wall_clock.clear_active_goal();
        }
    }

    /// 采集线程空闲期（无在途回合）的未落盘子代理与墙钟增量快照。
    pub fn idle_progress_snapshot(&self) -> Option<IdleGoalProgressSnapshot> {
        let inner = self.inner();
        let expected_goal_id = inner.wall_clock.active_goal_id.clone()?;
        let current_descendant = self.descendant_token_usage.load(Ordering::Relaxed);
        let token_delta =
            current_descendant.saturating_sub(inner.last_accounted_descendant_token_usage);
        let time_delta_seconds = inner.wall_clock.time_delta_since_last_accounting();
        Some(IdleGoalProgressSnapshot {
            current_descendant_token_usage: current_descendant,
            expected_goal_id,
            time_delta_seconds,
            token_delta,
        })
    }

    /// 推进空闲期已入账快照基线。
    pub fn mark_idle_progress_accounted(
        &self,
        snapshot: &IdleGoalProgressSnapshot,
        resulting_status: ThreadGoalStatus,
        disposition: BudgetLimitedGoalDisposition,
    ) {
        let mut inner = self.inner();
        inner.last_accounted_descendant_token_usage = snapshot.current_descendant_token_usage;
        if inner.wall_clock.active_goal_id.as_deref() == Some(snapshot.expected_goal_id.as_str()) {
            inner.wall_clock.mark_accounted(snapshot.time_delta_seconds);
        }
        if should_clear_active_goal(resulting_status, disposition) {
            inner.wall_clock.clear_active_goal();
        }
    }

    /// 【目标管理】【结束回合】按 turn_id 解绑已结算的回合并冻结时钟。
    pub fn finish_turn(&self, turn_id: &str) {
        let mut inner = self.inner();
        if inner.current_turn_id.as_deref() == Some(turn_id) {
            inner.wall_clock.freeze();
            inner.current_turn_id = None;
            inner.automatic_goal_turn_id = None;
        }
        inner.turns.remove(turn_id);
    }
}
