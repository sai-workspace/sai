//! 【内置内核】【长程目标】统一管理持续模式、目标操作、自动续行与进度结算。

pub mod accounting;
mod args;
pub use args::{GoalArgs, parse_goal_args, parse_turn_limit};
pub mod display;
mod mutations;
pub mod persistent;
pub mod runtime;
mod runtime_ops;
pub mod steering;
pub mod tool;
mod turns;

#[cfg(test)]
#[path = "../tests_goal_runtime.rs"]
mod tests_goal_runtime;

use crate::kernel::context_budget::parse_context_tokens;

/// 从 `/goal <目标> [--budget 500k]` 或 `budget=500k` 文本中分离出目标正文与可选 Token 预算。
///
/// 参数:
/// - `raw`: 用户传入的原始命令参数
///
/// 返回:
/// - `Ok((objective, token_budget))`；预算格式非法时返回中文错误提示
pub fn split_goal_objective_and_budget(raw: &str) -> Result<(String, Option<u64>), String> {
    let args = parse_goal_args(raw)?;
    Ok((args.objective, args.token_budget))
}

/// 解析正数 Goal Token 预算（支持 `500k`、`2m`、`100000`、`1.5m`）。
pub fn parse_positive_goal_budget(raw: &str) -> Result<u64, String> {
    match parse_context_tokens(raw) {
        Ok(Some(v)) if v > 0 => Ok(v),
        _ => Err(format!(
            "无效的目标 Token 预算 `{raw}`，请输入正数（例如 `500k`、`2m` 或 `200000`）"
        )),
    }
}
