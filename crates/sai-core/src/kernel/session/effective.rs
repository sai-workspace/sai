//! 【上下文压缩】【有效历史】统一摘要切分、证据提取和微压缩使用的分支视图。

use super::freehand::projection::project_branch_entries;
use super::{SessionEntry, SessionEntryKind as Kind, SessionTree};

impl SessionTree {
    /// 【上下文压缩】【有效历史】无参数，返回生效检查点链及其后实际可见的消息，不包含模型标注。
    pub(crate) fn effective_entries(&self) -> Vec<SessionEntry> {
        // 1. 【上下文压缩】【检查点】先放置完整检查点及后继增量，避免丢掉检查点之前的保留消息
        let path = self.path_to_leaf();
        let start = path
            .iter()
            .rposition(|entry| {
                matches!(
                    entry.kind,
                    Kind::Compaction {
                        incremental: false,
                        ..
                    }
                )
            })
            .unwrap_or(0);
        let mut entries: Vec<_> = path[start..]
            .iter()
            .copied()
            .filter(|e| matches!(e.kind, Kind::Compaction { .. }))
            .cloned()
            .collect();
        // 2. 【上下文压缩】【来源】仅复用身份与时间戳，正文取自已完成编辑、折叠及卸载的投影
        for item in project_branch_entries(self) {
            if item.is_compaction {
                // 【上下文压缩】【继承来源】完整检查点链在投影中合为一项，来源只附到链尾用于约束复核
                if let Some(last) = entries.last_mut() {
                    last.source_ids = item.sources;
                }
                continue;
            }
            let source = self
                .index_by_id
                .get(&item.entry_id)
                .map(|&i| &self.entries[i]);
            entries.push(SessionEntry {
                id: item.entry_id,
                batch: None,
                before_image: source.and_then(|e| e.before_image.clone()),
                summarized: item.shortened,
                source_ids: item.sources,
                ctx: source.and_then(|e| e.ctx.clone()),
                parent_id: source.and_then(|e| e.parent_id.clone()),
                timestamp: source
                    .map_or_else(|| self.header.timestamp.clone(), |e| e.timestamp.clone()),
                kind: Kind::Message {
                    message: item.message,
                },
            });
        }
        entries
    }
}

/// 【上下文压缩】【回查提示】根据本次工具可见性 freehand 返回归档原文的检索方式。
pub(super) fn recall_hint(freehand: bool) -> &'static str {
    if freehand {
        "`context_freehand` (ops: inspect archived=true, then recall by ID)"
    } else {
        "`history_search` / `history_read`"
    }
}
