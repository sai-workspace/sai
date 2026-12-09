//! 【内置内核】【双作用域记忆持久化存储与 BM25 检索】负责项目记忆与全局记忆的列表扫描、
//! 读写、追加、删除、安全命名校验以及纯 Rust 中英文 BM25 检索，供记忆工具、Jev 路由、
//! 斜杠命令以及 TUI/GUI 记忆管理面板共享复用。

use std::path::{Path, PathBuf};

use super::bm25::{Bm25Doc, score_bm25_docs};
use super::memory_scope::{
    MemoryScope, ensure_project_metadata, resolve_project_memory_dir, split_scoped_name,
};

pub(crate) const MAX_MEMORY_BYTES: usize = 64 * 1024;
const MAX_SUMMARY_CHARS: usize = 200;

/// 单条跨会话记忆元信息摘要（用于 `memory_list`、BM25 搜索、Jev 路由与前端列表展示）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryEntrySummary {
    pub name: String,
    pub summary: String,
    pub path: PathBuf,
    pub updated_at: String,
    /// 记忆作用域（`Project` 项目级 / `Global` 全局级）
    pub scope: MemoryScope,
    /// 项目记忆对应的可读项目标签（全局记忆为 `None`）
    pub project_label: Option<String>,
}

/// 列出指定记忆目录下的全部持久化 Markdown 记忆摘要（按名称排序，默认标记为 `Global` 以兼容旧调用）。
///
/// 参数:
/// - `dir`: 记忆存储根目录
///
/// 返回:
/// - 规范化排序后的记忆摘要列表
pub fn list_memory_summaries(dir: &Path) -> Vec<MemoryEntrySummary> {
    list_memory_summaries_in_scope(dir, MemoryScope::Global, None)
}

