//! 【内置内核】【活跃目标与任务清单快照】集中解析任务清单工具参数、回溯会话树最新清单，
//! 并为上下文压缩检查点提供确定性的 Goal 与 Todo 状态保留块。

use std::collections::HashMap;

use serde_json::Value;

use crate::acp::{PlanItem, ThreadGoal};
use crate::kernel::ai::LlmMessage;

use super::{SessionEntryKind, SessionTree};

/// 单个压缩检查点最多保留的任务清单条目数。
pub const MAX_ACTIVE_PLAN_ITEMS: usize = 20;
/// 任务条目标题最大保留字符数。
const MAX_PLAN_ITEM_CHARS: usize = 500;
/// 长程目标正文最大保留字符数。
const MAX_GOAL_OBJECTIVE_CHARS: usize = 1_500;

/// 解析任务清单工具参数，兼容当前 steps/title 与历史 items/content 两种字段命名。
///
/// 参数:
/// - args: 任务清单工具入参 JSON
///
/// 返回:
/// - 参数数组存在时返回解析后的清单（允许为空列表）；缺失数组字段返回 None
pub fn parse_plan_items(args: &Value) -> Option<Vec<PlanItem>> {
    let arr = args
        .get("steps")
        .and_then(Value::as_array)
        .or_else(|| args.get("items").and_then(Value::as_array))?;
    let items = arr
        .iter()
        .filter_map(|raw| {
            let content = raw
                .get("title")
                .and_then(Value::as_str)
                .or_else(|| raw.get("content").and_then(Value::as_str))?
                .trim();
            if content.is_empty() {
                return None;
            }
            let status = raw
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("pending");
            Some(PlanItem {
                content: content.to_owned(),
                status: status.to_owned(),
            })
        })
        .collect();
    Some(items)
}

/// 从会话树激活路径回溯最近一次成功执行的任务清单更新，返回该次完整清单。
///
/// 参数:
/// - tree: 当前会话树
///
/// 返回:
/// - 找到最近一次成功更新时返回 Some(清单)；否则返回 None
pub fn latest_plan_from_tree(tree: &SessionTree) -> Option<Vec<PlanItem>> {
    let path = tree.path_to_leaf();
    let mut results: HashMap<String, bool> = HashMap::new();

    // 1. 记录每个工具调用 ID 的最终执行结果是否为成功
    for entry in &path {
        if let SessionEntryKind::Message {
            message:
                LlmMessage::ToolResult {
                    tool_call_id,
                    is_error,
                    ..
                },
        } = &entry.kind
        {
            results.insert(tool_call_id.clone(), !*is_error);
        }
    }

    // 2. 从最新助手消息向前查找成功执行的任务清单更新
    for entry in path.iter().rev() {
        let SessionEntryKind::Message {
            message: LlmMessage::Assistant(asst),
        } = &entry.kind
        else {
            continue;
        };
        for (call_id, name, args) in asst.tool_calls() {
            if name != "update_plan" || results.get(&call_id) != Some(&true) {
                continue;
            }
            if let Some(items) = parse_plan_items(&args) {
                return Some(items);
            }
        }
    }
    None
}

/// 解析压缩时应保留的当前任务清单：优先取会话树最近成功更新，缺失时回退运行期缓存。
///
/// 参数:
/// - tree: 当前会话树
/// - cached: 运行期累计的任务清单缓存
///
/// 返回:
/// - 当前应保留的完整任务清单
pub fn resolve_active_plan(tree: &SessionTree, cached: &[PlanItem]) -> Vec<PlanItem> {
    latest_plan_from_tree(tree).unwrap_or_else(|| cached.to_vec())
}

/// 确定性渲染压缩检查点中的 Goal 与 Todo 状态块；两者前置均为空时返回 None。
///
/// 参数:
/// - active_goal: 当前长程目标快照
/// - active_plan: 当前任务清单
///
/// 返回:
/// - 状态块文本；无目标且无待办时返回 None
pub fn format_active_state_block(
    active_goal: Option<&ThreadGoal>,
    active_plan: &[PlanItem],
) -> Option<String> {
    if active_goal.is_none() && active_plan.is_empty() {
        return None;
    }
    let mut out = String::from("<active-state>\n");

    // 1. 保留长程目标状态、预算、耗时与目标正文
    if let Some(goal) = active_goal {
        let budget = goal
            .token_budget
            .map(|limit| format!("{}/{}", goal.tokens_used, limit))
            .unwrap_or_else(|| goal.tokens_used.to_string());
        let wake = goal
            .wake_at
            .map(|timestamp| format!(" wake-at=\"{timestamp}\""))
            .unwrap_or_default();
        let wake_reason = goal
            .wake_reason
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map(|reason| format!(" wake-reason=\"{}\"", escape_attr(reason)))
            .unwrap_or_default();
        out.push_str(&format!(
            "<active-goal id=\"{}\" status=\"{}\" tokens=\"{budget}\" time-seconds=\"{}\"{wake}{wake_reason}>\n{}\n</active-goal>\n",
            escape_attr(&goal.goal_id),
            goal.status.as_str(),
            goal.time_used_seconds,
            clip_text(&goal.objective, MAX_GOAL_OBJECTIVE_CHARS),
        ));
    }

    // 2. 保留全部待办条目的状态与标题，超长清单按上限截断并显式标注省略数量
    if !active_plan.is_empty() {
        out.push_str("<active-plan>\n");
        for item in active_plan.iter().take(MAX_ACTIVE_PLAN_ITEMS) {
            let status = item.status.trim();
            let status = if status.is_empty() { "pending" } else { status };
            out.push_str(&format!(
                "- [{}] {}\n",
                status,
                clip_text(&item.content, MAX_PLAN_ITEM_CHARS)
            ));
        }
        if active_plan.len() > MAX_ACTIVE_PLAN_ITEMS {
            out.push_str(&format!(
                "- ... ({} more items omitted)\n",
                active_plan.len() - MAX_ACTIVE_PLAN_ITEMS
            ));
        }
        out.push_str("</active-plan>\n");
    }

    out.push_str("</active-state>");
    Some(out)
}

