//! 【内置内核】【跨会话持久记忆工具集】结合 Codex `ext/memories` 与 `sai` 记忆机制，提供
//! `memory_list` / `memory_search` / `memory_read` / `memory_write` 四个延迟工具，
//! 同时向外暴露记忆目录摘要供 Jev 预选与 `request_capability` 检索注入。

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::bm25::{Bm25Doc, score_bm25_docs};
use super::exposure::{ToolExposure, ToolSearchMeta};
use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

const MAX_MEMORY_BYTES: usize = 64 * 1024;
const MAX_SUMMARY_CHARS: usize = 200;

/// 单条跨会话记忆元信息摘要（用于 `memory_list`、BM25 搜索与 Jev 路由候选）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryEntrySummary {
    pub name: String,
    pub summary: String,
    pub path: PathBuf,
    pub updated_at: String,
}

/// 列出指定记忆目录下的全部持久化 Markdown 记忆摘要（按名称排序）。
///
/// 参数:
/// - `dir`: 记忆存储根目录
///
/// 返回:
/// - 规范化排序后的记忆摘要列表
pub fn list_memory_summaries(dir: &Path) -> Vec<MemoryEntrySummary> {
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
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// 按名称读取单条持久化记忆正文（防止路径穿越，自动补 `.md` 后缀）。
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

/// 在记忆目录下执行纯 Rust 中英文 BM25 检索。
pub fn search_memories_bm25(
    dir: &Path,
    query: &str,
    limit: usize,
) -> Vec<(MemoryEntrySummary, String, f64)> {
    let summaries = list_memory_summaries(dir);
    if summaries.is_empty() {
        return Vec::new();
    }
    let mut bodies = Vec::with_capacity(summaries.len());
    let mut docs = Vec::with_capacity(summaries.len());
    for item in &summaries {
        let body = std::fs::read_to_string(&item.path).unwrap_or_default();
        let searchable = format!("{} {}\n{}", item.name, item.summary, body);
        docs.push(Bm25Doc::new(searchable));
        bodies.push(body);
    }
    score_bm25_docs(&docs, query, limit)
        .into_iter()
        .map(|(idx, score)| (summaries[idx].clone(), bodies[idx].clone(), score))
        .collect()
}

/// 列出跨会话记忆目录的延迟工具。
pub struct MemoryListTool;

impl KernelTool for MemoryListTool {
    fn name(&self) -> &'static str {
        "memory_list"
    }

    fn description(&self) -> &'static str {
        "List cross-session persistent memory notes with their name, summary, and last-updated timestamp."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Deferred
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "memory",
            keywords: &["memory", "notes", "preferences", "recall", "记忆", "偏好", "笔记"],
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        _args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let dir = resolve_memories_dir(&ctx);
            let items = list_memory_summaries(&dir);
            if items.is_empty() {
                return ToolOutput::ok_text("当前尚无已保存的跨会话记忆条目。");
            }
            let payload: Vec<Value> = items
                .into_iter()
                .map(|m| {
                    json!({
                        "name": m.name,
                        "summary": m.summary,
                        "updated_at": m.updated_at,
                    })
                })
                .collect();
            ToolOutput::ok_text(serde_json::to_string_pretty(&json!({ "memories": payload })).unwrap_or_default())
        })
    }
}

/// 基于纯 Rust BM25 检索跨会话记忆的延迟工具。
pub struct MemorySearchTool;

impl KernelTool for MemorySearchTool {
    fn name(&self) -> &'static str {
        "memory_search"
    }

    fn description(&self) -> &'static str {
        "Search cross-session persistent memory notes using BM25 ranking over names, summaries, and full contents."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Keywords or natural language query to search across memories"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of matching memory notes to return (default 5, max 20)"
                }
            },
            "required": ["query"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Search
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Deferred
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "memory",
            keywords: &["memory", "search", "recall", "preferences", "记忆搜索", "查记忆"],
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(query) = args["query"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return ToolOutput::err_text("memory_search 参数缺失: query 不能为空");
            };
            let limit = args["limit"].as_u64().unwrap_or(5).clamp(1, 20) as usize;
            let dir = resolve_memories_dir(&ctx);
            let hits = search_memories_bm25(&dir, query, limit);
            if hits.is_empty() {
                return ToolOutput::ok_text(format!("未找到与 `{query}` 匹配的跨会话记忆。"));
            }
            let results: Vec<Value> = hits
                .into_iter()
                .map(|(meta, body, score)| {
                    let excerpt: String = body.chars().take(600).collect();
                    json!({
                        "name": meta.name,
                        "summary": meta.summary,
                        "score": (score * 100.0).round() / 100.0,
                        "excerpt": excerpt,
                    })
                })
                .collect();
            ToolOutput::ok_text(
                serde_json::to_string_pretty(&json!({ "query": query, "results": results }))
                    .unwrap_or_default(),
            )
        })
    }
}

