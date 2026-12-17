//! 【内置内核】【跨会话持久记忆工具集】结合 Codex `ext/memories` 与 `sai` 记忆机制，提供
//! `memory_list` / `memory_search` / `memory_read` / `memory_write` 四个延迟工具，
//! 同时向外暴露记忆目录摘要供 Jev 预选与 `request_capability` 检索注入。

use std::path::PathBuf;

use serde_json::{Value, json};

use super::exposure::{ToolExposure, ToolSearchMeta};
use super::memory_scope::{
    MemoryScope, ensure_project_metadata, resolve_project_memory_dir, split_scoped_name,
};
use super::memory_store::MAX_MEMORY_BYTES;
pub use super::memory_store::{
    MemoryEntrySummary, delete_memory_by_name, delete_scoped_memory, list_memory_summaries,
    list_scoped_memory_summaries, read_memory_by_name, read_scoped_memory, sanitize_memory_name,
    search_memories_bm25, search_scoped_memories_bm25, write_memory_by_name, write_scoped_memory,
};
use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

/// 列出跨会话记忆目录的延迟工具。
pub struct MemoryListTool;

impl KernelTool for MemoryListTool {
    fn name(&self) -> &'static str {
        "memory_list"
    }

    fn description(&self) -> &'static str {
        "List cross-session persistent memory notes (project-scoped and global) with their scope, name, summary, and last-updated timestamp."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "scope": {
                    "type": "string",
                    "enum": ["all", "project", "global"],
                    "description": "Filter by scope: all (default), project (current repository), or global (cross-project)"
                }
            },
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
            keywords: &[
                "memory",
                "notes",
                "preferences",
                "recall",
                "记忆",
                "偏好",
                "笔记",
            ],
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let root = resolve_memories_dir(&ctx);
            let cwd_str = ctx.cwd.to_string_lossy();
            let filter = parse_optional_scope_filter(args["scope"].as_str());
            let items = list_scoped_memory_summaries(&root, Some(cwd_str.as_ref()), filter);
            if items.is_empty() {
                return ToolOutput::ok_text("当前尚无已保存的跨会话记忆条目。");
            }
            let payload: Vec<Value> = items
                .into_iter()
                .map(|m| {
                    let mut obj = json!({
                        "scope": m.scope.as_str(),
                        "name": m.name,
                        "summary": m.summary,
                        "updated_at": m.updated_at,
                    });
                    if let Some(proj) = m.project_label {
                        obj["project"] = Value::String(proj);
                    }
                    obj
                })
                .collect();
            ToolOutput::ok_text(
                serde_json::to_string_pretty(&json!({ "memories": payload })).unwrap_or_default(),
            )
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
        "Search cross-session persistent memory notes (project and global) using BM25 ranking over names, summaries, and full contents."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Keywords or natural language query to search across memories"
                },
                "scope": {
                    "type": "string",
                    "enum": ["all", "project", "global"],
                    "description": "Filter search scope: all (default), project, or global"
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
            keywords: &[
                "memory",
                "search",
                "recall",
                "preferences",
                "记忆搜索",
                "查记忆",
            ],
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(query) = args["query"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ToolOutput::err_text("memory_search 参数缺失: query 不能为空");
            };
            let limit = args["limit"].as_u64().unwrap_or(5).clamp(1, 20) as usize;
            let root = resolve_memories_dir(&ctx);
            let cwd_str = ctx.cwd.to_string_lossy();
            let filter = parse_optional_scope_filter(args["scope"].as_str());
            let hits =
                search_scoped_memories_bm25(&root, Some(cwd_str.as_ref()), filter, query, limit);
            if hits.is_empty() {
                return ToolOutput::ok_text(format!("未找到与 `{query}` 匹配的跨会话记忆。"));
            }
            let results: Vec<Value> = hits
                .into_iter()
                .map(|(meta, body, score)| {
                    let excerpt: String = body.chars().take(600).collect();
                    json!({
                        "scope": meta.scope.as_str(),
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
        "Read the full Markdown content of a specific project or global cross-session memory note by name."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Memory note name (without .md extension; may optionally include project: or global: prefix)"
                },
                "scope": {
                    "type": "string",
                    "enum": ["project", "global"],
                    "description": "Optional target scope; when omitted, checks current project memories first then global"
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
            let Some(name) = args["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ToolOutput::err_text("memory_read 参数缺失: name 不能为空");
            };
            let root = resolve_memories_dir(&ctx);
            let cwd_str = ctx.cwd.to_string_lossy();
            let explicit_scope = args["scope"].as_str().and_then(MemoryScope::parse);
            match read_scoped_memory(&root, Some(cwd_str.as_ref()), name, explicit_scope) {
                Ok((_, _, text)) => ToolOutput::ok_text(text),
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
        "Create, update, append, or delete a persistent cross-session memory note stored as Markdown. Specify scope=\"project\" for repository-specific architecture/commands/pitfalls or scope=\"global\" for cross-project user preferences."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Slug-style memory note name (letters, digits, `-`, `_`; may include project: or global: prefix)"
                },
                "scope": {
                    "type": "string",
                    "enum": ["project", "global"],
                    "description": "Target scope: project (current repository, default when workspace is active) or global (cross-project preferences)"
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
            keywords: &[
                "memory",
                "save",
                "remember",
                "note",
                "写入记忆",
                "记住",
                "保存偏好",
            ],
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
            let Some(raw_name) = args["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ToolOutput::err_text("memory_write 参数缺失: name 不能为空");
            };
            let (prefix_scope, pure_name) = split_scoped_name(raw_name);
            let key = match sanitize_memory_name(pure_name) {
                Ok(k) => k,
                Err(msg) => return ToolOutput::err_text(msg),
            };
            let explicit_scope = args["scope"].as_str().and_then(MemoryScope::parse);
            let action = args["action"].as_str().unwrap_or("write").trim();
            let root = resolve_memories_dir(&ctx);
            let cwd_str = ctx.cwd.to_string_lossy();
            let proj_resolved = resolve_project_memory_dir(&root, cwd_str.as_ref());

            // 1. 按动作类型确定目标作用域与落盘目录
            let target_scope = match explicit_scope.or(prefix_scope) {
                Some(s) => s,
                None if action == "delete" => {
                    if proj_resolved
                        .as_ref()
                        .is_some_and(|(_, dir)| dir.join(format!("{key}.md")).exists())
                    {
                        MemoryScope::Project
                    } else {
                        MemoryScope::Global
                    }
                }
                None => {
                    if proj_resolved.is_some() {
                        MemoryScope::Project
                    } else {
                        MemoryScope::Global
                    }
                }
            };
            let (dir, project_identity) = match target_scope {
                MemoryScope::Project => match proj_resolved {
                    Some((id, dir)) => (dir, Some(id)),
                    None => {
                        return ToolOutput::err_text(
                            "当前会话缺少有效工作区目录，无法定位项目记忆目录",
                        );
                    }
                },
                MemoryScope::Global => (root, None),
            };
            let path = dir.join(format!("{key}.md"));

            let lock = ctx.file_locks.lock_for(&path);
            let _guard = lock.lock().await;

            // 2. 按写入、追加或删除分支执行并维护项目元信息
            match action {
                "delete" => {
                    if !path.exists() {
                        return ToolOutput::err_text(format!(
                            "{}记忆 `{key}` 不存在",
                            target_scope.label_zh()
                        ));
                    }
                    match tokio::fs::remove_file(&path).await {
                        Ok(()) => ToolOutput::ok_text(format!(
                            "已删除{}记忆 `{key}`。",
                            target_scope.label_zh()
                        )),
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
                        Ok(()) => {
                            if let Some(id) = project_identity.as_ref() {
                                ensure_project_metadata(&dir, id);
                            }
                            ToolOutput::ok_text(format!(
                                "已保存{}记忆 `{key}`（{}）。",
                                target_scope.label_zh(),
                                path.display()
                            ))
                        }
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

fn parse_optional_scope_filter(raw: Option<&str>) -> Option<MemoryScope> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") || trimmed == "全部" {
        return None;
    }
    MemoryScope::parse(trimmed)
}

fn resolve_memories_dir(ctx: &ToolContext) -> PathBuf {
    ctx.memories_dir
        .clone()
        .unwrap_or_else(crate::paths::kernel_memories_dir)
}
