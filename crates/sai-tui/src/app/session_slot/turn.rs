//! 【并行会话】【回合判断】从对话记录识别回合状态与最近回复。

use std::time::Duration;

use crate::transcript::{EntryKind, Transcript};

/// 根据是否已收到本步 `Usage` 及时间线尾部条目类型计算异步续答静默收尾阈值。
///
/// 参数:
/// - `saw_usage`: 当前异步续答回合是否已收到最新一次模型 `Usage`
/// - `entries`: 当前会话时间线条目切片
///
/// 返回:
/// - 距离最后一次流式活动后判定回合已自然结束的等待时长
pub(in crate::app) fn async_turn_idle_limit(
    saw_usage: bool,
    entries: &[crate::transcript::Entry],
) -> Duration {
    if saw_usage {
        return Duration::from_millis(500);
    }
    // 1. 工具刚结束、尚在思考或刚启动新一轮 Goal 续跑且未收到新一轮 Usage，拉长兜底窗口防中途误切
    let waiting_llm_after_tool = entries.last().is_some_and(|e| {
        matches!(
            e.kind,
            crate::transcript::EntryKind::Tool { .. }
                | crate::transcript::EntryKind::Thought { .. }
                | crate::transcript::EntryKind::GoalTurn { .. }
        )
    });
    if waiting_llm_after_tool {
        Duration::from_secs(15)
    } else {
        Duration::from_millis(1500)
    }
}

/// 提取最新一轮对话中产生的最后一条非空助手正文（遇到用户消息即终止回溯，避免串到上一轮正文）。
///
/// 参数:
/// - `transcript`: 目标会话的对话记录
///
/// 返回:
/// - 本轮最后一条助手正文；若本轮无正文输出则返回 `None`
pub(in crate::app) fn last_turn_assistant_text(transcript: &Transcript) -> Option<String> {
    for entry in transcript.entries.iter().rev() {
        match &entry.kind {
            EntryKind::Assistant { .. } => {
                let text = entry.text.trim();
                if !text.is_empty() {
                    return Some(text.to_string());
                }
            }
            EntryKind::User { .. } | EntryKind::GoalTurn { .. } => break,
            _ => {}
        }
    }
    None
}

/// 【并行会话】【工具状态】按 status 判断工具是否尚未结束，供停泊、父会话识别与状态查询共用。
pub(in crate::app) fn tool_is_active(status: &str) -> bool {
    !matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "completed" | "failed" | "error" | "cancelled" | "canceled" | "done" | "succeeded"
    )
}

/// 判断目标会话当前是否存在正在执行的命令行/Shell 类工具调用（用于反推 `agy-tui worker` 创建者）。
///
/// 参数:
/// - `transcript`: 目标会话的对话记录
///
/// 返回:
/// - 存在运行中的命令类工具时返回 `true`
pub(in crate::app) fn has_active_command_tool(transcript: &Transcript) -> bool {
    transcript.entries.iter().rev().any(|entry| {
        let EntryKind::Tool {
            name, kind, status, ..
        } = &entry.kind
        else {
            return false;
        };
        if !tool_is_active(status) {
            return false;
        }
        let k = kind.trim().to_ascii_lowercase();
        let n = name.trim().to_ascii_lowercase();
        k == "execute"
            || n.contains("command")
            || n.contains("bash")
            || n.contains("shell")
            || n.contains("exec")
            || n.contains("terminal")
    })
}
