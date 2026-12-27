//! 【内置内核】【无损历史 BM25 索引与切片引擎】为 `history_search` / `history_read` 提供
//! 纯 Rust 中英文混合分词、BM25 相关性排序、行号片段提取与字面过滤，并跳过内部上下文注入消息。

use std::collections::{HashMap, HashSet};

use crate::kernel::agent::runtime_context::is_internal_context_message;
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::session::{SessionEntry, SessionEntryKind};

use super::history::{HISTORY_READ_TOOL_NAME, HISTORY_SEARCH_TOOL_NAME};

/// 规范化一条历史消息节点的可检索纯文本与角色元信息。
pub(super) struct IndexedDoc<'a> {
    pub entry_id: &'a str,
    pub role_label: String,
    pub scope_tag: &'static str,
    pub full_text: String,
    pub tokens: Vec<String>,
}

/// 将当前分支路径投影为可检索的历史文档集合（跳过 `<goal-context>` 与 `<runtime-context>` 等内部消息）。
pub(super) fn build_indexed_docs<'a>(path: &[&'a SessionEntry]) -> Vec<IndexedDoc<'a>> {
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
                if is_internal_context_message(&text) {
                    continue;
                }
                let origin = if entry.is_background_notification() {
                    "background"
                } else {
                    "user"
                };
                (origin.to_string(), text, false)
            }
            LlmMessage::Assistant(asst) => {
                let mut text = asst.joined_text();
                for (_, name, args) in asst.tool_calls() {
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
pub(super) fn tokenize_bm25(text: &str) -> Vec<String> {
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

/// 在已建索引的会话文档上执行纯 Rust BM25 评分（含精确子串加权与归档/折叠优先加权）。
pub(super) fn score_bm25(
    docs: &[IndexedDoc<'_>],
    query: &str,
    max_results: usize,
) -> Vec<(usize, f64)> {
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
        if !q_lower.is_empty() && doc.full_text.to_ascii_lowercase().contains(&q_lower) {
            score += 4.5;
        }
        if score > 0.0 {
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
pub(super) fn matching_line_snippets(text: &str, query: &str, limit: usize) -> Vec<String> {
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

/// 字面大小写不敏感子串过滤并保留 `±ctx` 行上下文（无正则、零 ReDoS）。
pub(super) fn filter_lines_with_context(lines: &[&str], pattern: &str, ctx: usize) -> String {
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

fn is_cjk(ch: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&ch)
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

/// 【无损历史】【后台来源】无参数，验证检索和回查保留同一份正文，按节点来源显示不同角色，无返回值。
#[test]
fn background_history_retains_the_full_text_and_origin() {
    use crate::kernel::session::{PromptSource, SessionTree};
    let mut tree = SessionTree::new("/tmp".into(), None);
    let raw = "[后台任务完成通知]\n- task_id: bg-7\n- 状态: failed (exit 2)\n- 耗时: 0.1s\n- 命令: build\n\n最近输出：\nlog\n\n请基于上述后台任务结果继续推进或简洁向用户汇报。";
    for source in [
        None,
        Some(PromptSource::Background {
            call_id: "c".into(),
            name: "bash".into(),
        }),
        Some(PromptSource::User),
    ] {
        tree.append_with_source(
            SessionEntryKind::Message {
                message: crate::kernel::build_user_llm_message(raw.into(), vec![]),
            },
            source,
        );
    }
    let docs = build_indexed_docs(&tree.path_to_leaf());
    assert_eq!(
        docs.iter()
            .map(|doc| doc.role_label.as_str())
            .collect::<Vec<_>>(),
        ["background", "background", "user"]
    );
    assert!(docs.iter().all(|doc| doc.full_text == raw));
}
