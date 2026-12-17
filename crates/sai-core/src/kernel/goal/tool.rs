//! 【内置内核】【Goal 受限契约工具集】像素级复刻 `openai/codex` `ext/goal/src/spec.rs` + `tool.rs`：
//! 暴露 `get_goal`、`create_goal`、`update_goal` 三个工具，并在协议 Schema 与执行层双重约束：
//! - 模型仅能调用 `update_goal` 将状态设为 `complete` / `blocked` / `paused`；
//! - `blocked` 必须同一阻塞条件连续 3 轮复现；`paused` 必须由用户明确要求；
//! - 标记 `complete` 时附带结构化 `completionBudgetReport` 提示模型汇报最终耗时与 Token 消耗。

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::acp::{ThreadGoal, ThreadGoalStatus};
use crate::kernel::tools::exposure::ToolSearchMeta;
use crate::kernel::tools::{
    BoxFuture, KernelTool, ToolContext, ToolExecutionMode, ToolOutput, ToolRisk,
};

use super::accounting::BudgetLimitedGoalDisposition;

pub const GET_GOAL_TOOL_NAME: &str = "get_goal";
pub const CREATE_GOAL_TOOL_NAME: &str = "create_goal";
pub const UPDATE_GOAL_TOOL_NAME: &str = "update_goal";
pub const SCHEDULE_WAKE_TOOL_NAME: &str = "schedule_wake";

#[derive(Debug, Deserialize)]
struct CreateGoalArgs {
    objective: String,
    #[serde(default)]
    token_budget: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct UpdateGoalArgs {
    status: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GoalToolResponse {
    goal: Option<ThreadGoal>,
    remaining_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    completion_budget_report: Option<String>,
}

impl GoalToolResponse {
    fn new(goal: Option<ThreadGoal>, include_completion_report: bool) -> Self {
        let remaining_tokens = goal.as_ref().and_then(ThreadGoal::remaining_tokens);
        let completion_budget_report = if include_completion_report {
            goal.as_ref()
                .filter(|g| g.status == ThreadGoalStatus::Complete)
                .and_then(completion_budget_report)
        } else {
            None
        };
        Self {
            goal,
            remaining_tokens,
            completion_budget_report,
        }
    }
}

fn completion_budget_report(goal: &ThreadGoal) -> Option<String> {
    if goal.token_budget.is_none() && goal.time_used_seconds == 0 {
        return None;
    }
    Some(
        "Goal achieved. Report final usage from this tool result's structured goal fields. \
         If `goal.tokenBudget` is present, include token usage from `goal.tokensUsed` and `goal.tokenBudget`. \
         If `goal.timeUsedSeconds` is greater than 0, summarize elapsed time in a concise, human-friendly form appropriate to the response language."
            .to_string(),
    )
}

fn ok_goal_json(goal: Option<ThreadGoal>, include_completion_report: bool) -> ToolOutput {
    let payload = GoalToolResponse::new(goal, include_completion_report);
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into());
    ToolOutput::ok_text(text)
}

/// `get_goal` 工具：返回当前会话目标状态、预算、已耗 Token/秒数与剩余预算。
pub struct GetGoalTool;

impl KernelTool for GetGoalTool {
    fn name(&self) -> &'static str {
        GET_GOAL_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Get the current goal for this thread, including status, budgets, token and elapsed-time usage, and remaining token budget."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "goal",
            keywords: &[
                "goal",
                "objective",
                "budget",
                "progress",
                "status",
                "autonomous",
                "目标",
                "长程目标",
                "预算",
                "进度",
            ],
        }
    }

    fn title_for_args(&self, _args: &Value) -> String {
        "get_goal".into()
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        _args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(runtime) = ctx.goal_runtime else {
                return ok_goal_json(None, false);
            };
            // 先刷新截至此刻的增量 Token 与耗时，确保模型读到实时准确的剩余预算
            if let Some(turn_id) = runtime.accounting().current_turn_id() {
                let _ = runtime
                    .account_active_goal_progress(
                        &turn_id,
                        BudgetLimitedGoalDisposition::KeepActive,
                    )
                    .await;
            }
            let goal = runtime.current_goal().await;
            ok_goal_json(goal, false)
        })
    }
}

/// `create_goal` 工具：仅在用户或系统指令显式要求时创建新目标（存在未完成目标时拒绝）。
pub struct CreateGoalTool;