/// 列出指定目录并附带作用域与项目标签的记忆摘要列表。
fn list_memory_summaries_in_scope(
    dir: &Path,
    scope: MemoryScope,
    project_label: Option<&str>,
) -> Vec<MemoryEntrySummary> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let summary = extract_memory_summary(&content);
        let updated_at = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .map(|t| {
                let dt: chrono::DateTime<chrono::Utc> = t.into();
                dt.format("%Y-%m-%d %H:%M UTC").to_string()
            })
            .unwrap_or_default();
        out.push(MemoryEntrySummary {
            name: stem.to_string(),
            summary,
            path,
            updated_at,
            scope,
            project_label: project_label.map(ToOwned::to_owned),
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// 【内置内核】【按作用域列出项目与全局记忆摘要】汇总当前工作区项目记忆与全局记忆，
/// 按“项目优先、组内按名称升序”排列。
///
/// 参数:
/// - `memories_root`: 记忆总根目录
/// - `cwd`: 当前工作区路径（为空时仅列出全局记忆）
/// - `filter`: 可选作用域过滤（`None` 表示全部）
///
/// 返回:
/// - 合并排序后的双作用域记忆摘要列表
pub fn list_scoped_memory_summaries(
    memories_root: &Path,
    cwd: Option<&str>,
    filter: Option<MemoryScope>,
) -> Vec<MemoryEntrySummary> {
    let mut out = Vec::new();
    // 1. 收集当前项目级记忆（仅在 cwd 有效时解析隔离目录）
    if matches!(filter, None | Some(MemoryScope::Project))
        && let Some(cwd_str) = cwd
        && let Some((identity, proj_dir)) = resolve_project_memory_dir(memories_root, cwd_str)
    {
        out.extend(list_memory_summaries_in_scope(
            &proj_dir,
            MemoryScope::Project,
            Some(&identity.label),
        ));
    }
    // 2. 收集全局级记忆
    if matches!(filter, None | Some(MemoryScope::Global)) {
        out.extend(list_memory_summaries_in_scope(
            memories_root,
            MemoryScope::Global,
            None,
        ));
    }
    out
}

/// 【内置内核】【按作用域读取单条记忆】支持 `project:name` / `global:name` 前缀或显式 `scope`；
/// 未指定作用域时优先查找当前项目记忆，未命中则回退全局记忆。
///
/// 参数:
/// - `memories_root`: 记忆总根目录
/// - `cwd`: 当前工作区路径
/// - `raw_name`: 记忆名称（可带作用域前缀）
/// - `scope`: 可选显式作用域
///
/// 返回:
/// - 成功返回 `(命中的作用域, 规范记忆名, Markdown 正文)`，失败返回中文错误信息
pub fn read_scoped_memory(
    memories_root: &Path,
    cwd: Option<&str>,
    raw_name: &str,
    scope: Option<MemoryScope>,
) -> Result<(MemoryScope, String, String), String> {
    let (prefix_scope, pure_name) = split_scoped_name(raw_name);
    let key = sanitize_memory_name(pure_name)?;
    let resolved_scope = scope.or(prefix_scope);

    match resolved_scope {
        Some(MemoryScope::Project) => {
            let Some((_, proj_dir)) =
                cwd.and_then(|c| resolve_project_memory_dir(memories_root, c))
            else {
                return Err("当前会话缺少有效工作区目录，无法定位项目记忆".into());
            };
            let text = read_memory_by_name(&proj_dir, &key)?;
            Ok((MemoryScope::Project, key, text))
        }
        Some(MemoryScope::Global) => {
            let text = read_memory_by_name(memories_root, &key)?;
            Ok((MemoryScope::Global, key, text))
        }
        None => {
            if let Some((_, proj_dir)) =
                cwd.and_then(|c| resolve_project_memory_dir(memories_root, c))
                && proj_dir.join(format!("{key}.md")).is_file()
            {
                let text = read_memory_by_name(&proj_dir, &key)?;
                return Ok((MemoryScope::Project, key, text));
            }
            let text = read_memory_by_name(memories_root, &key)?;
            Ok((MemoryScope::Global, key, text))
        }
    }
}

/// 【内置内核】【按作用域写入或追加记忆】将 Markdown 正文落盘至项目记忆目录或全局根目录，
/// 并在写入项目记忆时自动维护 `.project.json` 元信息。
///
/// 参数:
/// - `memories_root`: 记忆总根目录
/// - `cwd`: 当前工作区路径
/// - `scope`: 目标作用域（`Project` 或 `Global`）
/// - `raw_name`: 记忆名称（若附带 `project:`/`global:` 前缀将自动剥离）
/// - `content`: Markdown 正文
/// - `append`: 是否追加写入
///
/// 返回:
/// - 成功返回 `(实际作用域, 规范名称, 落盘绝对路径)`
pub fn write_scoped_memory(
    memories_root: &Path,
    cwd: Option<&str>,
    scope: MemoryScope,
    raw_name: &str,
    content: &str,
    append: bool,
) -> Result<(MemoryScope, String, PathBuf), String> {
    let (_, pure_name) = split_scoped_name(raw_name);
    match scope {
        MemoryScope::Project => {
            let Some((identity, proj_dir)) =
                cwd.and_then(|c| resolve_project_memory_dir(memories_root, c))
            else {
                return Err("当前会话缺少有效工作区目录，无法写入项目记忆".into());
            };
            let (key, path) = write_memory_by_name(&proj_dir, pure_name, content, append)?;
            ensure_project_metadata(&proj_dir, &identity);
            Ok((MemoryScope::Project, key, path))
        }
        MemoryScope::Global => {
            let (key, path) = write_memory_by_name(memories_root, pure_name, content, append)?;
            Ok((MemoryScope::Global, key, path))
        }
    }
}

/// 【内置内核】【按作用域删除记忆】未指定作用域时优先删除当前项目同名记忆，否则删除全局记忆。
///
/// 参数:
/// - `memories_root`: 记忆总根目录
/// - `cwd`: 当前工作区路径
/// - `scope`: 可选显式作用域
/// - `raw_name`: 记忆名称（可带 `project:`/`global:` 前缀）
///
/// 返回:
/// - 成功返回 `(删除所在作用域, 规范记忆名)`
pub fn delete_scoped_memory(
    memories_root: &Path,
    cwd: Option<&str>,
    scope: Option<MemoryScope>,
    raw_name: &str,
) -> Result<(MemoryScope, String), String> {
    let (prefix_scope, pure_name) = split_scoped_name(raw_name);
    let key = sanitize_memory_name(pure_name)?;
    let resolved_scope = scope.or(prefix_scope);

    match resolved_scope {
        Some(MemoryScope::Project) => {
            let Some((_, proj_dir)) =
                cwd.and_then(|c| resolve_project_memory_dir(memories_root, c))
            else {
                return Err("当前会话缺少有效工作区目录，无法定位项目记忆".into());
            };
            let deleted = delete_memory_by_name(&proj_dir, &key)?;
            Ok((MemoryScope::Project, deleted))
        }
        Some(MemoryScope::Global) => {
            let deleted = delete_memory_by_name(memories_root, &key)?;
            Ok((MemoryScope::Global, deleted))
        }
        None => {
            if let Some((_, proj_dir)) =
                cwd.and_then(|c| resolve_project_memory_dir(memories_root, c))
                && proj_dir.join(format!("{key}.md")).exists()
            {
                let deleted = delete_memory_by_name(&proj_dir, &key)?;
                return Ok((MemoryScope::Project, deleted));
            }
            let deleted = delete_memory_by_name(memories_root, &key)?;
            Ok((MemoryScope::Global, deleted))
        }
    }
}

/// 按名称读取单条持久化记忆正文（防止路径穿越，自动补 `.md` 后缀）。
///
/// 参数:
/// - `dir`: 记忆目录
/// - `raw_name`: 记忆名
///
/// 返回:
/// - 成功返回正文文本
pub fn read_memory_by_name(dir: &Path, raw_name: &str) -> Result<String, String> {
    let key = sanitize_memory_name(raw_name)?;
    let path = dir.join(format!("{key}.md"));
    std::fs::read_to_string(&path).map_err(|e| format!("读取记忆 `{key}` 失败: {e}"))
}

/// 【内置内核】【写入或追加跨会话记忆】校验安全名称与 64KB 容量上限后落盘为 `<name>.md`。
///
/// 参数:
/// - `dir`: 记忆存储根目录
/// - `raw_name`: 记忆名称（自动去除 `.md` 后缀并校验字符）
/// - `content`: Markdown 正文内容
/// - `append`: 为 `true` 时在已有正文末尾换行追加，否则覆写
///
/// 返回:
/// - 成功返回 `(规范名称, 落盘绝对路径)`，失败返回中文错误信息
pub fn write_memory_by_name(
    dir: &Path,
    raw_name: &str,
    content: &str,
    append: bool,
) -> Result<(String, PathBuf), String> {
    // 1. 校验记忆名称并计算最终落盘正文
    let key = sanitize_memory_name(raw_name)?;
    let path = dir.join(format!("{key}.md"));
    let final_text = if append && path.is_file() {
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        if existing.ends_with('\n') || existing.is_empty() {
            format!("{existing}{content}")
        } else {
            format!("{existing}\n{content}")
        }
    } else {
        content.to_string()
    };
    if final_text.len() > MAX_MEMORY_BYTES {
        return Err(format!("记忆 `{key}` 超出 {} 字节上限", MAX_MEMORY_BYTES));
    }

    // 2. 创建目录并写入文件
    std::fs::create_dir_all(dir).map_err(|e| format!("创建记忆目录失败: {e}"))?;
    std::fs::write(&path, final_text).map_err(|e| format!("写入记忆 `{key}` 失败: {e}"))?;
    Ok((key, path))
}

/// 【内置内核】【删除跨会话记忆】按安全名称删除对应 `<name>.md` 文件。
///
/// 参数:
/// - `dir`: 记忆存储根目录
/// - `raw_name`: 记忆名称
///
/// 返回:
/// - 成功返回规范记忆名，不存在或删除失败返回中文错误信息
pub fn delete_memory_by_name(dir: &Path, raw_name: &str) -> Result<String, String> {
    let key = sanitize_memory_name(raw_name)?;
    let path = dir.join(format!("{key}.md"));
    if !path.exists() {
        return Err(format!("记忆 `{key}` 不存在"));
    }
    std::fs::remove_file(&path).map_err(|e| format!("删除记忆 `{key}` 失败: {e}"))?;
    Ok(key)
}

/// 在单目录下执行纯 Rust 中英文 BM25 检索（兼容既有单目录调用）。
pub fn search_memories_bm25(
    dir: &Path,
    query: &str,
    limit: usize,
) -> Vec<(MemoryEntrySummary, String, f64)> {
    score_memory_entries_bm25(list_memory_summaries(dir), query, limit)
}

/// 【内置内核】【双作用域 BM25 记忆检索】在当前项目记忆与全局记忆范围内执行纯 Rust 中英文 BM25 检索。
///
/// 参数:
/// - `memories_root`: 记忆总根目录
/// - `cwd`: 当前工作区路径
/// - `filter`: 可选作用域过滤（`None` 表示同时检索项目与全局）
/// - `query`: 查询关键词或自然语言
/// - `limit`: 返回上限
///
/// 返回:
/// - 按相关度降序排列的 `(记忆摘要, 原文内容, BM25 分数)` 列表
pub fn search_scoped_memories_bm25(
    memories_root: &Path,
    cwd: Option<&str>,
    filter: Option<MemoryScope>,
    query: &str,
    limit: usize,
) -> Vec<(MemoryEntrySummary, String, f64)> {
    let summaries = list_scoped_memory_summaries(memories_root, cwd, filter);
    score_memory_entries_bm25(summaries, query, limit)
}

fn score_memory_entries_bm25(
    summaries: Vec<MemoryEntrySummary>,
    query: &str,
    limit: usize,
) -> Vec<(MemoryEntrySummary, String, f64)> {
    if summaries.is_empty() {
        return Vec::new();
    }
    let mut bodies = Vec::with_capacity(summaries.len());
    let mut docs = Vec::with_capacity(summaries.len());
    for item in &summaries {
        let body = std::fs::read_to_string(&item.path).unwrap_or_default();
        let searchable = format!(
            "{} {} {}\n{}",
            item.scope.as_str(),
            item.name,
            item.summary,
            body
        );
        docs.push(Bm25Doc::new(searchable));
        bodies.push(body);
    }
    score_bm25_docs(&docs, query, limit)
        .into_iter()
        .map(|(idx, score)| (summaries[idx].clone(), bodies[idx].clone(), score))
        .collect()
}

/// 严格校验记忆名称（仅允许安全标识符字符，防止路径穿越）。
pub fn sanitize_memory_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().strip_suffix(".md").unwrap_or(raw.trim());
    if trimmed.is_empty() || trimmed.len() > 80 {
        return Err("记忆名称长度必须在 1..=80 字符之间".into());
    }
    if trimmed.contains("..") || trimmed.contains('/') || trimmed.contains('\\') {
        return Err("记忆名称不得包含路径分隔符或 `..`".into());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err("记忆名称仅允许字母、数字、汉字、`-`、`_`、`.`".into());
    }
    Ok(trimmed.to_string())
}

fn extract_memory_summary(content: &str) -> String {
    let first = content
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && *l != "---" && !l.starts_with("<!--"))
        .unwrap_or("(empty)")
        .trim_start_matches('#')
        .trim();
    if first.chars().count() <= MAX_SUMMARY_CHARS {
        first.to_string()
    } else {
        let head: String = first.chars().take(MAX_SUMMARY_CHARS).collect();
        format!("{head}…")
    }
}
