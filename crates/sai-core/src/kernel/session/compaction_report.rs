//! 【上下文压缩】【结果投影】从已提交的会话记录提取本地时间线可显示的内容。

use crate::acp::{CompactionReport, SessionUpdate};

use super::{SessionEntryKind, compaction_prompt::checkpoint_body};

impl SessionEntryKind {
    /// 【上下文压缩】【结果投影】按 details 决定是否提供详情，返回当前记录对应的一条时间线更新。
    pub(crate) fn compaction_update(&self, details: bool) -> SessionUpdate {
        if !details {
            return SessionUpdate::ContextCompacted;
        }
        let report = match self {
            Self::MicroCompact {
                folded_tool_results,
                offloaded_image_entries,
                tokens_saved,
                ..
            } => CompactionReport::Micro {
                folded_tools: folded_tool_results.len(),
                image_entries: offloaded_image_entries.len(),
                tokens_saved: *tokens_saved,
            },
            // 1. 【上下文压缩】【紧急裁剪】保底记录含内部任务和工具证据，只取裁剪前的用量
            Self::Compaction {
                is_snip: true,
                tokens_before,
                ..
            } => CompactionReport::Snip {
                tokens_before: *tokens_before,
            },
            // 2. 【上下文压缩】【历史摘要】与实时提交共用正文边界，跳过原话、任务状态和归档指针
            Self::Compaction { summary, .. } => {
                let body = checkpoint_body(summary);
                if body.is_empty() {
                    return SessionUpdate::ContextCompacted;
                }
                CompactionReport::Summary(body.to_owned())
            }
            _ => return SessionUpdate::ContextCompacted,
        };
        SessionUpdate::CompactionReport(report)
    }
}
