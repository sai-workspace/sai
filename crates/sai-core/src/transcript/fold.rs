//! 正文折叠分区、自适应步长与局部读取展开全文状态。

use super::{EntryKind, Transcript};

/// 思考块的展示形态：常态展示末尾 3 行，支持完全收起为单行或展开全文。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ThoughtDisplay {
    /// 完全收起为单行标题
    Collapsed,
    /// 常态预览：展示末尾 3 行（超出时上方提供步进展开与收起入口）
    #[default]
    Preview,
    /// 展开全部思考正文
    Expanded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FoldSection {
    UserText,
    Thought,
    ToolCommand,
    ToolPath,
    ToolOutput,
    ToolReadPreview,
    ToolDiff(usize),
}

impl FoldSection {
    /// 返回当前分区点击「多看一批」时的合理增量步长。
    ///
    /// 返回:
    /// - 单次渐进展开追加的视觉行数
    pub fn reveal_step(self) -> usize {
        match self {
            Self::ToolReadPreview | Self::ToolDiff(_) => 40,
            Self::UserText | Self::Thought | Self::ToolOutput | Self::ToolCommand => 20,
            Self::ToolPath => 10,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FoldReveal {
    extra_lines: usize,
    show_all: bool,
}

impl FoldReveal {
    /// 给定默认可见行数 `base`，返回当前分区的视觉行上限。
    pub fn effective_limit(self, base: usize) -> usize {
        if self.show_all {
            usize::MAX
        } else {
            base.saturating_add(self.extra_lines)
        }
    }
}

impl Transcript {
    /// 显式设置思考或工具条目的展开状态（侧栏点击子代理自动展开时使用）。
    ///
    /// 参数:
    /// - `id`: 时间线条目 ID
    /// - `expand`: 目标展开状态
    ///
    /// 返回:
    /// - 找到并更新目标条目时返回 `true`
    pub fn set_entry_expanded(&mut self, id: u64, expand: bool) -> bool {
        if let Some(state) = self.compaction_folds.get_mut(&id) {
            *state = super::compaction_preview::CompactionFold::manual(expand);
            if expand {
                self.expand_turn_containing_entry(id);
            }
            return true;
        }
        let mut matched = false;
        for e in &mut self.entries {
            if e.id == id {
                match &mut e.kind {
                    EntryKind::Thought { display, .. } => {
                        *display = if expand {
                            ThoughtDisplay::Expanded
                        } else {
                            ThoughtDisplay::Collapsed
                        };
                        matched = true;
                    }
                    EntryKind::Plan { expanded, .. } => {
                        *expanded = expand;
                        matched = true;
                    }
                    EntryKind::Tool {
                        expanded,
                        image_collapsed,
                        ..
                    } => {
                        *expanded = expand;
                        *image_collapsed = !expand;
                        matched = true;
                    }
                    EntryKind::User { .. } => {
                        matched = true;
                        if expand {
                            self.reveal_fold(id, FoldSection::UserText, true);
                        }
                    }
                    _ => {}
                }
                break;
            }
        }
        if matched {
            if expand {
                self.expand_turn_containing_entry(id);
            } else {
                self.reset_entry_reveals(id);
            }
        }
        matched
    }

    /// 按 id 切换思考、工具、压缩摘要或计划条目的展开状态，返回是否命中。
    pub fn toggle_entry(&mut self, id: u64) -> bool {
        if let Some(expanded) = self.compaction_expanded(id) {
            return self.set_entry_expanded(id, !expanded);
        }
        let mut collapsed = false;
        let mut matched = false;
        for e in &mut self.entries {
            if e.id == id {
                match &mut e.kind {
                    EntryKind::Thought { display, .. } => {
                        // 常态 3 行预览或展开态点击即完全收起为单行；单行收起态点击恢复常态 3 行预览
                        *display = match *display {
                            ThoughtDisplay::Collapsed => ThoughtDisplay::Preview,
                            ThoughtDisplay::Preview | ThoughtDisplay::Expanded => {
                                ThoughtDisplay::Collapsed
                            }
                        };
                        collapsed = *display == ThoughtDisplay::Collapsed;
                        matched = true;
                        break;
                    }
                    EntryKind::Tool { expanded, .. } => {
                        *expanded = !*expanded;
                        collapsed = !*expanded;
                        matched = true;
                        break;
                    }
                    EntryKind::Plan { expanded, .. } => {
                        *expanded = !*expanded;
                        collapsed = !*expanded;
                        matched = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
        if collapsed {
            self.reset_entry_reveals(id);
        }
        matched
    }

    /// 按 `entry_id` 与 `section` 返回分区展开状态，首次查询返回默认值。
    pub fn fold_reveal(&self, entry_id: u64, section: FoldSection) -> FoldReveal {
        self.fold_reveals
            .get(&(entry_id, section))
            .copied()
            .unwrap_or_default()
    }

    /// 【正文】【展开折叠行】按分区默认步长追加可见行；`all` 为真时取消上限。
    ///
    /// 参数:
    /// - `entry_id`: 时间线条目 ID
    /// - `section`: 被展开的折叠分区
    /// - `all`: 为真时展开全部剩余行
    pub fn reveal_fold(&mut self, entry_id: u64, section: FoldSection, all: bool) {
        self.reveal_fold_by(entry_id, section, section.reveal_step(), all);
    }

    /// 【正文】【按指定步长展开】为指定条目分区追加 `step` 行；`all` 为真时取消上限。
    ///
    /// 参数:
    /// - `entry_id`: 时间线条目 ID
    /// - `section`: 被展开的折叠分区
    /// - `step`: 本次增量展开行数
    /// - `all`: 为真时展开全部剩余行
    pub fn reveal_fold_by(&mut self, entry_id: u64, section: FoldSection, step: usize, all: bool) {
        let state = self.fold_reveals.entry((entry_id, section)).or_default();
        state.show_all |= all;
        state.extra_lines = state.extra_lines.saturating_add(step);
    }

    /// 判断指定读取条目是否已切换为「查看完整文件」模式。
    ///
    /// 参数:
    /// - `entry_id`: 时间线条目 ID
    ///
    /// 返回:
    /// - 已启用完整文件预览时返回 `true`
    pub fn is_read_full_file(&self, entry_id: u64) -> bool {
        self.full_file_reads.contains(&entry_id)
    }

    /// 【正文】【查看完整文件】将局部读取条目切换为完整本地文件预览，并重置该分区的折叠上限防止超长文件瞬时刷屏。
    ///
    /// 参数:
    /// - `entry_id`: 时间线条目 ID
    pub fn enable_read_full_file(&mut self, entry_id: u64) {
        self.full_file_reads.insert(entry_id);
        self.fold_reveals
            .remove(&(entry_id, FoldSection::ToolReadPreview));
    }

    /// 收起 `entry_id` 时清除该条目所有分区的展开记录与完整文件切换状态。
    pub(super) fn reset_entry_reveals(&mut self, entry_id: u64) {
        self.fold_reveals.retain(|(id, _), _| *id != entry_id);
        self.full_file_reads.remove(&entry_id);
    }

    /// 登记指定最终助手正文条目为已完成回合并写入本轮耗时（供 `worked Xs` 折叠条展示）。
    pub(super) fn record_completed_turn(&mut self, entry_id: u64, elapsed: std::time::Duration) {
        self.completed_turns.insert(entry_id);
        if elapsed > std::time::Duration::ZERO {
            self.turn_elapsed.insert(entry_id, elapsed);
        }
    }

    /// 回溯当前回合最后一条非空助手正文并登记完成态与耗时。
    pub(super) fn record_latest_turn_completed(&mut self, elapsed: std::time::Duration) {
        if let Some(prose_id) = self
            .entries
            .iter()
            .rev()
            .take_while(|e| !e.kind.is_turn_start())
            .find(|e| {
                matches!(e.kind, super::EntryKind::Assistant { .. }) && !e.text.trim().is_empty()
            })
            .map(|e| e.id)
        {
            self.record_completed_turn(prose_id, elapsed);
        }
    }

    /// 将历史会话恢复（`LoadSession`）载入的全部已完成回合标记为可折叠最终答复（含以工具结尾的历史回合）。
    pub fn mark_loaded_turns_finished(&mut self) {
        let mut turn_start = 0usize;
        while turn_start < self.entries.len() {
            let mut turn_end = turn_start + 1;
            while turn_end < self.entries.len() && !self.entries[turn_end].kind.is_turn_start() {
                turn_end += 1;
            }
            let slice = &self.entries[turn_start..turn_end];
            // 1. 标记该历史回合的最后一条非空助手正文为已完成
            if let Some(final_id) = slice
                .iter()
                .rev()
                .find(|e| {
                    matches!(e.kind, super::EntryKind::Assistant { .. })
                        && !e.text.trim().is_empty()
                })
                .map(|e| e.id)
            {
                self.completed_turns.insert(final_id);
            }
            // 2. 若历史回合末尾停留在工具/思考/空结束行，同步登记末尾条目 ID，确保 Code Mode 工具结尾回合同样可收起
            if let Some(tail) = slice.last()
                && !tail.kind.is_turn_start()
            {
                self.completed_turns.insert(tail.id);
            }
            turn_start = turn_end;
        }
    }
}

impl Transcript {
    /// 【对话记录】【同步子会话】从旧快照 previous 恢复同一 Worker 的界面状态，不覆盖新输出
    pub fn restore_worker_folds(&mut self, previous: &Self) {
        // 1. 新回合展示工具，已有回合沿用用户选择
        self.expand_all_turn_folds();
        if self.session_id != previous.session_id {
            return;
        }
        for (id, collapsed) in &mut self.turn_process_folds {
            *collapsed = previous.is_turn_fold_collapsed(*id);
        }

        // 2. 工具以调用标识对齐，避免插入新条目后展开错误的输出
        let tools: std::collections::HashMap<_, _> = previous
            .entries
            .iter()
            .filter_map(|entry| {
                if let EntryKind::Tool {
                    call_id,
                    expanded,
                    image_collapsed,
                    ..
                } = &entry.kind
                {
                    Some((call_id, (*expanded, *image_collapsed)))
                } else {
                    None
                }
            })
            .collect();
        for entry in &mut self.entries {
            if let EntryKind::Tool {
                call_id,
                expanded,
                image_collapsed,
                ..
            } = &mut entry.kind
                && let Some(&state) = tools.get(call_id)
            {
                (*expanded, *image_collapsed) = state;
            }
        }
        self.expanded_read_groups
            .clone_from(&previous.expanded_read_groups);
        self.fold_reveals.clone_from(&previous.fold_reveals);
        self.full_file_reads.clone_from(&previous.full_file_reads);
    }
}
