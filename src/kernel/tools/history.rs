//! 【内置内核】【无损历史回查工具集（零额外存储）】
//! 直接基于 `SessionTree`（完整持久化原始节点）提供 `history_search` 与 `history_read` 两个只读工具：
//! - `history_search`：支持单次 `queries[]`（最多 4 词）纯 Rust BM25F（CJK 双字 + ASCII 词元）批量检索，
//!   短条目 `<= 1200` 字符自动完整内联免二次往返，长条目返回物理 `[L#]` 行号片段；
//! - `history_read`：支持 `list_archived: true` 列出已归档/已折叠区间、单条或批量 `entry_ids`（上限 8 条）、
//!   1-based `[L#]` 行号切片（`line_start`/`line_end`）及字面子串过滤（`pattern` ±2 行上下文），总输出硬顶 24k 字符；
//! - `TurnRecallTracker`：回合级同参重复调用短路 + 连续无进展回查连击刹车（3-4 次提醒，5+ 次强收敛护栏）。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;

use crate::kernel::agent::BuiltinSession;
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::session::{SessionEntry, SessionEntryKind, SessionTree};

use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

pub const HISTORY_SEARCH_TOOL_NAME: &str = "history_search";
pub const HISTORY_READ_TOOL_NAME: &str = "history_read";

/// 短条目直接内联上限（免去“先搜再读”二次往返，对齐 Weave v0.7.1 `1200` 字符）。
const INLINE_COMPLETE_MAX_CHARS: usize = 1_200;
/// 单次 `history_read` 总输出字符硬顶（防止单次倾倒触发二次压缩自爆，对齐 Weave `24000`）。
const READ_TOTAL_CHAR_BUDGET: usize = 24_000;
/// 批量 `entry_ids` 数量上限。
const MAX_BATCH_ENTRY_IDS: usize = 8;
/// 单次 `queries[]` 批量检索上限。
const MAX_SEARCH_QUERIES: usize = 4;

const HISTORY_SNAPSHOT_WARNING: &str =
    "[History Snapshot Note: archived messages/tool outputs are point-in-time historical snapshots; \
     verify current workspace files on disk before editing or asserting current state.]";

/// 回合级连续回查防死循环追踪器（纯内存，零落盘，非历史工具执行或新回合开始时自动重置）。
#[derive(Default)]
pub struct TurnRecallTracker {
    state: Mutex<RecallTrackerState>,
}

#[derive(Default)]
struct RecallTrackerState {
    consecutive_recalls: usize,
    seen_signatures: HashSet<String>,
}

enum RecallGuardOutcome {
    Duplicate,
    Proceed { consecutive_count: usize },
}

impl TurnRecallTracker {
    pub fn reset_turn(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.consecutive_recalls = 0;
        guard.seen_signatures.clear();
    }

    pub fn record_non_history_tool(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.consecutive_recalls = 0;
    }

    fn check_and_record(&self, signature: String) -> RecallGuardOutcome {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.seen_signatures.insert(signature) {
            return RecallGuardOutcome::Duplicate;
        }
        guard.consecutive_recalls += 1;
        RecallGuardOutcome::Proceed {
            consecutive_count: guard.consecutive_recalls,
        }
    }
}

/// 注入 `ToolContext` 的只读历史访问句柄（短暂拍取 `SessionTree` 快照后立即释放会话锁，绝不死锁）。
#[derive(Clone)]
pub struct SessionHistoryHandle {
    session: Arc<AsyncMutex<BuiltinSession>>,
    recall: Arc<TurnRecallTracker>,
}

impl SessionHistoryHandle {
    pub fn new(session: Arc<AsyncMutex<BuiltinSession>>) -> Self {
        Self {
            session,
            recall: Arc::new(TurnRecallTracker::default()),
        }
    }

    pub async fn snapshot_tree(&self) -> SessionTree {
        let guard = self.session.lock().await;
        guard.tree.clone()
    }

    pub fn recall_tracker(&self) -> &TurnRecallTracker {
        &self.recall
    }
}

/// 规范化一条历史消息节点的可检索纯文本与角色元信息。
struct IndexedDoc<'a> {
    entry_id: &'a str,
    role_label: String,
    scope_tag: &'static str,
    full_text: String,
    tokens: Vec<String>,
}