impl KernelTool for CreateGoalTool {
    fn name(&self) -> &'static str {
        CREATE_GOAL_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Create a goal only when explicitly requested by the user or system/developer instructions; \
         do not infer goals from ordinary tasks. Set token_budget only when an explicit token budget is requested. \
         Fails if an unfinished goal exists; use update_goal only for status."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "objective": {
                    "type": "string",
                    "description": "Required. The concrete objective to start pursuing. This starts a new active goal when no goal exists or replaces the current goal when it is complete."
                },
                "token_budget": {
                    "type": "integer",
                    "description": "Positive token budget for the new goal. Omit unless explicitly requested."
                }
            },
            "required": ["objective"],
            "additionalProperties": false
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Interactive
    }

    fn execution_mode(&self) -> ToolExecutionMode {
        ToolExecutionMode::Sequential
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "goal",
            keywords: &[
                "goal",
                "create_goal",
                "objective",
                "budget",
                "autonomous",
                "long-running",
                "创建目标",
                "设定目标",
                "长程目标",
                "预算",
            ],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        let obj = args["objective"].as_str().unwrap_or("").trim();
        let preview: String = obj.chars().take(36).collect();
        if preview.is_empty() {
            "create_goal".into()
        } else {
            format!("create_goal: {preview}")
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(runtime) = ctx.goal_runtime else {
                return ToolOutput::err_text("Goal runtime is not available for this session.");
            };
            let parsed: CreateGoalArgs = match serde_json::from_value(args) {
                Ok(v) => v,
                Err(err) => return ToolOutput::err_text(format!("invalid arguments: {err}")),
            };
            match runtime
                .create_goal_from_tool(parsed.objective, parsed.token_budget)
                .await
            {
                Ok(goal) => ok_goal_json(Some(goal), false),
                Err(err) => ToolOutput::err_text(err),
            }
        })
    }
}

/// `update_goal` 工具：仅允许模型在审计通过后更新状态为 `complete`、`blocked` 或用户显式要求的 `paused`。
pub struct UpdateGoalTool;

impl KernelTool for UpdateGoalTool {
    fn name(&self) -> &'static str {
        UPDATE_GOAL_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Update the existing goal.\n\
         Set status to `paused` only at the user's explicit request to pause this goal, never on your own initiative. Ask if unclear; a later resume revokes that request. Report the returned status and stop goal work. Budget limits take precedence over pausing.\n\
         Set status to `complete` only when the objective has actually been achieved and no required work remains.\n\
         Set status to `blocked` only when the same blocking condition has repeated for at least three consecutive goal turns, counting the original/user-triggered turn and any automatic continuations, and the agent cannot make meaningful progress without user input or an external-state change.\n\
         If the user resumes a goal that was previously marked `blocked`, treat the resumed run as a fresh blocked audit. If the same blocking condition then repeats for at least three consecutive resumed goal turns, set status to `blocked` again.\n\
         Once the blocked threshold is satisfied, do not keep reporting that you are still blocked while leaving the goal active; set status to `blocked`.\n\
         Do not use `blocked` merely because the work is hard, slow, uncertain, incomplete, or would benefit from clarification.\n\
         Do not mark a goal complete merely because its budget is nearly exhausted or because you are stopping work.\n\
         You cannot use this tool to resume, budget-limit, or usage-limit a goal; those status changes are controlled by the user or system.\n\
         When marking a budgeted goal achieved with status `complete`, report the final token usage from the tool result to the user."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "status": {
                    "type": "string",
                    "enum": ["complete", "blocked", "paused"],
                    "description": "Required. `paused` requires an explicit user request. Set to `complete` only when the objective is achieved and no required work remains. Set to `blocked` only after the same blocking condition has recurred for at least three consecutive goal turns and the agent is at an impasse. After a previously blocked goal is resumed, the resumed run starts a fresh blocked audit."
                }
            },
            "required": ["status"],
            "additionalProperties": false
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Interactive
    }

    fn execution_mode(&self) -> ToolExecutionMode {
        ToolExecutionMode::Sequential
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "goal",
            keywords: &[
                "goal",
                "update_goal",
                "complete",
                "blocked",
                "paused",
                "status",
                "更新目标",
                "完成目标",
                "暂停目标",
                "目标阻塞",
            ],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        let st = args["status"].as_str().unwrap_or("");
        if st.is_empty() {
            "update_goal".into()
        } else {
            format!("update_goal -> {st}")
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(runtime) = ctx.goal_runtime else {
                return ToolOutput::err_text("Goal runtime is not available for this session.");
            };
            let parsed: UpdateGoalArgs = match serde_json::from_value(args) {
                Ok(v) => v,
                Err(err) => return ToolOutput::err_text(format!("invalid arguments: {err}")),
            };
            let Some(status) = ThreadGoalStatus::parse(&parsed.status) else {
                return ToolOutput::err_text(format!(
                    "unknown goal status `{}`; expected `complete`, `blocked`, or `paused`",
                    parsed.status
                ));
            };
            match runtime.update_goal_from_tool(status).await {
                Ok(goal) => ok_goal_json(Some(goal), true),
                Err(err) => ToolOutput::err_text(err),
            }
        })
    }
}

