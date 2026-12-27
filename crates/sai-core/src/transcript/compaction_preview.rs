//! 【上下文压缩】【会话预览】管理未提交的候选，自动压缩成功后将正文交给本轮过程。

use crate::acp::CompactionProgress;

use super::{Entry, EntryKind, Transcript};

#[derive(Debug, Clone, Default)]
pub(super) struct CompactionPreview {
    attempt_id: u64,
    text: Option<String>,
    retrying: bool,
    boundary: Option<usize>,
}

impl Transcript {
    /// 【上下文压缩】【应用进度】按 id 处理 progress，只接受当前候选的正文与结果，无返回值。
    pub fn apply_compaction_progress(&mut self, id: u64, progress: CompactionProgress) {
        let preview = &mut self.compaction_preview;
        match progress {
            CompactionProgress::Started if id > preview.attempt_id => {
                // 1. 【上下文压缩】【重新生成】保留上次草稿直到新候选的首段到达
                preview.attempt_id = id;
                preview.boundary = None;
                preview.retrying = !preview.text.get_or_insert_with(String::new).is_empty();
            }
            _ if id != preview.attempt_id || preview.text.is_none() => {}
            CompactionProgress::Text(delta) if !delta.is_empty() => {
                if let Some(text) = &mut preview.text {
                    if preview.retrying {
                        text.clear();
                        preview.retrying = false;
                    }
                    text.push_str(&delta);
                }
            }
            CompactionProgress::Committed(body) => {
                // 2. 【上下文压缩】【交接正文】仅更新本次提交的分割线，不追加助手消息或影响首字时间
                if let Some(index) = preview.boundary
                    && let Some(entry) = self.entries.get_mut(index)
                    && matches!(entry.kind, EntryKind::ContextCompacted)
                {
                    entry.text = body;
                }
                self.clear_compaction_preview();
            }
            CompactionProgress::Finished => self.clear_compaction_preview(),
            _ => {}
        }
    }

    /// 【上下文压缩】【记录分割线】无参数，合并相邻空标记，记住候选对应的位置，无返回值。
    pub fn push_context_compaction(&mut self) {
        let active = self.compaction_preview.text.is_some();
        let reuse = self.entries.last().is_some_and(|entry| {
            matches!(entry.kind, EntryKind::ContextCompacted) && (!active || entry.text.is_empty())
        });
        if !reuse {
            self.finish_open_thoughts();
            let id = self.alloc_id();
            self.entries.push(Entry {
                id,
                text: String::new(),
                kind: EntryKind::ContextCompacted,
            });
        }
        if active {
            self.compaction_preview.boundary = self.entries.len().checked_sub(1);
        }
    }

    /// 【上下文压缩】【读取预览】无参数，返回当前候选正文，等待首段时返回空字符串，未压缩时返回空。
    pub fn compaction_preview(&self) -> Option<&str> {
        self.compaction_preview.text.as_deref()
    }

    /// 【上下文压缩】【重试提示】无参数，返回是否正在等待替换上一版预览。
    pub fn compaction_retrying(&self) -> bool {
        self.compaction_preview.retrying
    }

    /// 【上下文压缩】【清除预览】无参数，清除临时状态并保留编号以忽略迟到增量，无返回值。
    pub fn clear_compaction_preview(&mut self) {
        self.compaction_preview = CompactionPreview {
            attempt_id: self.compaction_preview.attempt_id,
            ..Default::default()
        };
    }
}
