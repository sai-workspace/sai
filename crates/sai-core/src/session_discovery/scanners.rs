//! 【Winc Agent】【多后端本地会话扫描器】只读解析内置内核、`agy`、`codex` 与 `claude` 的本地会话索引，
//! 仅读取文件头部有限行数并按修改时间截断，避免在大目录中产生内存或耗时峰值。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde_json::Value;

use anyhow::{Context, Result, anyhow};

use crate::acp::SessionSummary;
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::paths;

use super::{clean_title, format_unix_secs, pick_meaningful_user_title};

/// 单个 JSONL 会话文件头部最多扫描的行数上限，避免读取体积庞大的历史轨迹。
const MAX_SCAN_LINES: usize = 64;

/// 扫描内置内核 JSONL 会话目录并按最近修改时间限制条数。
///
/// 参数:
/// - `root`: 内置会话根目录
/// - `limit`: 最多返回的会话数
///
/// 返回:
/// - 带 `backend = "builtin"` 标识的历史会话列表
pub(super) fn scan_builtin_sessions(root: &Path, limit: usize) -> Vec<SessionSummary> {
    if !root.is_dir() {
        return Vec::new();
    }
    let mut list = JsonlSessionStore::new(root.to_path_buf()).list(None);
    for s in &mut list {
        s.backend = "builtin".to_owned();
    }
    list.truncate(limit);
    list
}

