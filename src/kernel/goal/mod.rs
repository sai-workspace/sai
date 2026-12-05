//! 【内置内核】【长程目标（Goal）扩展引擎】像素级复刻 `openai/codex` `codex-rs/ext/goal`：
//! 1. 6 态持久化状态机（Active / Paused / Blocked / UsageLimited / BudgetLimited / Complete）；
//! 2. `get_goal` / `create_goal` / `update_goal` 三个受限契约工具与权限隔离；
//! 3. 去缓存增量计费 + 子代理汇总 + 墙钟计时 + 4 层硬熔断（连续执行失败/空回复/异常/预算）；
//! 4. 线程空闲自动续跑（`continue_if_idle`）+ 预算/改目标运行中 Steering 注入。

pub mod accounting;
pub mod runtime;
mod runtime_ops;
pub mod steering;
pub mod tool;

use crate::kernel::context_budget::parse_context_tokens;

/// 从 `/goal <目标> [--budget 500k]` 或 `budget=500k` 文本中分离出目标正文与可选 Token 预算。
///
/// 参数:
/// - `raw`: 用户传入的原始命令参数
///
/// 返回:
/// - `Ok((objective, token_budget))`；预算格式非法时返回中文错误提示
pub fn split_goal_objective_and_budget(raw: &str) -> Result<(String, Option<u64>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok((String::new(), None));
    }

    let mut budget: Option<u64> = None;
    let mut kept_tokens: Vec<&str> = Vec::new();
    let mut iter = trimmed.split_whitespace().peekable();
    while let Some(tok) = iter.next() {
        if tok == "--budget" || tok == "-b" {
            let Some(val) = iter.next() else {
                return Err("`--budget` 后需要提供正数 token 预算，例如 `--budget 500k`".into());
            };
            budget = Some(parse_positive_goal_budget(val)?);
        } else if let Some(val) = tok
            .strip_prefix("--budget=")
            .or_else(|| tok.strip_prefix("budget="))
        {
            budget = Some(parse_positive_goal_budget(val)?);
        } else {
            kept_tokens.push(tok);
        }
    }

    // 若未提取出任何预算参数，保留原始换行与空格（支持多行粘贴目标）
    if budget.is_none() {
        return Ok((trimmed.to_string(), None));
    }
    Ok((kept_tokens.join(" "), budget))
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