#[derive(Debug, Deserialize)]
struct ScheduleWakeArgs {
    #[serde(default)]
    delay_seconds: Option<u64>,
    #[serde(default)]
    wake_at_iso: Option<String>,
    reason: String,
}

/// `schedule_wake` 工具：允许长程目标在等待外部 CI、人工审批或定时窗口时主动进入 `Sleeping` 态并登记下次唤醒时刻。
pub struct ScheduleWakeTool;

impl KernelTool for ScheduleWakeTool {
    fn name(&self) -> &'static str {
        SCHEDULE_WAKE_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Put the current active thread goal into `sleeping` state and schedule when to wake up next \
         (via `delay_seconds` or UTC RFC3339 `wake_at_iso`) while waiting on external progress, CI runs, or scheduled re-checks."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "delay_seconds": {
                    "type": "integer",
                    "minimum": 30,
                    "description": "Relative delay in seconds before waking up (minimum 30s). Provide either `delay_seconds` or `wake_at_iso`."
                },
                "wake_at_iso": {
                    "type": "string",
                    "description": "Explicit RFC3339 UTC timestamp for waking up, e.g. `2026-12-11T09:00:00Z`."
                },
                "reason": {
                    "type": "string",
                    "description": "Required concise explanation of what is being waited on or checked upon wake."
                }
            },
            "required": ["reason"],
            "additionalProperties": false
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Interactive
    }

    fn execution_mode(&self) -> ToolExecutionMode {
        ToolExecutionMode::Sequential
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "goal",
            keywords: &[
                "goal",
                "sleep",
                "wake",
                "schedule",
                "wait",
                "休眠",
                "唤醒",
                "定时等待",
            ],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        if let Some(secs) = args["delay_seconds"].as_u64() {
            format!("schedule_wake (+{secs}s)")
        } else if let Some(iso) = args["wake_at_iso"].as_str() {
            format!("schedule_wake ({iso})")
        } else {
            "schedule_wake".into()
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(runtime) = ctx.goal_runtime else {
                return ToolOutput::err_text("Goal runtime is not available for this session.");
            };
            let parsed: ScheduleWakeArgs = match serde_json::from_value(args) {
                Ok(v) => v,
                Err(err) => return ToolOutput::err_text(format!("invalid arguments: {err}")),
            };
            let now_ms = chrono::Utc::now().timestamp_millis();
            let wake_at_ms = if let Some(iso) = parsed.wake_at_iso.as_deref() {
                match chrono::DateTime::parse_from_rfc3339(iso.trim()) {
                    Ok(dt) => dt.timestamp_millis(),
                    Err(err) => {
                        return ToolOutput::err_text(format!(
                            "invalid `wake_at_iso` RFC3339 timestamp: {err}"
                        ));
                    }
                }
            } else if let Some(delay) = parsed.delay_seconds {
                if delay < 30 {
                    return ToolOutput::err_text("`delay_seconds` must be at least 30 seconds");
                }
                now_ms.saturating_add((delay as i64).saturating_mul(1000))
            } else {
                return ToolOutput::err_text(
                    "either `delay_seconds` or `wake_at_iso` must be provided",
                );
            };
            match runtime
                .sleep_goal_from_tool(wake_at_ms, parsed.reason)
                .await
            {
                Ok(goal) => ok_goal_json(Some(goal), false),
                Err(err) => ToolOutput::err_text(err),
            }
        })
    }
}