fn build_indexed_docs<'a>(path: &[&'a SessionEntry]) -> Vec<IndexedDoc<'a>> {
    let latest_comp_idx = path
        .iter()
        .rposition(|e| matches!(e.kind, SessionEntryKind::Compaction { .. }));
    let first_kept_idx = latest_comp_idx.and_then(|ci| {
        if let SessionEntryKind::Compaction {
            first_kept_entry_id: Some(kept_id),
            ..
        } = &path[ci].kind
        {
            path[..ci].iter().position(|e| e.id == *kept_id)
        } else {
            Some(ci + 1)
        }
    });
    let mut folded_cids: HashSet<&str> = HashSet::new();
    for e in path {
        if let SessionEntryKind::MicroCompact {
            folded_tool_results,
            ..
        } = &e.kind
        {
            for cid in folded_tool_results.keys() {
                folded_cids.insert(cid.as_str());
            }
        }
    }

    let mut docs = Vec::new();
    for (idx, entry) in path.iter().enumerate() {
        let SessionEntryKind::Message { message } = &entry.kind else {
            continue;
        };
        let (role_label, full_text, is_folded) = match message {
            LlmMessage::User { content, .. } => {
                let text = join_text_blocks(content);
                if crate::kernel::goal::steering::is_internal_goal_context(&text) {
                    continue;
                }
                ("user".to_string(), text, false)
            }
            LlmMessage::Assistant(asst) => {
                let mut text = asst.joined_text();
                for (_, name, args) in asst.tool_calls() {
                    // 跳过历史回查工具自身的调用记录，防止 history_search 命中自己刚发出的查询参数
                    if name == HISTORY_SEARCH_TOOL_NAME || name == HISTORY_READ_TOOL_NAME {
                        continue;
                    }
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    let arg_s = serde_json::to_string(&args).unwrap_or_default();
                    text.push_str(&format!("[ToolCall {name}] {arg_s}"));
                }
                ("assistant".to_string(), text, false)
            }
            LlmMessage::ToolResult {
                tool_call_id,
                tool_name,
                content,
                is_error,
                ..
            } => {
                // 跳过历史回查工具自身的返回结果，始终指向权威原始节点
                if tool_name == HISTORY_SEARCH_TOOL_NAME || tool_name == HISTORY_READ_TOOL_NAME {
                    continue;
                }
                let st = if *is_error { "error" } else { "ok" };
                (
                    format!("tool:{tool_name}({st})"),
                    join_text_blocks(content),
                    folded_cids.contains(tool_call_id.as_str()),
                )
            }
        };
        if full_text.trim().is_empty() {
            continue;
        }
        let scope_tag = if let Some(fk) = first_kept_idx
            && idx < fk
        {
            "archived"
        } else if is_folded {
            "folded"
        } else {
            "visible"
        };
        let tokens = tokenize_bm25(&full_text);
        docs.push(IndexedDoc {
            entry_id: &entry.id,
            role_label,
            scope_tag,
            full_text,
            tokens,
        });
    }
    docs
}

/// 纯 Rust 中英文混合分词（ASCII 词元小写 + CJK 相邻双字 bigram），适配零依赖 BM25F。
fn tokenize_bm25(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut ascii_buf = String::new();
    let mut prev_cjk: Option<char> = None;

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            if let Some(c) = prev_cjk.take() {
                out.push(c.to_string());
            }
            ascii_buf.push(ch.to_ascii_lowercase());
        } else {
            if !ascii_buf.is_empty() {
                if ascii_buf.len() >= 2 {
                    out.push(std::mem::take(&mut ascii_buf));
                } else {
                    ascii_buf.clear();
                }
            }
            if is_cjk(ch) {
                if let Some(prev) = prev_cjk {
                    let mut bi = String::with_capacity(6);
                    bi.push(prev);
                    bi.push(ch);
                    out.push(bi);
                } else {
                    out.push(ch.to_string());
                }
                prev_cjk = Some(ch);
            } else {
                prev_cjk = None;
            }
        }
    }
    if ascii_buf.len() >= 2 {
        out.push(ascii_buf);
    }
    out
}

fn is_cjk(ch: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&ch)
}

