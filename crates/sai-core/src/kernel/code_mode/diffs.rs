//! 【内置内核】【Code Mode 脚本级聚合 Diff 收集器】在单次 `exec` Cell 执行期间按文件路径合并多次
//! `write`/`edit`/`apply_patch` 嵌套修改为净变更（首次 `old_text` -> 最终 `new_text`），
//! 自动剔除改回原样的空操作并强制执行文件数与补丁体积安全预算。

use std::collections::HashMap;
use std::sync::Mutex;

use crate::acp::ToolDiff;

/// 单次脚本聚合 Diff 最多保留的文件数上限。
const MAX_AGGREGATED_DIFF_FILES: usize = 50;

/// 单次脚本聚合 Diff 的累计文本字节上限（200 KiB），防止大文件生成拖慢前端时间线。
const MAX_AGGREGATED_DIFF_BYTES: usize = 200 * 1024;

#[derive(Debug, Clone)]
struct FileDiffEntry {
    path: String,
    old_text: String,
    new_text: String,
}

/// 线程安全的单 Cell 文件变更聚合器。
#[derive(Default)]
pub struct CodeModeDiffCollector {
    inner: Mutex<CollectorState>,
}

#[derive(Default)]
struct CollectorState {
    order: Vec<FileDiffEntry>,
    index_by_path: HashMap<String, usize>,
}

impl CodeModeDiffCollector {
    /// 创建全新的空 Diff 收集器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 【内置内核】【记录嵌套工具产出的文件 Diff】按规范化路径合并同文件的连续修改，
    /// 保留首次修改前内容并更新为最新内容。
    ///
    /// 参数:
    /// - `diffs`: 单次嵌套工具执行返回的 `ToolDiff` 切片
    pub fn record(&self, diffs: &[ToolDiff]) {
        if diffs.is_empty() {
            return;
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for diff in diffs {
            let key = normalize_diff_path(&diff.path);
            if let Some(&idx) = guard.index_by_path.get(&key) {
                guard.order[idx].new_text = diff.new_text.clone();
                continue;
            }
            if guard.order.len() >= MAX_AGGREGATED_DIFF_FILES {
                continue;
            }
            let idx = guard.order.len();
            guard.index_by_path.insert(key, idx);
            guard.order.push(FileDiffEntry {
                path: diff.path.clone(),
                old_text: diff.old_text.clone(),
                new_text: diff.new_text.clone(),
            });
        }
    }

    /// 导出按预算裁剪且剔除空变更（`old_text == new_text`）后的聚合 `Vec<ToolDiff>`。
    ///
    /// 返回:
    /// - 可直接挂载到外层 `exec` `ToolOutput.diffs` 的文件变更列表
    pub fn snapshot(&self) -> Vec<ToolDiff> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = Vec::new();
        let mut used_bytes = 0usize;

        for entry in &guard.order {
            if entry.old_text == entry.new_text {
                continue;
            }
            let entry_bytes = entry.path.len() + entry.old_text.len() + entry.new_text.len();
            if !out.is_empty() && used_bytes.saturating_add(entry_bytes) > MAX_AGGREGATED_DIFF_BYTES
            {
                break;
            }
            if out.is_empty() && entry_bytes > MAX_AGGREGATED_DIFF_BYTES {
                // 1. 若首个单文件本身超过总预算，仍跳过超大正文避免撑爆前端内存
                continue;
            }
            used_bytes = used_bytes.saturating_add(entry_bytes);
            out.push(ToolDiff {
                path: entry.path.clone(),
                old_text: entry.old_text.clone(),
                new_text: entry.new_text.clone(),
            });
        }
        out
    }
}

/// 统一规范化路径分隔符，避免同一文件因相对前缀或反斜杠差异被重复建档。
fn normalize_diff_path(path: &str) -> String {
    let unified = path.replace('\\', "/");
    unified
        .strip_prefix("./")
        .unwrap_or(&unified)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_consecutive_edits_and_drops_noop_reverts() {
        let collector = CodeModeDiffCollector::new();
        collector.record(&[
            ToolDiff {
                path: "./src/a.rs".into(),
                old_text: "v1".into(),
                new_text: "v2".into(),
            },
            ToolDiff {
                path: "src/b.rs".into(),
                old_text: "same".into(),
                new_text: "temp".into(),
            },
        ]);
        collector.record(&[
            ToolDiff {
                path: "src/a.rs".into(),
                old_text: "v2".into(),
                new_text: "v3".into(),
            },
            ToolDiff {
                path: "src/b.rs".into(),
                old_text: "temp".into(),
                new_text: "same".into(),
            },
        ]);

        let diffs = collector.snapshot();
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].old_text, "v1");
        assert_eq!(diffs[0].new_text, "v3");
    }

    #[test]
    fn enforces_file_count_and_byte_budget() {
        let collector = CodeModeDiffCollector::new();
        for i in 0..60 {
            collector.record(&[ToolDiff {
                path: format!("f{i}.txt"),
                old_text: "a".into(),
                new_text: "b".into(),
            }]);
        }
        assert_eq!(collector.snapshot().len(), MAX_AGGREGATED_DIFF_FILES);
    }
}