/// 扫描 Antigravity CLI 历史记录（`history.jsonl` + `brain/*/transcript.jsonl`）。
///
/// 参数:
/// - `agy_root`: Antigravity CLI 数据目录
/// - `limit`: 最多返回的会话数
///
/// 返回:
/// - 带 `backend = "agy"` 标识的历史会话列表
pub(super) fn scan_agy_sessions(agy_root: &Path, limit: usize) -> Vec<SessionSummary> {
    if !agy_root.is_dir() {
        return Vec::new();
    }
    let mut by_id: HashMap<String, (i64, SessionSummary)> = HashMap::new();

    // 1. 解析 history.jsonl（按 conversationId 聚合最新时间、工作区与首条非命令提问）
    let history_path = agy_root.join("history.jsonl");
    if let Ok(file) = File::open(&history_path) {
        let reader = BufReader::new(file);
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let Some(cid) = val["conversationId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let ts_ms = val["timestamp"].as_i64().unwrap_or(0);
            let ts_secs = if ts_ms > 10_000_000_000 {
                ts_ms / 1000
            } else {
                ts_ms
            };
            let workspace = val["workspace"].as_str().unwrap_or("").trim();
            let display = val["display"].as_str().unwrap_or("").trim();
            let is_slash =
                val["type"].as_str() == Some("slash_command") || display.starts_with('/');
            let entry = by_id.entry(cid.to_owned()).or_insert_with(|| {
                (
                    ts_secs,
                    SessionSummary {
                        session_id: cid.to_owned(),
                        cwd: workspace.to_owned(),
                        title: String::new(),
                        updated_at: format_unix_secs(ts_secs),
                        backend: "agy".to_owned(),
                        parent_session_id: None,
                    },
                )
            });
            if ts_secs >= entry.0 {
                entry.0 = ts_secs;
                entry.1.updated_at = format_unix_secs(ts_secs);
            }
            if !workspace.is_empty() {
                entry.1.cwd = workspace.to_owned();
            }
            if !display.is_empty() && !is_slash && entry.1.title.is_empty() {
                entry.1.title = clean_title(display);
            }
        }
    }

    // 2. 补充扫描最近修改的 brain/<uuid>/.system_generated/logs/transcript.jsonl，提取标题与工作区
    let brain_dir = agy_root.join("brain");
    if brain_dir.is_dir() {
        let mut dirs: Vec<(SystemTime, PathBuf, String)> = std::fs::read_dir(&brain_dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter_map(|e| {
                let p = e.path();
                if !p.is_dir() {
                    return None;
                }
                let name = e.file_name().to_str()?.trim().to_owned();
                if !paths::is_safe_session_id(&name) {
                    return None;
                }
                let tp = paths::agy_transcript_path(&brain_dir, &name)?;
                let meta = std::fs::metadata(&tp).ok()?;
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                Some((mtime, tp, name))
            })
            .collect();
        dirs.sort_by_key(|d| std::cmp::Reverse(d.0));

        for (mtime, tp, cid) in dirs.into_iter().take(limit) {
            let needs_parse = by_id
                .get(&cid)
                .is_none_or(|(_, s)| s.title.is_empty() || s.cwd.is_empty());
            if !needs_parse {
                continue;
            }
            let (title, cwd, created_at) = parse_agy_transcript_meta(&tp);
            let mtime_dt: DateTime<Utc> = mtime.into();
            let ts = mtime_dt.timestamp();
            let updated = if !created_at.is_empty() {
                created_at
            } else {
                mtime_dt.to_rfc3339()
            };
            let entry = by_id.entry(cid.clone()).or_insert_with(|| {
                (
                    ts,
                    SessionSummary {
                        session_id: cid,
                        cwd: String::new(),
                        title: String::new(),
                        updated_at: updated.clone(),
                        backend: "agy".to_owned(),
                        parent_session_id: None,
                    },
                )
            });
            if entry.1.title.is_empty() && !title.is_empty() {
                entry.1.title = title;
            }
            if entry.1.cwd.is_empty() && !cwd.is_empty() {
                entry.1.cwd = cwd;
            }
            if ts > entry.0 {
                entry.0 = ts;
                entry.1.updated_at = mtime_dt.to_rfc3339();
            }
        }
    }

    let mut rows: Vec<(i64, SessionSummary)> = by_id.into_values().collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    rows.into_iter().take(limit).map(|(_, s)| s).collect()
}

/// 扫描 OpenAI Codex rollout JSONL 会话（递归 `~/.codex/sessions/YYYY/MM/DD/*.jsonl`）。
///
/// 参数:
/// - `root`: Codex 会话根目录
/// - `limit`: 最多返回的会话数
///
/// 返回:
/// - 带 `backend = "codex"` 标识的历史会话列表
pub(super) fn scan_codex_sessions(root: &Path, limit: usize) -> Vec<SessionSummary> {
    if !root.is_dir() {
        return Vec::new();
    }
    let mut files = Vec::new();
    collect_jsonl_files_recursive(root, 4, &mut files);
    files.sort_by_key(|f| std::cmp::Reverse(f.0));

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (mtime, path) in files.into_iter().take(limit * 2) {
        if out.len() >= limit {
            break;
        }
        if let Some(summary) = parse_codex_rollout(&path, mtime)
            && seen.insert(summary.session_id.clone())
        {
            out.push(summary);
        }
    }
    out
}

/// 扫描 Claude Code 项目目录中的历史会话 JSONL（忽略子代理 `agent-*` 文件与侧链记录）。
///
/// 参数:
/// - `root`: Claude 项目会话根目录
/// - `limit`: 最多返回的会话数
///
/// 返回:
/// - 带 `backend = "claude"` 标识的历史会话列表
pub(super) fn scan_claude_sessions(root: &Path, limit: usize) -> Vec<SessionSummary> {
    if !root.is_dir() {
        return Vec::new();
    }
    let mut files = Vec::new();
    collect_jsonl_files_recursive(root, 2, &mut files);
    files.sort_by_key(|f| std::cmp::Reverse(f.0));

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (mtime, path) in files.into_iter().take(limit * 2) {
        if out.len() >= limit {
            break;
        }
        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if fname.starts_with("agent-") {
            continue;
        }
        if let Some(summary) = parse_claude_session(&path, mtime)
            && seen.insert(summary.session_id.clone())
        {
            out.push(summary);
        }
    }
    out
}

/// 从 AGY `transcript.jsonl` 头部提取首个 `<USER_REQUEST>` 标题、工作区路径与时间。
fn parse_agy_transcript_meta(path: &Path) -> (String, String, String) {
    let Ok(file) = File::open(path) else {
        return (String::new(), String::new(), String::new());
    };
    let reader = BufReader::new(file);
    let mut title = String::new();
    let mut cwd = String::new();
    let mut created_at = String::new();

    for line in reader.lines().take(16).map_while(Result::ok) {
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if created_at.is_empty()
            && let Some(ts) = val["created_at"].as_str()
        {
            created_at = ts.to_owned();
        }
        if val["type"].as_str() == Some("USER_INPUT")
            && let Some(content) = val["content"].as_str()
        {
            if title.is_empty() {
                let raw_req = extract_tag_inner(content, "<USER_REQUEST>", "</USER_REQUEST>")
                    .unwrap_or(content);
                title = clean_title(raw_req);
            }
            if cwd.is_empty() {
                cwd = extract_agy_workspace_from_content(content);
            }
            if !title.is_empty() && !cwd.is_empty() {
                break;
            }
        }
    }
    (title, cwd, created_at)
}

/// 从 AGY `USER_INPUT` 元数据段提取活跃工作区路径。
fn extract_agy_workspace_from_content(content: &str) -> String {
    let mut after_active_header = false;
    for line in content.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Command Working Directory:") {
            let p = rest.trim();
            if !p.is_empty() {
                return p.to_owned();
            }
        }
        if t.eq_ignore_ascii_case("Active Workspaces:") {
            after_active_header = true;
            continue;
        }
        if after_active_header {
            if let Some(rest) = t.strip_prefix("- ") {
                let p = rest.trim();
                if !p.is_empty() {
                    return p.to_owned();
                }
            } else if !t.is_empty() {
                after_active_header = false;
            }
        }
    }
    String::new()
}

