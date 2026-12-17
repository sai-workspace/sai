//! 【对话记录】【会话文件改动聚合】从当前会话的工具结构化 `ToolDiff` 中聚合受改动文件清单，
//! 支持新增/修改/删除分类、连续整文件编辑净差异统计与按最近编辑倒序排列，供右侧边栏零开销直读。

use std::collections::HashMap;

use similar::{ChangeTag, TextDiff};

use crate::acp::ToolDiff;

use super::{Entry, EntryKind, Transcript};

/// 单个文件在当前会话中的变更性质。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChangeKind {
    /// 会话内新建文件（首次改动原文为空且末次新文非空）
    Added,
    /// 会话内修改已有文件
    Modified,
    /// 会话内清空或删除文件（末次新文为空且原文非空）
    Deleted,
}

/// 侧边栏「改动」面板展示的单文件变更汇总快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChangeSummary {
    /// 最近一次改动记录中的原始文件路径
    pub path: String,
    /// 归一化后的路径键（统一使用 `/` 分隔并去除前导 `./`）
    pub norm_key: String,
    /// 净新增行数
    pub added: usize,
    /// 净删除行数
    pub removed: usize,
    /// 文件变更性质（新增 / 修改 / 删除）
    pub kind: FileChangeKind,
    /// 最近一次涉及该文件的工具时间线条目 ID（点击侧栏行可精准跳转并展开 Diff）
    pub latest_entry_id: u64,
    /// 当前会话内累计编辑次数
    pub edit_count: usize,
}

/// 单文件内部累积状态：支持把连续整文件快照（`next.old == prev.new`）串接为净差异，避免重复计行。
struct FileAccum<'a> {
    path: String,
    norm_key: String,
    latest_entry_id: u64,
    edit_count: usize,
    first_old_empty: bool,
    last_new_empty: bool,
    /// 当所有片段首尾严密衔接时保留首段原文与末段新文，用于计算真实净增删行
    chain_start_old: Option<String>,
    chain_last_new: Option<String>,
    chained_ok: bool,
    /// 非连续片段回退累加计数
    fallback_added: usize,
    fallback_removed: usize,
    _marker: std::marker::PhantomData<&'a ()>,
}

/// 归一化用于文件去重归并的路径键（统一斜杠并去除冗余 `./` 前缀）。
///
/// 参数:
/// - `raw`: `ToolDiff.path` 原始路径
///
/// 返回:
/// - 归一化后的非空路径键
pub(crate) fn normalize_change_key(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.strip_prefix("./").unwrap_or(&trimmed);
    stripped.trim_end_matches('/').to_string()
}

/// 判断工具状态是否属于失败/取消态（未实际生效的改动不计入 Changes 面板）。
fn is_unapplied_tool_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "failed" | "error" | "cancelled" | "canceled"
    )
}

/// 计算单段归一化文本的精准 Myers 新增/删除行数。
fn diff_line_counts(old_norm: &str, new_norm: &str) -> (usize, usize) {
    if old_norm == new_norm {
        return (0, 0);
    }
    let diff = TextDiff::from_lines(old_norm, new_norm);
    let mut added = 0usize;
    let mut removed = 0usize;
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => added += 1,
            ChangeTag::Delete => removed += 1,
            ChangeTag::Equal => {}
        }
    }
    (added, removed)
}

