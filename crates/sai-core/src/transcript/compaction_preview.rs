//! 【上下文压缩】【会话预览】保存当前摘要候选，不创建历史条目。

use crate::acp::CompactionProgress;

use super::Transcript;

#[derive(Debug, Clone, Default)]
pub(super) struct CompactionPreview {
    attempt_id: u64,
    text: Option<String>,
}

impl Transcript {
    /// 【上下文压缩】【应用进度】按 id 处理 progress，只接受最新候选的正文与结束通知，无返回值。
    pub fn apply_compaction_progress(&mut self, id: u64, progress: CompactionProgress) {
        let preview = &mut self.compaction_preview;
        match progress {
            CompactionProgress::Started if id > preview.attempt_id => {
                preview.attempt_id = id;
                preview.text = Some(String::new());
            }
            CompactionProgress::Text(delta) if id == preview.attempt_id => {
                if let Some(text) = &mut preview.text {
                    text.push_str(&delta);
                }
            }
            CompactionProgress::Finished if id == preview.attempt_id => preview.text = None,
            _ => {}
        }
    }

    /// 【上下文压缩】【读取预览】返回当前候选的正文；等待首段时返回空字符串，未压缩时返回空。
    pub fn compaction_preview(&self) -> Option<&str> {
        self.compaction_preview.text.as_deref()
    }

    /// 【上下文压缩】【清除预览】移除当前候选，保留编号以忽略原请求的迟到增量，无返回值。
    pub fn clear_compaction_preview(&mut self) {
        self.compaction_preview.text = None;
    }
}