/// 解析单个 Codex rollout JSONL 文件的头部元信息与首条真实用户提问。
fn parse_codex_rollout(path: &Path, mtime: SystemTime) -> Option<SessionSummary> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);
    let mut session_id = String::new();
    let mut cwd = String::new();
    let mut title = String::new();

    for line in reader.lines().take(MAX_SCAN_LINES).map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        match val["type"].as_str() {
            Some("session_meta") => {
                let payload = &val["payload"];
                if session_id.is_empty() {
                    session_id = payload["session_id"]
                        .as_str()
                        .or_else(|| payload["id"].as_str())
                        .unwrap_or("")
                        .trim()
                        .to_owned();
                }
                if cwd.is_empty() {
                    cwd = payload["cwd"].as_str().unwrap_or("").trim().to_owned();
                }
            }
            Some("event_msg") => {
                let payload = &val["payload"];
                if title.is_empty() && payload["type"].as_str() == Some("user_message") {
                    let msg = payload["message"]
                        .as_str()
                        .or_else(|| payload["text"].as_str())
                        .unwrap_or("");
                    if let Some(t) = pick_meaningful_user_title(msg) {
                        title = t;
                    }
                }
            }
            Some("response_item") => {
                let payload = &val["payload"];
                if title.is_empty()
                    && payload["role"].as_str() == Some("user")
                    && let Some(content) = payload["content"].as_array()
                {
                    for part in content {
                        if let Some(text) = part["text"].as_str()
                            && let Some(t) = pick_meaningful_user_title(text)
                        {
                            title = t;
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
        if !session_id.is_empty() && !cwd.is_empty() && !title.is_empty() {
            break;
        }
    }

    if session_id.is_empty() {
        return None;
    }
    let mtime_dt: DateTime<Utc> = mtime.into();
    Some(SessionSummary {
        session_id,
        cwd,
        title,
        updated_at: mtime_dt.to_rfc3339(),
        backend: "codex".to_owned(),
        parent_session_id: None,
    })
}

/// 解析单个 Claude Code JSONL 文件中的会话 ID、工作目录与首条用户消息。
fn parse_claude_session(path: &Path, mtime: SystemTime) -> Option<SessionSummary> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);
    let mut session_id = String::new();
    let mut cwd = String::new();
    let mut title = String::new();
    let mut saw_sidechain = false;

    for line in reader.lines().take(MAX_SCAN_LINES).map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val["isSidechain"].as_bool() == Some(true) {
            saw_sidechain = true;
            break;
        }
        if session_id.is_empty()
            && let Some(sid) = val["sessionId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            session_id = sid.to_owned();
        }
        if cwd.is_empty() {
            if let Some(c) = val["cwd"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                cwd = c.to_owned();
            } else if let Some(c) = val["attachment"]["snapshot"]["workingDirectory"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                cwd = c.to_owned();
            }
        }
        if title.is_empty() && val["type"].as_str() == Some("user") {
            let content = &val["message"]["content"];
            if let Some(s) = content.as_str()
                && let Some(t) = pick_meaningful_user_title(s)
            {
                title = t;
            } else if let Some(arr) = content.as_array() {
                for part in arr {
                    if let Some(s) = part["text"].as_str()
                        && let Some(t) = pick_meaningful_user_title(s)
                    {
                        title = t;
                        break;
                    }
                }
            }
        }
        if !session_id.is_empty() && !cwd.is_empty() && !title.is_empty() {
            break;
        }
    }

    if saw_sidechain {
        return None;
    }
    if session_id.is_empty() {
        session_id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .trim()
            .to_owned();
    }
    if session_id.is_empty() {
        return None;
    }
    let mtime_dt: DateTime<Utc> = mtime.into();
    Some(SessionSummary {
        session_id,
        cwd,
        title,
        updated_at: mtime_dt.to_rfc3339(),
        backend: "claude".to_owned(),
        parent_session_id: None,
    })
}

/// 在限定深度内递归收集目录中的 `*.jsonl` 文件及其修改时间。
fn collect_jsonl_files_recursive(dir: &Path, depth: usize, out: &mut Vec<(SystemTime, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            if depth > 0 {
                collect_jsonl_files_recursive(&path, depth - 1, out);
            }
        } else if path.extension().and_then(|s| s.to_str()) == Some("jsonl") {
            let mtime = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            out.push((mtime, path));
        }
    }
}