/// 【对话记录】【重建改动快照】遍历会话时间线条目，生成按最近修改倒序排列的文件改动汇总列表。
///
/// 参数:
/// - `entries`: 当前会话全部时间线条目切片
///
/// 返回:
/// - 去重并排序后的文件改动列表
pub(crate) fn rebuild_file_changes(entries: &[Entry]) -> Vec<FileChangeSummary> {
    let mut index_by_key: HashMap<String, usize> = HashMap::new();
    let mut accums: Vec<FileAccum<'_>> = Vec::new();

    // 1. 按时间线顺序归并全部已生效工具的 ToolDiff
    for entry in entries {
        let EntryKind::Tool { status, diffs, .. } = &entry.kind else {
            continue;
        };
        if diffs.is_empty() || is_unapplied_tool_status(status) {
            continue;
        }
        for td in diffs {
            apply_single_diff(&mut index_by_key, &mut accums, entry.id, td);
        }
    }

    // 2. 结算每个文件的最终增删行数与 A/M/D 分类
    let mut out: Vec<FileChangeSummary> = accums
        .into_iter()
        .map(|acc| {
            let (added, removed) = if acc.chained_ok {
                match (
                    acc.chain_start_old.as_deref(),
                    acc.chain_last_new.as_deref(),
                ) {
                    (Some(old), Some(new)) => diff_line_counts(old, new),
                    _ => (acc.fallback_added, acc.fallback_removed),
                }
            } else {
                (acc.fallback_added, acc.fallback_removed)
            };
            let kind = if acc.first_old_empty && !acc.last_new_empty {
                FileChangeKind::Added
            } else if !acc.first_old_empty && acc.last_new_empty {
                FileChangeKind::Deleted
            } else {
                FileChangeKind::Modified
            };
            FileChangeSummary {
                path: acc.path,
                norm_key: acc.norm_key,
                added,
                removed,
                kind,
                latest_entry_id: acc.latest_entry_id,
                edit_count: acc.edit_count,
            }
        })
        .collect();

    // 3. 按最近一次修改倒序排列（同条目内按出现逆序保持最新文件置顶）
    out.sort_by(|a, b| {
        b.latest_entry_id
            .cmp(&a.latest_entry_id)
            .then_with(|| a.norm_key.cmp(&b.norm_key))
    });
    out
}

/// 统一文本换行符为 `\n`，避免 CRLF / CR 在 diff 统计中引入误判。
fn normalize_line_endings(input: &str) -> String {
    if !input.contains('\r') {
        return input.to_string();
    }
    input.replace("\r\n", "\n").replace('\r', "\n")
}

/// 将单条 `ToolDiff` 增量合入对应文件的累积状态。
fn apply_single_diff(
    index_by_key: &mut HashMap<String, usize>,
    accums: &mut Vec<FileAccum<'_>>,
    entry_id: u64,
    td: &ToolDiff,
) {
    let norm_key = normalize_change_key(&td.path);
    if norm_key.is_empty() {
        return;
    }
    let old_norm = normalize_line_endings(&td.old_text);
    let new_norm = normalize_line_endings(&td.new_text);
    let old_empty = old_norm.trim().is_empty();
    let new_empty = new_norm.trim().is_empty();

    if let Some(&idx) = index_by_key.get(&norm_key) {
        let acc = &mut accums[idx];
        acc.path = td.path.trim().to_string();
        acc.latest_entry_id = entry_id;
        acc.edit_count = acc.edit_count.saturating_add(1);
        acc.last_new_empty = new_empty;

        if acc.chained_ok && acc.chain_last_new.as_deref() == Some(old_norm.as_str()) {
            acc.chain_last_new = Some(new_norm);
        } else {
            // 发现非连续局部块编辑时切换至分块累加模式（先结算已衔接的前缀链）
            if acc.chained_ok {
                if let (Some(start_old), Some(prev_new)) =
                    (acc.chain_start_old.take(), acc.chain_last_new.take())
                {
                    let (a, r) = diff_line_counts(&start_old, &prev_new);
                    acc.fallback_added = acc.fallback_added.saturating_add(a);
                    acc.fallback_removed = acc.fallback_removed.saturating_add(r);
                }
                acc.chained_ok = false;
            }
            let (a, r) = diff_line_counts(&old_norm, &new_norm);
            acc.fallback_added = acc.fallback_added.saturating_add(a);
            acc.fallback_removed = acc.fallback_removed.saturating_add(r);
        }
    } else {
        let idx = accums.len();
        index_by_key.insert(norm_key.clone(), idx);
        accums.push(FileAccum {
            path: td.path.trim().to_string(),
            norm_key,
            latest_entry_id: entry_id,
            edit_count: 1,
            first_old_empty: old_empty,
            last_new_empty: new_empty,
            chain_start_old: Some(old_norm),
            chain_last_new: Some(new_norm),
            chained_ok: true,
            fallback_added: 0,
            fallback_removed: 0,
            _marker: std::marker::PhantomData,
        });
    }
}

impl Transcript {
    /// 获取当前会话已缓存的文件改动汇总切片（渲染帧 O(1) 零开销读取）。
    ///
    /// 返回:
    /// - 按最近修改倒序排列的 `FileChangeSummary` 切片
    pub fn file_changes(&self) -> &[FileChangeSummary] {
        &self.file_changes
    }

    /// 在工具写入或更新 `diffs` / 状态后增量刷新文件改动缓存快照。
    pub(crate) fn refresh_file_changes(&mut self) {
        self.file_changes = rebuild_file_changes(&self.entries);
    }
}
