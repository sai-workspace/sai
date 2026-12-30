//! 【目标管理】【命令参数】提取目标预算与连续轮次上限，保留正文中的换行和缩进。

use super::parse_positive_goal_budget;

#[derive(Default, Debug, PartialEq, Eq)]
pub struct GoalArgs {
    pub objective: String,
    pub token_budget: Option<u64>,
    pub max_turns: Option<u32>,
}

/// 【目标管理】【轮次输入】解析 raw 中的正整数，非法输入返回可直接展示的提示。
pub fn parse_turn_limit(raw: &str) -> Result<u32, String> {
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| "连续轮次上限必须为正整数，例如 12".to_string())
}

/// 【目标管理】【解析命令】从 raw 提取限制；独立的 -- 后面全部作为正文，重复参数返回错误。
pub fn parse_goal_args(raw: &str) -> Result<GoalArgs, String> {
    let mut args = GoalArgs::default();
    let mut rest = raw.trim();
    while !rest.is_empty() {
        let (word, tail) = split_word(rest);
        let mut next = tail.trim_start();
        if word == "--" {
            args.objective.push_str(next);
            break;
        }
        let (key, value) = word
            .split_once('=')
            .map_or((word, None), |(k, v)| (k, Some(v)));
        let budget = matches!(key, "--budget" | "-b") || (key == "budget" && value.is_some());
        if !budget && key != "--max-turns" {
            args.objective.push_str(&rest[..rest.len() - next.len()]);
        } else {
            let val = value.unwrap_or_else(|| {
                let (v, suffix) = split_word(next);
                next = suffix.trim_start();
                v
            });
            if budget {
                if args.token_budget.is_some() {
                    return Err("请只设置一次 Token 预算".into());
                }
                args.token_budget = Some(parse_positive_goal_budget(val)?);
            } else {
                if args.max_turns.is_some() {
                    return Err("请只设置一次轮次上限".into());
                }
                args.max_turns = Some(parse_turn_limit(val)?);
            }
        }
        rest = next;
    }
    args.objective.truncate(args.objective.trim_end().len());
    Ok(args)
}

/// 【目标管理】【读取单词】按首个空白位置拆分 text，返回单词和保留空白的后缀。
fn split_word(text: &str) -> (&str, &str) {
    text.split_at(text.find(char::is_whitespace).unwrap_or(text.len()))
}