/// 读取单条跨会话记忆全文的延迟工具。
pub struct MemoryReadTool;

impl KernelTool for MemoryReadTool {
    fn name(&self) -> &'static str {
        "memory_read"
    }

    fn description(&self) -> &'static str {
        "Read the full Markdown content of a specific cross-session memory note by name."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Memory note name (without .md extension)"
                }
            },
            "required": ["name"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Deferred
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "memory",
            keywords: &["memory", "read", "note", "读记忆", "查看记忆"],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        args["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("memory_read")
            .to_string()
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(name) = args["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return ToolOutput::err_text("memory_read 参数缺失: name 不能为空");
            };
            let dir = resolve_memories_dir(&ctx);
            match read_memory_by_name(&dir, name) {
                Ok(text) => ToolOutput::ok_text(text),
                Err(msg) => ToolOutput::err_text(msg),
            }
        })
    }
}

/// 新增、更新或删除跨会话持久化记忆的延迟工具。
pub struct MemoryWriteTool;

impl KernelTool for MemoryWriteTool {
    fn name(&self) -> &'static str {
        "memory_write"
    }

    fn description(&self) -> &'static str {
        "Create, update, append, or delete a persistent cross-session memory note stored as Markdown. Use concise factual notes (preferences, project conventions, recurring decisions)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Slug-style memory note name (letters, digits, `-`, `_`)"
                },
                "content": {
                    "type": "string",
                    "description": "Markdown content to write or append (omitted when action=delete)"
                },
                "action": {
                    "type": "string",
                    "enum": ["write", "append", "delete"],
                    "description": "Operation mode: write (default overwrite), append, or delete"
                }
            },
            "required": ["name"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Write
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Deferred
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "memory",
            keywords: &["memory", "save", "remember", "note", "写入记忆", "记住", "保存偏好"],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        args["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("memory_write")
            .to_string()
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(raw_name) = args["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return ToolOutput::err_text("memory_write 参数缺失: name 不能为空");
            };
            let key = match sanitize_memory_name(raw_name) {
                Ok(k) => k,
                Err(msg) => return ToolOutput::err_text(msg),
            };
            let action = args["action"].as_str().unwrap_or("write").trim();
            let dir = resolve_memories_dir(&ctx);
            let path = dir.join(format!("{key}.md"));

            let lock = ctx.file_locks.lock_for(&path);
            let _guard = lock.lock().await;

            match action {
                "delete" => {
                    if !path.exists() {
                        return ToolOutput::err_text(format!("记忆 `{key}` 不存在"));
                    }
                    match tokio::fs::remove_file(&path).await {
                        Ok(()) => ToolOutput::ok_text(format!("已删除跨会话记忆 `{key}`。")),
                        Err(e) => ToolOutput::err_text(format!("删除记忆 `{key}` 失败: {e}")),
                    }
                }
                "write" | "append" => {
                    let Some(content) = args["content"].as_str() else {
                        return ToolOutput::err_text("memory_write 参数缺失: content 不能为空");
                    };
                    if let Err(e) = tokio::fs::create_dir_all(&dir).await {
                        return ToolOutput::err_text(format!("创建记忆目录失败: {e}"));
                    }
                    let final_text = if action == "append" && path.is_file() {
                        let existing = tokio::fs::read_to_string(&path).await.unwrap_or_default();
                        if existing.ends_with('\n') || existing.is_empty() {
                            format!("{existing}{content}")
                        } else {
                            format!("{existing}\n{content}")
                        }
                    } else {
                        content.to_string()
                    };
                    if final_text.len() > MAX_MEMORY_BYTES {
                        return ToolOutput::err_text(format!(
                            "记忆 `{key}` 超出 {} 字节上限",
                            MAX_MEMORY_BYTES
                        ));
                    }
                    match tokio::fs::write(&path, final_text).await {
                        Ok(()) => ToolOutput::ok_text(format!(
                            "已保存跨会话记忆 `{key}`（{}）。",
                            path.display()
                        )),
                        Err(e) => ToolOutput::err_text(format!("写入记忆 `{key}` 失败: {e}")),
                    }
                }
                other => ToolOutput::err_text(format!(
                    "memory_write 不支持的 action `{other}`，仅支持 write / append / delete"
                )),
            }
        })
    }
}

fn resolve_memories_dir(ctx: &ToolContext) -> PathBuf {
    ctx.memories_dir
        .clone()
        .unwrap_or_else(crate::paths::kernel_memories_dir)
}

/// 严格校验记忆名称（仅允许安全标识符字符，防止路径穿越）。
pub(crate) fn sanitize_memory_name(raw: &str) -> Result<String, String> {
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
        .find(|l| !l.is_empty() && *l != "---")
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