/// 在已建索引的会话文档上执行纯 Rust BM25 评分（含精确子串加权与归档/折叠优先加权）。
fn score_bm25(docs: &[IndexedDoc<'_>], query: &str, max_results: usize) -> Vec<(usize, f64)> {
    let q_tokens: Vec<String> = tokenize_bm25(query);
    let q_lower = query.trim().to_ascii_lowercase();
    if q_tokens.is_empty() && q_lower.is_empty() {
        return Vec::new();
    }
    let n = docs.len() as f64;
    if n == 0.0 {
        return Vec::new();
    }
    let avg_dl = (docs.iter().map(|d| d.tokens.len()).sum::<usize>() as f64 / n).max(1.0);

    // 计算文档频率 DF
    let unique_q: HashSet<&str> = q_tokens.iter().map(String::as_str).collect();
    let mut df: HashMap<&str, usize> = HashMap::new();
    for doc in docs {
        let mut present = HashSet::new();
        for tok in &doc.tokens {
            if unique_q.contains(tok.as_str()) {
                present.insert(tok.as_str());
            }
        }
        for t in present {
            *df.entry(t).or_insert(0) += 1;
        }
    }

    const K1: f64 = 1.5;
    const B: f64 = 0.75;
    let mut scored: Vec<(usize, f64)> = Vec::new();

    for (idx, doc) in docs.iter().enumerate() {
        let dl = doc.tokens.len().max(1) as f64;
        let mut tf_map: HashMap<&str, usize> = HashMap::new();
        for tok in &doc.tokens {
            if unique_q.contains(tok.as_str()) {
                *tf_map.entry(tok.as_str()).or_insert(0) += 1;
            }
        }
        let mut score = 0.0;
        for &qt in &unique_q {
            let tf = *tf_map.get(qt).unwrap_or(&0) as f64;
            if tf == 0.0 {
                continue;
            }
            let doc_freq = *df.get(qt).unwrap_or(&0) as f64;
            let idf = ((n - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0).ln();
            score += idf * ((tf * (K1 + 1.0)) / (tf + K1 * (1.0 - B + B * dl / avg_dl)));
        }
        // 精确字面子串命中给予强加权（适配精确路径、符号名、错误码查询）
        if !q_lower.is_empty() && doc.full_text.to_ascii_lowercase().contains(&q_lower) {
            score += 4.5;
        }
        if score > 0.0 {
            // 显著优先展示已归档/已折叠的条目（模型当前上下文中看不到的权威原始记录）
            if doc.scope_tag != "visible" {
                score *= 2.0;
            }
            scored.push((idx, score));
        }
    }

    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    scored.truncate(max_results);
    scored
}

/// 在单条文档中提取最多 `limit` 条命中关键词的 `[L#]` 物理行片段。
fn matching_line_snippets(text: &str, query: &str, limit: usize) -> Vec<String> {
    let q_lower = query.trim().to_ascii_lowercase();
    let terms: Vec<String> = q_lower
        .split_whitespace()
        .filter(|s| s.chars().count() >= 2)
        .map(str::to_string)
        .collect();
    let mut hits = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let lo = line.to_ascii_lowercase();
        let matched = (!q_lower.is_empty() && lo.contains(&q_lower))
            || (!terms.is_empty() && terms.iter().any(|t| lo.contains(t.as_str())));
        if matched {
            let trimmed: String = line.trim().chars().take(180).collect();
            hits.push(format!("    [L{}] {trimmed}", idx + 1));
            if hits.len() >= limit {
                break;
            }
        }
    }
    hits
}

fn apply_recall_guard_wrapper(body: String, consecutive_count: usize) -> String {
    if consecutive_count >= 5 {
        format!(
            "[Recall loop guard: {consecutive_count} consecutive history recalls without forward work. \
             Synthesize what you have and proceed; only call one targeted `history_read` if a specific line is still required.]\n\n\
             {body}\n\n\
             [Recall loop guard: stop repeated broad searching and continue the task.]"
        )
    } else if consecutive_count >= 3 {
        format!(
            "{body}\n\n[Recall budget note: {consecutive_count} consecutive history recalls in this turn; proceed once you have the needed facts.]"
        )
    } else {
        body
    }
}

/// `history_search` 工具：支持最多 4 个关键词并行检索会话归档与折叠历史（短条目自动完整内联）。
pub struct HistorySearchTool;

#[derive(Debug, Deserialize)]
struct HistorySearchArgs {
    #[serde(default)]
    queries: Vec<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    max_results: Option<usize>,
}

impl KernelTool for HistorySearchTool {
    fn name(&self) -> &'static str {
        HISTORY_SEARCH_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Search compacted/archived or folded session history using BM25 (supports 1-4 parallel queries). \
         Short hits (<=1200 chars) are inlined completely; longer hits return [L#] line numbers for targeted `history_read`."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "queries": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "1 to 4 search queries executed together in one call (file paths, symbols, error strings, or keywords)."
                },
                "query": {
                    "type": "string",
                    "description": "Optional single search query shorthand when only searching one phrase."
                },
                "max_results": {
                    "type": "integer",
                    "description": "Max hits per query (default 6, max 12)."
                }
            },
            "additionalProperties": false
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn title_for_args(&self, args: &Value) -> String {
        if let Some(arr) = args["queries"].as_array()
            && !arr.is_empty()
        {
            let joined = arr
                .iter()
                .filter_map(Value::as_str)
                .take(3)
                .collect::<Vec<_>>()
                .join(" | ");
            return format!("history_search: {joined}");
        }
        if let Some(q) = args["query"].as_str() {
            return format!("history_search: {q}");
        }
        "history_search".into()
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(handle) = ctx.session_history else {
                return ToolOutput::err_text("Session history handle is unavailable.");
            };
            let parsed: HistorySearchArgs = match serde_json::from_value(args) {
                Ok(v) => v,
                Err(err) => return ToolOutput::err_text(format!("invalid arguments: {err}")),
            };
            let mut queries: Vec<String> = parsed
                .queries
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if let Some(q) = parsed.query.map(|s| s.trim().to_string())
                && !q.is_empty()
            {
                queries.push(q);
            }
            if queries.is_empty() {
                return ToolOutput::err_text("Provide at least one non-empty query in `queries`.");
            }
            queries.truncate(MAX_SEARCH_QUERIES);
            let max_results = parsed.max_results.unwrap_or(6).clamp(1, 12);

            let sig = format!("search|{}|{max_results}", queries.join("\x1f"));
            let consecutive = match handle.recall_tracker().check_and_record(sig) {
                RecallGuardOutcome::Duplicate => {
                    return ToolOutput::ok_text(
                        "[duplicate history_search skipped in this turn; reuse the search results already returned above]",
                    );
                }
                RecallGuardOutcome::Proceed { consecutive_count } => consecutive_count,
            };

            let tree = handle.snapshot_tree().await;
            let path = tree.path_to_leaf();
            let docs = build_indexed_docs(&path);

            let mut sections = vec![HISTORY_SNAPSHOT_WARNING.to_string()];
            for q in &queries {
                let ranked = score_bm25(&docs, q, max_results);
                if ranked.is_empty() {
                    sections.push(format!("Query `{q}`: no matching entries in session history."));
                    continue;
                }
                let mut block = vec![format!("Query `{q}` ({} hit(s)):", ranked.len())];
                for (doc_idx, score) in ranked {
                    let doc = &docs[doc_idx];
                    let total_lines = doc.full_text.lines().count().max(1);
                    if doc.full_text.chars().count() <= INLINE_COMPLETE_MAX_CHARS {
                        block.push(format!(
                            "- entry=`{}` [{} | {} | {} lines | score={:.2}] [complete entry; no follow-up history_read needed]\n{}",
                            doc.entry_id,
                            doc.scope_tag,
                            doc.role_label,
                            total_lines,
                            score,
                            doc.full_text
                        ));
                    } else {
                        let snips = matching_line_snippets(&doc.full_text, q, 3);
                        let snip_text = if snips.is_empty() {
                            let head: String = doc.full_text.chars().take(200).collect();
                            format!("    [L1] {head}…")
                        } else {
                            snips.join("\n")
                        };
                        block.push(format!(
                            "- entry=`{}` [{} | {} | {} lines | score={:.2}]\n{}\n    (read exact slice via `history_read(entry_id=\"{}\", line_start=..., line_end=...)`)",
                            doc.entry_id,
                            doc.scope_tag,
                            doc.role_label,
                            total_lines,
                            score,
                            snip_text,
                            doc.entry_id
                        ));
                    }
                }
                sections.push(block.join("\n"));
            }

            let out = apply_recall_guard_wrapper(sections.join("\n\n"), consecutive);
            ToolOutput::ok_text(out)
        })
    }
}