/// 【会话管理】【删除会话】删除指定根目录下的 Codex rollout 会话文件。
pub(super) fn delete_codex_session(root: &Path, session_id: &str) -> Result<PathBuf> {
    if !root.is_dir() {
        return Err(anyhow!("未找到 Codex 会话目录: {}", root.display()));
    }
    let mut files = Vec::new();
    collect_jsonl_files_recursive(root, 4, &mut files);
    for (_, path) in files {
        if codex_session_id(&path).as_deref() != Some(session_id) {
            continue;
        }
        std::fs::remove_file(&path)
            .with_context(|| format!("删除 Codex 会话失败 {}", path.display()))?;
        return Ok(path);
    }
    Err(anyhow!("未找到 Codex 会话: {session_id}"))
}

/// 【会话管理】【删除会话】删除指定根目录下的 Claude 项目会话文件。
pub(super) fn delete_claude_session(root: &Path, session_id: &str) -> Result<PathBuf> {
    if !root.is_dir() {
        return Err(anyhow!("未找到 Claude 会话目录: {}", root.display()));
    }
    let mut files = Vec::new();
    collect_jsonl_files_recursive(root, 2, &mut files);
    for (_, path) in files {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name.starts_with("agent-") {
            continue;
        }
        if claude_session_id(&path).as_deref() != Some(session_id) {
            continue;
        }
        std::fs::remove_file(&path)
            .with_context(|| format!("删除 Claude 会话失败 {}", path.display()))?;
        return Ok(path);
    }
    Err(anyhow!("未找到 Claude 会话: {session_id}"))
}

/// 【会话管理】【删除会话】删除 AGY 的 brain 会话目录并清理 history.jsonl 中对应记录。
pub(super) fn delete_agy_session(agy_root: &Path, session_id: &str) -> Result<PathBuf> {
    let mut removed_path: Option<PathBuf> = None;
    // 1. 安全校验后移除 brain/<conversationId> 目录
    if paths::is_safe_session_id(session_id) {
        let brain_dir = agy_root.join("brain").join(session_id);
        if brain_dir.is_dir() {
            std::fs::remove_dir_all(&brain_dir)
                .with_context(|| format!("删除 AGY 会话目录失败 {}", brain_dir.display()))?;
            removed_path = Some(brain_dir);
        }
    }
    // 2. 从 history.jsonl 中剔除该 conversationId 对应的全部索引行
    let history_path = agy_root.join("history.jsonl");
    if history_path.is_file() {
        let content = std::fs::read_to_string(&history_path)
            .with_context(|| format!("读取 AGY 历史索引失败 {}", history_path.display()))?;
        let mut kept = String::with_capacity(content.len());
        let mut matched = false;
        for raw in content.split_inclusive('\n') {
            let trimmed = raw.trim();
            let same = !trimmed.is_empty()
                && serde_json::from_str::<Value>(trimmed)
                    .ok()
                    .and_then(|val| {
                        val["conversationId"]
                            .as_str()
                            .map(|cid| cid.trim() == session_id)
                    })
                    .unwrap_or(false);
            if same {
                matched = true;
            } else {
                kept.push_str(raw);
            }
        }
        if matched {
            let temp = history_path.with_extension(format!("jsonl.tmp-{}", std::process::id()));
            std::fs::write(&temp, kept.as_bytes())
                .with_context(|| format!("写入 AGY 临时索引失败 {}", temp.display()))?;
            if let Err(err) = std::fs::rename(&temp, &history_path) {
                let _ = std::fs::remove_file(&temp);
                return Err(err).with_context(|| {
                    format!("替换 AGY 历史索引失败 {}", history_path.display())
                });
            }
            if removed_path.is_none() {
                removed_path = Some(history_path);
            }
        }
    }
    removed_path.ok_or_else(|| anyhow!("未找到 AGY 会话: {session_id}"))
}

/// 从 Codex rollout 文件头部 `session_meta` 提取会话 ID。
fn codex_session_id(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);
    for line in reader.lines().take(MAX_SCAN_LINES).map_while(|l| l.ok()) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val["type"].as_str() != Some("session_meta") {
            continue;
        }
        let payload = &val["payload"];
        let id = payload["session_id"]
            .as_str()
            .or_else(|| payload["id"].as_str())
            .unwrap_or("")
            .trim();
        if !id.is_empty() {
            return Some(id.to_owned());
        }
    }
    None
}

/// 从 Claude 项目 JSONL 提取会话 ID（忽略子代理侧链，缺失时回退文件名）。
fn claude_session_id(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);
    for line in reader.lines().take(MAX_SCAN_LINES).map_while(|l| l.ok()) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val["isSidechain"].as_bool() == Some(true) {
            return None;
        }
        if let Some(sid) = val["sessionId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(sid.to_owned());
        }
    }
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// 提取成对标签之间的内部文本切片。
fn extract_tag_inner<'a>(content: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = content.find(open)? + open.len();
    let rest = &content[start..];
    let end = rest.find(close)?;
    Some(rest[..end].trim())
}
