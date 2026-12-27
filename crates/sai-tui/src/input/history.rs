//! 【终端】【输入历史】管理单个编辑器的提交记录、历史导航和未提交草稿。

use super::{AtomKind, InputEditor, expand_atoms};

pub(crate) const HISTORY_LIMIT: usize = 200;

impl InputEditor {
    /// 【终端】【恢复输入】载入跨重启保存的纯文本历史，超过上限时保留最新记录。
    pub(crate) fn set_history(&mut self, entries: impl IntoIterator<Item = String>) {
        let mut entries: Vec<(String, Vec<super::AtomicToken>)> = entries
            .into_iter()
            .filter(|text| !text.trim().is_empty())
            .map(|text| (text, Vec::new()))
            .collect();
        let over = entries.len().saturating_sub(HISTORY_LIMIT);
        entries.drain(..over);
        self.history = entries;
        self.history_idx = None;
    }

    /// 【终端】【记录输入】无参数，清空输入并返回原始文本与展开粘贴块后的正文。
    pub fn take_and_record(&mut self) -> (String, String) {
        self.prune_atoms();
        let raw = std::mem::take(&mut self.text);
        let mut atoms = std::mem::take(&mut self.atoms);
        let expanded = expand_atoms(&raw, &atoms);
        self.browse_start = None;
        self.cursor = 0;
        self.history_idx = None;
        self.draft = Default::default();

        // 1. 【终端】【清理附件】历史只保留可恢复的内容，不回填已经失效的图片标记
        let mut text = raw.clone();
        atoms.retain(|atom| {
            if atom.kind == AtomKind::Image {
                text = text.replacen(&atom.marker, "", 1);
                return false;
            }
            true
        });
        // 2. 【终端】【记录输入】连续相同的输入只保留一条
        if !text.trim().is_empty() && self.history.last().is_none_or(|(last, _)| last != &text) {
            self.history.push((text, atoms));
            if self.history.len() > HISTORY_LIMIT {
                self.history.remove(0);
            }
        }
        (raw, expanded)
    }

    /// 【终端】【搜索输入】无参数，按从新到旧的顺序返回记录索引与展开后的可搜索文本。
    pub(crate) fn history_entries(&self) -> impl Iterator<Item = (usize, String)> + '_ {
        self.history
            .iter()
            .enumerate()
            .rev()
            .map(|(index, (text, atoms))| (index, expand_atoms(text, atoms)))
    }

    /// 返回按时间正序排列的纯文本历史，供共享偏好文件持久化。
    pub(crate) fn history_texts(&self) -> Vec<String> {
        self.history
            .iter()
            .map(|(text, atoms)| expand_atoms(text, atoms))
            .collect()
    }

    /// 【终端】【保留草稿】无参数，仅在首次进入历史时保留正文和原子块，无返回值。
    fn save_draft(&mut self) {
        if self.history_idx.is_none() {
            self.draft = (self.text.clone(), self.atoms.clone());
        }
    }

    /// 【终端】【回填输入】按 index 恢复编辑器历史及粘贴块，返回是否找到对应记录。
    pub(crate) fn recall_history(&mut self, index: usize) -> bool {
        if index >= self.history.len() {
            return false;
        }
        self.save_draft();
        self.browse_start = None;
        self.history_idx = Some(index);
        (self.text, self.atoms) = self.history[index].clone();
        self.cursor = self.text.len();
        true
    }

    /// 【终端】【回填会话记录】将恢复会话中的历史正文 text 放入编辑器，无返回值。
    pub(crate) fn recall_prompt(&mut self, text: String) {
        self.save_draft();
        self.replace_from_external(text, &[]);
        self.history_idx = Some(self.history.len());
    }

    /// 【终端】【历史导航】按 indices 的顺序查找普通消息，返回是否已回填。Ctrl+H 仍可直接选取命令。
    fn recall_message(&mut self, mut indices: impl Iterator<Item = usize>) -> bool {
        // 1. 【终端】【识别命令】按提交时的正文判断，避免粘贴占位符遮住开头的斜杠
        let next = indices.find(|&index| {
            let (raw, atoms) = &self.history[index];
            let text = if atoms.is_empty() {
                raw
            } else {
                &expand_atoms(raw, atoms)
            };
            !text.trim_start().starts_with('/')
        });
        // 2. 【终端】【回填消息】找到匹配项后再保存草稿和移动历史游标
        next.is_some_and(|index| self.recall_history(index))
    }

    /// 【终端】【上一条输入】无参数，向前查找普通消息，到达最早一条后保持原状，无返回值。
    pub fn history_prev(&mut self) {
        let end = self.history_idx.unwrap_or(self.history.len());
        self.recall_message((0..end).rev());
    }

    /// 【终端】【下一条输入】无参数，向后查找普通消息，到达末尾时恢复草稿，无返回值。
    pub fn history_next(&mut self) {
        let Some(index) = self.history_idx else {
            return;
        };
        if !self.recall_message(index + 1..self.history.len()) {
            self.history_idx = None;
            self.browse_start = None;
            (self.text, self.atoms) = std::mem::take(&mut self.draft);
            self.cursor = self.text.len();
        }
    }
}