/// `history_read` 工具：列出归档区间、批量读取或按 1-based `[L#]` 行切片 / `pattern` 过滤精确取回原始消息。
pub struct HistoryReadTool;

#[derive(Debug, Deserialize)]
struct HistoryReadArgs {
    #[serde(default)]
    entry_id: Option<String>,
    #[serde(default)]
    entry_ids: Vec<String>,
    #[serde(default)]
    line_start: Option<usize>,
    #[serde(default)]
    line_end: Option<usize>,
    #[serde(default)]
    pattern: Option<String>,
    #[serde(default)]
    list_archived: bool,
}

impl KernelTool for HistoryReadTool {
    fn name(&self) -> &'static str {
        HISTORY_READ_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Read exact historical session entries preserved before compaction or microcompact folding. \
         Supports `list_archived: true` to list archived/folded entries, single `entry_id` or batch `entry_ids` (up to 8), \
         1-based `[L#]` line slicing (`line_start`/`line_end`), and literal `pattern` filtering (±2 context lines)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "entry_id": {
                    "type": "string",
                    "description": "Single session entry ID (or unique prefix) to read."
                },
                "entry_ids": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Batch list of up to 8 entry IDs to read in one call."
                },
                "line_start": {
                    "type": "integer",
                    "description": "Optional 1-based start line number [L#] for slicing."
                },
                "line_end": {
                    "type": "integer",
                    "description": "Optional 1-based inclusive end line number [L#] for slicing."
                },
                "pattern": {
                    "type": "string",
                    "description": "Optional literal case-insensitive substring filter (returns matched lines with ±2 context lines)."
                },
                "list_archived": {
                    "type": "boolean",
                    "description": "When true, lists compacted/archived and folded session entries with IDs, roles, and line counts."
                }
            },
            "additionalProperties": false
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn title_for_args(&self, args: &Value) -> String {
        if args["list_archived"].as_bool() == Some(true) {
            return "history_read: list archived".into();
        }
        if let Some(id) = args["entry_id"].as_str() {
            return format!("history_read: {id}");
        }
        if let Some(arr) = args["entry_ids"].as_array()
            && !arr.is_empty()
        {
            return format!("history_read: {} entries", arr.len());
        }
        "history_read".into()
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(handle) = ctx.session_history else {
                return ToolOutput::err_text("Session history handle is unavailable.");
            };
            let parsed: HistoryReadArgs = match serde_json::from_value(args) {
                Ok(v) => v,
                Err(err) => return ToolOutput::err_text(format!("invalid arguments: {err}")),
            };
            let pattern_clean = parsed
                .pattern
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            // 收集并去重保序的待读 entry ID 列表
            let mut ids: Vec<String> = Vec::new();
            let mut seen_ids = HashSet::new();
            if let Some(id) = parsed.entry_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if seen_ids.insert(id.to_string()) {
                    ids.push(id.to_string());
                }
            }
            for id in parsed.entry_ids {
                let t = id.trim();
                if !t.is_empty() && seen_ids.insert(t.to_string()) {
                    ids.push(t.to_string());
                    if ids.len() >= MAX_BATCH_ENTRY_IDS {
                        break;
                    }
                }
            }

            let sig = format!(
                "read|{}|{}|{:?}|{:?}|{:?}",
                parsed.list_archived,
                ids.join(","),
                parsed.line_start,
                parsed.line_end,
                pattern_clean
            );
            let consecutive = match handle.recall_tracker().check_and_record(sig) {
                RecallGuardOutcome::Duplicate => {
                    return ToolOutput::ok_text(
                        "[duplicate history_read skipped in this turn; reuse the content already returned above]",
                    );
                }
                RecallGuardOutcome::Proceed { consecutive_count } => consecutive_count,
            };

            let tree = handle.snapshot_tree().await;
            let path = tree.path_to_leaf();
            let docs = build_indexed_docs(&path);

            if parsed.list_archived || ids.is_empty() {
                let mut rows = vec![HISTORY_SNAPSHOT_WARNING.to_string()];
                let archived_docs: Vec<&IndexedDoc<'_>> = docs
                    .iter()
                    .filter(|d| d.scope_tag != "visible")
                    .collect();
                if archived_docs.is_empty() {
                    rows.push("No archived or folded entries exist yet in this session.".into());
                } else {
                    rows.push(format!(
                        "Archived / folded session entries ({} total, showing up to 40 most recent):",
                        archived_docs.len()
                    ));
                    let start = archived_docs.len().saturating_sub(40);
                    for doc in &archived_docs[start..] {
                        let total_lines = doc.full_text.lines().count().max(1);
                        let preview: String = doc
                            .full_text
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(90)
                            .collect();
                        rows.push(format!(
                            "- `{}` [{} | {} | {} lines] {preview}",
                            doc.entry_id, doc.scope_tag, doc.role_label, total_lines
                        ));
                    }
                }
                return ToolOutput::ok_text(apply_recall_guard_wrapper(
                    rows.join("\n"),
                    consecutive,
                ));
            }

            let mut out_sections = vec![HISTORY_SNAPSHOT_WARNING.to_string()];
            let mut remaining_budget = READ_TOTAL_CHAR_BUDGET;

            for raw_id in &ids {
                let resolved_id = match tree.resolve_entry_id(raw_id) {
                    Ok(id) => id,
                    Err(err) => {
                        out_sections.push(format!("=== entry `{raw_id}` ===\nError: {err}"));
                        continue;
                    }
                };
                let Some(doc) = docs.iter().find(|d| d.entry_id == resolved_id) else {
                    out_sections.push(format!(
                        "=== entry `{resolved_id}` ===\nEntry is not a text message on the active branch."
                    ));
                    continue;
                };
                let lines: Vec<&str> = doc.full_text.lines().collect();
                let total_lines = lines.len().max(1);

                let rendered_body = if let Some(ref pat) = pattern_clean {
                    filter_lines_with_context(&lines, pat, 2)
                } else {
                    let start_1 = parsed.line_start.unwrap_or(1).max(1);
                    let end_1 = parsed
                        .line_end
                        .unwrap_or(total_lines)
                        .min(total_lines);
                    if start_1 > end_1 || start_1 > lines.len() {
                        format!("(requested range L{start_1}..L{end_1} is out of bounds; total lines = {total_lines})")
                    } else {
                        lines[start_1 - 1..end_1]
                            .iter()
                            .enumerate()
                            .map(|(off, line)| format!("[L{}] {line}", start_1 + off))
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                };

                let header = format!(
                    "=== entry `{}` [{} | {} | total {} lines] ===",
                    doc.entry_id, doc.scope_tag, doc.role_label, total_lines
                );
                if remaining_budget == 0 {
                    out_sections.push(format!(
                        "{header}\n[omitted: response budget ({READ_TOTAL_CHAR_BUDGET} chars) reached; call `history_read` with `line_start`/`line_end` or `pattern`]"
                    ));
                    continue;
                }
                let body_chars = rendered_body.chars().count();
                if body_chars <= remaining_budget {
                    remaining_budget = remaining_budget.saturating_sub(body_chars);
                    out_sections.push(format!("{header}\n{rendered_body}"));
                } else {
                    let clipped: String = rendered_body.chars().take(remaining_budget).collect();
                    remaining_budget = 0;
                    out_sections.push(format!(
                        "{header}\n{clipped}\n...[truncated at {READ_TOTAL_CHAR_BUDGET} char cap; pass `line_start`/`line_end` or `pattern` for targeted slice]"
                    ));
                }
            }

            let out = apply_recall_guard_wrapper(out_sections.join("\n\n"), consecutive);
            ToolOutput::ok_text(out)
        })
    }
}

/// 字面大小写不敏感子串过滤并保留 `±ctx` 行上下文（无正则、零 ReDoS）。
fn filter_lines_with_context(lines: &[&str], pattern: &str, ctx: usize) -> String {
    let needle = pattern.to_ascii_lowercase();
    let mut keep = vec![false; lines.len()];
    let mut match_count = 0usize;
    for (idx, line) in lines.iter().enumerate() {
        if line.to_ascii_lowercase().contains(&needle) {
            match_count += 1;
            let lo = idx.saturating_sub(ctx);
            let hi = (idx + ctx + 1).min(lines.len());
            for slot in &mut keep[lo..hi] {
                *slot = true;
            }
        }
    }
    if match_count == 0 {
        return format!("(no lines matched literal pattern `{pattern}`)");
    }
    let mut out = Vec::new();
    let mut last_kept: Option<usize> = None;
    for (idx, line) in lines.iter().enumerate() {
        if !keep[idx] {
            continue;
        }
        if let Some(prev) = last_kept
            && idx > prev + 1
        {
            out.push("  ---".to_string());
        }
        out.push(format!("[L{}] {line}", idx + 1));
        last_kept = Some(idx);
    }
    out.join("\n")
}

fn join_text_blocks(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}
