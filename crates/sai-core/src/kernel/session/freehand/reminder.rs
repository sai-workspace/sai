//! 【上下文自管理】【压力提醒】只在普通工具回合的新状态行中列出近期长回执，不发起管理调用。

use super::{CONTEXT_EDIT_KIND_STATUS, FREEHAND_TOOL_NAME};
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::session::{
    SessionEntryKind as Kind, SessionTree,
    compaction::{CompactionSettings, auto_compact_threshold},
    estimate_message_tokens,
};

const RECENT_TURNS: usize = 8;
const LONG_OUTPUT: u64 = 1_024;
const MAX_TARGETS: usize = 3;
const NOTE: &str = " | Long outputs ";

/// 实际会话的回退开关和压缩参数，普通工具回合不经过管理工具的运行时桥接。
pub(super) struct Reminder {
    pub settings: CompactionSettings,
    pub auto_compact: bool,
}

impl Reminder {
    /// 【上下文自管理】【提醒时机】按 tree、已用量 used 和窗口 window 返回可附在当前状态行的建议，无候选时返回空。
    pub fn suggest(&self, tree: &SessionTree, used: u64, window: u64) -> Option<String> {
        // 1. 【上下文自管理】【压力区间】启用回退时提前一个阈值的十分之一，越过阈值后由内核先处理
        let threshold = auto_compact_threshold(window, self.settings);
        let (start, limit) = if self.auto_compact {
            (threshold - threshold / 10, threshold)
        } else {
            (threshold, window)
        };
        if window == 0 || used < start || used >= limit {
            return None;
        }
        // 2. 【上下文自管理】【候选规模】按窗口缩放最低总量，编号只取自已有标注，不从回执正文提取
        let minimum = (window / 16).clamp(LONG_OUTPUT, 4_096);
        let targets = recent_outputs(tree, minimum)?;
        let ids = targets
            .iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join(",");
        let note = format!(
            "{NOTE}{ids} | If needed, batch spent outputs in one final write after your answer. Success ends the turn."
        );
        // 3. 【上下文自管理】【预留空间】避免提醒自身触发回退或超限，给状态行的数字变化留出余量
        (limit - used > (note.len() as u64).div_ceil(4) + 2).then_some(note)
    }
}

/// 【上下文自管理】【近期候选】回溯 tree 当前分支，返回达到 minimum 的最近一组长输出编号，避免为少量空间改写很长的历史。
fn recent_outputs(tree: &SessionTree, minimum: u64) -> Option<Vec<u64>> {
    let mut turns = 0;
    let mut suffix = 0u64;
    let mut selected = None;
    let mut candidates = Vec::new();
    for entry in tree.path_to_leaf().into_iter().rev() {
        // 1. 【上下文自管理】【冷却】只检查内核保存的状态块，管理调用、近期提醒和已编辑的旧分支不重复建议
        if entry.batch.is_some() {
            return None;
        }
        match &entry.kind {
            Kind::Compaction { .. } | Kind::MicroCompact { .. } => break,
            Kind::ContextEdit {
                kind, replacement, ..
            } => {
                if kind != CONTEXT_EDIT_KIND_STATUS {
                    break;
                }
                if let Some([ContentBlock::Text { text }]) = replacement.as_deref() {
                    if text.starts_with("[context_freehand] turn ") && text.contains(NOTE) {
                        return None;
                    }
                    suffix = suffix.saturating_add((text.len() as u64).div_ceil(4));
                }
            }
            Kind::Message { message } => {
                if let LlmMessage::ToolResult { tool_name, .. } = message
                    && tool_name == FREEHAND_TOOL_NAME
                {
                    return None;
                }
                // 2. 【上下文自管理】【已读范围】当前工具组也会受历史变化影响，只计入代价，不作为压缩候选
                let size = estimate_message_tokens(message);
                suffix = suffix.saturating_add(size);
                if turns > 0
                    && size >= LONG_OUTPUT
                    && let LlmMessage::ToolResult {
                        is_error: false, ..
                    } = message
                    && let Some(label) = &entry.ctx
                    && label.version == 1
                    && label.assistant.is_some()
                {
                    // 3. 【上下文自管理】【前缀代价】只保留最大的三条，等长时优先靠后，候选总量至少占受影响历史的四分之一
                    candidates.push((size, label.number));
                    candidates.sort_by_key(|&(size, _)| std::cmp::Reverse(size));
                    candidates.truncate(MAX_TARGETS);
                    let volume: u64 = candidates.iter().map(|&(n, _)| n).sum();
                    if volume >= minimum && volume.saturating_mul(4) >= suffix {
                        selected = Some(candidates.iter().map(|&(_, id)| id).collect());
                    }
                }
                if matches!(message, LlmMessage::Assistant(_)) {
                    turns += 1;
                    if turns > RECENT_TURNS {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    selected
}