/// 按字符数截断文本并附带截断标记。
fn clip_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut out: String = trimmed.chars().take(max_chars).collect();
    if trimmed.chars().count() > max_chars {
        out.push_str("...[truncated]");
    }
    out
}

/// 转义 XML 属性中的特殊字符。
fn escape_attr(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::ThreadGoalStatus;
    use crate::kernel::ai::{AssistantMessage, ContentBlock, LlmUsage, StopReason, WireApi};
    use serde_json::json;

    /// 构造带单次任务清单更新调用与回执的会话树。
    fn tree_with_plan_call(args: Value, is_error: bool) -> SessionTree {
        let mut tree = SessionTree::new("/tmp".into(), None);
        let mut asst = AssistantMessage {
            content: vec![ContentBlock::ToolCall {
                id: "plan-1".into(),
                name: "update_plan".into(),
                arguments: args,
                raw_arguments: None,
            }],
            api: WireApi::OpenAiCompletions,
            provider: "openai".into(),
            model: "gpt-5".into(),
            usage: LlmUsage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 1,
        };
        asst.content.push(ContentBlock::Text {
            text: "plan call".into(),
        });
        tree.append(SessionEntryKind::Message {
            message: LlmMessage::Assistant(asst),
        });
        tree.append(SessionEntryKind::Message {
            message: LlmMessage::ToolResult {
                tool_call_id: "plan-1".into(),
                tool_name: "update_plan".into(),
                content: vec![ContentBlock::Text {
                    text: if is_error {
                        "invalid".into()
                    } else {
                        "Plan updated (2 steps).".into()
                    },
                }],
                is_error,
                timestamp: 2,
            },
        });
        tree
    }

    #[test]
    fn parses_current_and_legacy_plan_arguments() {
        let current = json!({
            "steps": [
                { "title": "梳理压缩链路", "status": "done" },
                { "title": "补齐状态保留", "status": "in_progress" }
            ]
        });
        let parsed = parse_plan_items(&current).expect("current schema");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].content, "梳理压缩链路");
        assert_eq!(parsed[0].status, "done");
        assert_eq!(parsed[1].status, "in_progress");

        let legacy = json!({
            "items": [{ "content": "旧格式待办", "status": "pending" }]
        });
        let parsed = parse_plan_items(&legacy).expect("legacy schema");
        assert_eq!(parsed[0].content, "旧格式待办");
        assert!(parse_plan_items(&json!({})).is_none());
    }

    #[test]
    fn latest_plan_from_tree_uses_latest_successful_update_only() {
        let tree = tree_with_plan_call(
            json!({ "steps": [{ "title": "当前待办", "status": "pending" }] }),
            false,
        );
        let plan = latest_plan_from_tree(&tree).expect("successful plan update");
        assert_eq!(plan[0].content, "当前待办");

        let cleared = tree_with_plan_call(json!({ "steps": [] }), false);
        assert_eq!(
            latest_plan_from_tree(&cleared).map(|items| items.len()),
            Some(0)
        );

        let failed = tree_with_plan_call(
            json!({ "steps": [{ "title": "被拒绝的待办", "status": "pending" }] }),
            true,
        );
        assert!(latest_plan_from_tree(&failed).is_none());
    }

    #[test]
    fn active_state_block_preserves_goal_and_todo_status() {
        let goal = ThreadGoal {
            goal_id: "goal-1".into(),
            objective: "完成上下文压缩状态保留".into(),
            status: ThreadGoalStatus::Active,
            token_budget: Some(50_000),
            tokens_used: 12_000,
            time_used_seconds: 75,
            created_at: 1,
            updated_at: 2,
            wake_at: None,
            wake_reason: None,
            continuation: Default::default(),
        };
        let plan = vec![
            PlanItem {
                content: "实现状态块".into(),
                status: "done".into(),
            },
            PlanItem {
                content: "补充回归测试".into(),
                status: "in_progress".into(),
            },
        ];
        let block = format_active_state_block(Some(&goal), &plan).expect("state block");
        assert!(block.contains("status=\"active\""));
        assert!(block.contains("tokens=\"12000/50000\""));
        assert!(block.contains("完成上下文压缩状态保留"));
        assert!(block.contains("- [done] 实现状态块"));
        assert!(block.contains("- [in_progress] 补充回归测试"));
        assert!(format_active_state_block(None, &[]).is_none());
    }
}
