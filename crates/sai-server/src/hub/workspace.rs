//! 【远程网关】【工作区沙盒与只读文件预览】管理已登记工作区根目录、子目录只读浏览、
//! 严格路径边界校验下的只读文件内容读取，以及统一 Diff 文本生成。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use similar::{ChangeTag, TextDiff};

use sai_core::acp::ToolDiff;
use sai_core::paths::{collapse_home_dir, git_branch_in};

use crate::protocol::dto::{
    DirectoryEntryDto, FileReadResponse, SessionFileChangeDto, WorkspaceItem,
};

/// 单次只读文件预览返回的最大字节数（256 KiB，防止大文件打爆隧道带宽）。
const MAX_FILE_READ_BYTES: usize = 256 * 1024;

/// 构造单个工作区展示条目。
///
/// 参数:
/// - `path`: 工作区绝对路径
///
/// 返回:
/// - 含展示名、折叠路径与当前 Git 分支的 `WorkspaceItem`
pub fn build_workspace_item(path: &Path) -> WorkspaceItem {
    let raw = path.to_string_lossy().into_owned();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&raw)
        .to_owned();
    WorkspaceItem {
        display_path: collapse_home_dir(&raw),
        git_branch: git_branch_in(path),
        path: raw,
        name,
    }
}

/// 列出指定目录下的直接子目录（过滤隐藏系统目录以保持手机端选择器整洁）。
///
/// 参数:
/// - `dir`: 待浏览目录路径
/// - `allowed_roots`: 允许浏览的根目录白名单（为空时仅允许当前目录本身）
///
/// 返回:
/// - 排序后的子目录条目列表
pub fn browse_subdirectories(
    dir: &Path,
    allowed_roots: &[PathBuf],
) -> Result<Vec<DirectoryEntryDto>> {
    let canonical =
        fs::canonicalize(dir).with_context(|| format!("目标目录不可访问: {}", dir.display()))?;
    if !is_within_allowed_roots(&canonical, allowed_roots) {
        anyhow::bail!("拒绝访问工作区边界之外的目录");
    }
    let mut entries = Vec::new();
    for item in fs::read_dir(&canonical)
        .with_context(|| format!("读取目录内容失败: {}", canonical.display()))?
    {
        let Ok(entry) = item else { continue };
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == "node_modules" || name == "target" {
            continue;
        }
        entries.push(DirectoryEntryDto {
            name,
            path: entry.path().to_string_lossy().into_owned(),
            is_dir: true,
        });
    }
    entries.sort_by_key(|a| a.name.to_lowercase());
    Ok(entries)
}

/// 在严格工作区沙盒边界内只读读取指定文本文件（最多返回 256 KiB）。
///
/// 参数:
/// - `workspace`: 目标工作区根目录
/// - `rel_or_abs_path`: 相对工作区的路径或工作区内部绝对路径
/// - `allowed_roots`: 服务端允许访问的工作区根集合
///
/// 返回:
/// - 只读文件内容及截断状态
pub fn read_file_scoped(
    workspace: &Path,
    rel_or_abs_path: &str,
    allowed_roots: &[PathBuf],
) -> Result<FileReadResponse> {
    // 1. 校验工作区本身在白名单内
    let canon_ws = fs::canonicalize(workspace)
        .with_context(|| format!("工作区路径无效: {}", workspace.display()))?;
    if !is_within_allowed_roots(&canon_ws, allowed_roots) {
        anyhow::bail!("目标工作区未登记，拒绝读取");
    }

    // 2. 拼接并规范化目标文件，严防 `..` 与符号链接越界
    let candidate = Path::new(rel_or_abs_path);
    let target = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        canon_ws.join(candidate)
    };
    let canon_target = fs::canonicalize(&target)
        .with_context(|| format!("目标文件不存在或不可读: {}", target.display()))?;
    if !canon_target.starts_with(&canon_ws) {
        anyhow::bail!("拒绝读取工作区边界之外的文件");
    }

    let meta = fs::metadata(&canon_target).context("读取文件元信息失败")?;
    if !meta.is_file() {
        anyhow::bail!("目标路径不是普通文件");
    }

    // 3. 受限字节读取并按 UTF-8 容错转换
    let raw_bytes = fs::read(&canon_target).context("读取文件内容失败")?;
    let total_bytes = raw_bytes.len() as u64;
    let truncated = raw_bytes.len() > MAX_FILE_READ_BYTES;
    let slice = if truncated {
        &raw_bytes[..MAX_FILE_READ_BYTES]
    } else {
        &raw_bytes[..]
    };
    let content = String::from_utf8_lossy(slice).into_owned();
    let display_rel = canon_target
        .strip_prefix(&canon_ws)
        .unwrap_or(&canon_target)
        .to_string_lossy()
        .into_owned();

    Ok(FileReadResponse {
        path: display_rel,
        content,
        truncated,
        total_bytes,
    })
}

/// 将时间线中收集到的全部工具 Diff 按文件聚合为统一 Diff 与增删行统计。
///
/// 参数:
/// - `diffs`: 按时间顺序排列的 `ToolDiff` 切片
///
/// 返回:
/// - 按文件路径排序的改动汇总列表
pub fn summarize_tool_diffs(diffs: &[ToolDiff]) -> Vec<SessionFileChangeDto> {
    // 同一文件多次编辑时，保留首次旧文本与末次新文本以呈现净改动
    let mut grouped: BTreeMap<String, (String, String)> = BTreeMap::new();
    for diff in diffs {
        if diff.path.trim().is_empty() {
            continue;
        }
        grouped
            .entry(diff.path.clone())
            .and_modify(|(_, latest_new)| *latest_new = diff.new_text.clone())
            .or_insert_with(|| (diff.old_text.clone(), diff.new_text.clone()));
    }

    grouped
        .into_iter()
        .map(|(path, (old_text, new_text))| {
            let text_diff = TextDiff::from_lines(&old_text, &new_text);
            let mut added = 0usize;
            let mut removed = 0usize;
            for change in text_diff.iter_all_changes() {
                match change.tag() {
                    ChangeTag::Insert => added += 1,
                    ChangeTag::Delete => removed += 1,
                    ChangeTag::Equal => {}
                }
            }
            let unified = text_diff
                .unified_diff()
                .context_radius(3)
                .header(&format!("a/{path}"), &format!("b/{path}"))
                .to_string();
            SessionFileChangeDto {
                path,
                added_lines: added,
                removed_lines: removed,
                unified_diff: unified,
            }
        })
        .collect()
}

fn is_within_allowed_roots(target: &Path, allowed_roots: &[PathBuf]) -> bool {
    if allowed_roots.is_empty() {
        return false;
    }
    allowed_roots.iter().any(|root| {
        fs::canonicalize(root)
            .map(|canon_root| target.starts_with(&canon_root))
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::mac::random_secret;

    #[test]
    fn scoped_file_read_blocks_traversal_outside_workspace() {
        let base = std::env::temp_dir().join(format!("sai_ws_scope_{}", random_secret(6)));
        let ws = base.join("proj");
        let outside = base.join("secret.txt");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("main.rs"), "fn main() {}\n").unwrap();
        fs::write(&outside, "top-secret").unwrap();

        let ok = read_file_scoped(&ws, "main.rs", std::slice::from_ref(&ws))
            .expect("工作区内文件应可读");
        assert_eq!(ok.path, "main.rs");
        assert!(ok.content.contains("fn main"));

        let err = read_file_scoped(&ws, "../secret.txt", std::slice::from_ref(&ws));
        assert!(err.is_err(), "越界路径必须被拒绝");

        let _ = fs::remove_dir_all(&base);
    }
}
