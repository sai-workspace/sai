//! 【上下文压缩】【会话预览】管理未提交的候选，自动压缩成功后将正文交给本轮过程。

use crate::acp::CompactionProgress;

use super::{Entry, EntryKind, Transcript};

#[derive(Debug, Clone, Default)]
pub(super) struct CompactionPreview {
    attempt_id: u64,
    text: Option<String>,
    retrying: bool,
    boundary: Option<usize>,
    awaiting_reply: bool,
}

/// 【上下文压缩】【展示状态】等待最终正文首次显示，或保持用户指定的展开、折叠状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CompactionFold {
    Pending,
    Expanded,
    Collapsed,
}

impl CompactionFold {
    /// 【上下文压缩】【手动切换】根据 expand 返回固定显示状态，不再触发自动折叠。
    pub(super) fn manual(expand: bool) -> Self {
        if expand {
            Self::Expanded
        } else {
            Self::Collapsed
        }
    }
}

impl Transcript {
    /// 【上下文压缩】【手动回执】检查新助手条目 id 和正文 text，仅关联紧随成功标记的完整命令回执，无返回值。
    pub(super) fn register_compaction_reply(&mut self, id: u64, text: &str) {
        if !self.compaction_preview.awaiting_reply {
            return;
        }
        if self.compaction_preview.boundary == self.entries.len().checked_sub(1)
            && text
                .split_once("\n\n")
                .is_some_and(|(_, body)| !body.trim().is_empty())
        {
            self.compaction_folds.insert(id, CompactionFold::Pending);
        }
        self.clear_compaction_preview();
    }

    /// 【上下文压缩】【展示状态】按条目 id 返回是否展开，非压缩摘要或历史空标记返回空。
    pub fn compaction_expanded(&self, id: u64) -> Option<bool> {
        self.compaction_folds
            .get(&id)
            .map(|state| *state != CompactionFold::Collapsed)
    }

    /// 【上下文压缩】【首次展示】返回条目 id 是否还需要提交一次最终正文。
    pub fn compaction_pending(&self, id: u64) -> bool {
        self.compaction_folds.get(&id) == Some(&CompactionFold::Pending)
    }

    /// 【上下文压缩】【正文已显示】仅首次显示条目 id 后自动折叠，返回是否需要重绘。手动切换优先。
    pub fn finish_compaction_display(&mut self, id: u64) -> bool {
        if let Some(state @ CompactionFold::Pending) = self.compaction_folds.get_mut(&id) {
            *state = CompactionFold::Collapsed;
            return true;
        }
        false
    }

    /// 【上下文压缩】【应用进度】按 id 处理 progress，只接受当前候选的正文与结果，无返回值。
    pub fn apply_compaction_progress(&mut self, id: u64, progress: CompactionProgress) {
        let preview = &mut self.compaction_preview;
        match progress {
            CompactionProgress::Started if id > preview.attempt_id => {
                // 1. 【上下文压缩】【重新生成】保留上次草稿直到新候选的首段到达
                preview.attempt_id = id;
                preview.boundary = None;
                preview.awaiting_reply = false;
                preview.retrying = !preview.text.get_or_insert_with(String::new).is_empty();
            }
            _ if id != preview.attempt_id || preview.text.is_none() || preview.awaiting_reply => {}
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
                    && !body.trim().is_empty()
                {
                    self.compaction_folds
                        .insert(entry.id, CompactionFold::Pending);
                    entry.text = body;
                }
                self.clear_compaction_preview();
            }
            CompactionProgress::ManualCommitted if preview.boundary.is_some() => {
                // 3. 【上下文压缩】【手动回执】保留候选直至完整回执替换预览，忽略迟到的增量
                preview.awaiting_reply = true;
            }
            CompactionProgress::ManualCommitted | CompactionProgress::Finished => {
                self.clear_compaction_preview();
            }
            _ => {}
        }
    }

    /// 【上下文压缩】【追加记录】将 text 作为独立压缩结果写入时间线，非空正文可展开，无返回值。
    pub fn push_compaction_result(&mut self, text: String) {
        self.finish_open_thoughts();
        let id = self.alloc_id();
        if !text.is_empty() {
            self.compaction_folds.insert(id, CompactionFold::Pending);
        }
        self.entries.push(Entry {
            id,
            text,
            kind: EntryKind::ContextCompacted,
        });
    }

    /// 【上下文压缩】【记录分割线】无参数，合并相邻空标记，记住候选对应的位置，无返回值。
    pub fn push_context_compaction(&mut self) {
        let active = self.compaction_preview.text.is_some();
        let reuse = self.entries.last().is_some_and(|entry| {
            matches!(entry.kind, EntryKind::ContextCompacted) && (!active || entry.text.is_empty())
        });
        if !reuse {
            self.push_compaction_result(String::new());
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
