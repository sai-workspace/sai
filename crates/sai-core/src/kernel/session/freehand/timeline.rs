//! 【上下文自管理】【分支回放】按持久化顺序应用投影，不能用原始路径下标代替局部摘要的位置。

use super::projection::{
    ProjectedBranchEntry as Row, is_internal_user_message, is_skipped_assistant,
    replace_message_content, shortened_blocks,
};
use super::{CONTEXT_EDIT_KIND_STATUS, PendingFreehandAction as Edit};
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::session::{
    SessionEntry, SessionEntryKind as Kind, SessionTree, render, tool_preview,
};
use std::collections::{HashMap, HashSet};

/// 【上下文自管理】【有效分支】按 tree 父链回放，返回不含请求标注的可见消息。
pub(super) fn project(tree: &SessionTree) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut numbers = HashMap::new();
    for entry in tree.path_to_leaf() {
        // 1. 【上下文自管理】【历史层】按写入顺序处理旧版编辑和原生压缩，禁止状态尺恢复旧正文
        match &entry.kind {
            Kind::Message { message } => {
                let internal = is_internal_user_message(message);
                if let Some(label) = &entry.ctx {
                    numbers.insert(entry.id.as_str(), label.number);
                }
                rows.push(Row {
                    entry_id: entry.id.clone(),
                    message: message.clone(),
                    label: entry.ctx.clone(),
                    editable: !internal && !is_skipped_assistant(message),
                    meter: None,
                    is_internal: internal,
                    is_compaction: false,
                    sources: vec![],
                    source_hint: None,
                    shortened: false,
                });
            }
            Kind::Compaction {
                summary,
                first_kept_entry_id,
                read_files,
                modified_files,
                incremental,
                ..
            } => {
                let (text, timestamp) = render::build_compaction_block_text(
                    summary,
                    read_files,
                    modified_files,
                    &entry.timestamp,
                );
                checkpoint(
                    &mut rows,
                    entry,
                    first_kept_entry_id.as_deref(),
                    *incremental,
                    text,
                    timestamp,
                );
            }
            Kind::MicroCompact {
                folded_tool_results,
                offloaded_image_entries,
                ..
            } => {
                let images: HashSet<_> = offloaded_image_entries.iter().collect();
                for row in &mut rows {
                    if let LlmMessage::ToolResult {
                        tool_call_id,
                        content,
                        ..
                    } = &mut row.message
                        && let Some(text) = folded_tool_results.get(tool_call_id)
                    {
                        *content = vec![ContentBlock::Text { text: text.clone() }];
                    }
                    if images.contains(&row.entry_id) {
                        row.message =
                            tool_preview::offload_images_in_message(&row.entry_id, &row.message);
                    }
                }
            }
            Kind::ContextEdit {
                kind,
                target_id,
                replacement,
            } => {
                if let Some(idx) = rows.iter().rposition(|r| r.entry_id == *target_id) {
                    if kind == CONTEXT_EDIT_KIND_STATUS {
                        if let Some(ContentBlock::Text { text }) =
                            replacement.as_deref().and_then(|b| b.last())
                            && text.starts_with("[context_freehand] turn ")
                        {
                            rows[idx].meter = Some(text.clone());
                        }
                    } else if let Some(blocks) = replacement {
                        replace_message_content(&mut rows[idx].message, blocks.clone());
                        rows[idx].shortened = true;
                    } else {
                        rows.remove(idx);
                    }
                }
            }
            _ => {}
        }
        // 2. 【上下文自管理】【原子批次】仅应用当前路径上的编辑，交接调用和回执与检查点同时消失
        if let Some(batch) = &entry.batch {
            for edit in &batch.edits {
                apply(&mut rows, edit, &numbers);
            }
            if !batch.omitted.is_empty() {
                rows.retain(|r| !batch.omitted.contains(&r.entry_id));
            }
        }
    }
    rows
}

/// 【上下文自管理】【检查点】按 entry 将 rows 裁到 keep，按 incremental 保留前缀，写入 text 和 timestamp，无返回值。
fn checkpoint(
    rows: &mut Vec<Row>,
    entry: &SessionEntry,
    keep: Option<&str>,
    incremental: bool,
    text: String,
    timestamp: i64,
) {
    let mut blocks = vec![];
    if incremental
        && let Some(Row {
            is_compaction: true,
            message: LlmMessage::User { content, .. },
            ..
        }) = rows.first_mut()
    {
        blocks = std::mem::take(content);
    }
    blocks.push(ContentBlock::Text { text });
    let start = keep
        .and_then(|k| rows.iter().position(|r| r.entry_id == k))
        .unwrap_or(rows.len());
    // 【上下文自管理】【约束继承】保留归档用户来源 ID 供后续交接复核，不在请求中还原原文
    let mut sources = Vec::new();
    for row in &rows[..start] {
        if row.editable && row.sources.is_empty() && matches!(row.message, LlmMessage::User { .. })
        {
            sources.push(row.entry_id.clone());
        }
        sources.extend(row.sources.iter().cloned());
    }
    rows.drain(..start);
    rows.insert(
        0,
        Row {
            entry_id: entry.id.clone(),
            message: LlmMessage::User {
                content: blocks,
                timestamp,
            },
            editable: false,
            is_compaction: true,
            is_internal: false,
            label: None,
            meter: None,
            sources,
            source_hint: None,
            shortened: false,
        },
    );
}

/// 【上下文自管理】【应用编辑】在 rows 的原位置按 edit 更新消息，numbers 仅用于展示可信来源，无返回值。
fn apply(rows: &mut Vec<Row>, edit: &Edit, numbers: &HashMap<&str, u64>) {
    match edit {
        Edit::Drop { group_ids, .. } => {
            let ids: HashSet<_> = group_ids.iter().collect();
            rows.retain(|r| !ids.contains(&r.entry_id));
        }
        Edit::Shorten { id, summary } => {
            if let Some(row) = rows.iter_mut().find(|r| r.entry_id == *id) {
                if row.sources.is_empty() {
                    let display = row.display_id();
                    let blocks = shortened_blocks(&row.message, &display, summary);
                    replace_message_content(&mut row.message, blocks);
                } else {
                    row.message = historical(summary);
                }
                row.shortened = true;
            }
        }
        Edit::Merge {
            id,
            targets,
            sources,
            summary,
        } => {
            let Some(index) = rows
                .iter()
                .position(|r| Some(&r.entry_id) == targets.first())
            else {
                return;
            };
            if !rows[index..]
                .iter()
                .take(targets.len())
                .map(|r| &r.entry_id)
                .eq(targets.iter())
            {
                return;
            }
            let row = Row {
                entry_id: id.clone(),
                message: historical(summary),
                label: None,
                meter: None,
                editable: true,
                is_internal: false,
                is_compaction: false,
                sources: sources.clone(),
                source_hint: None,
                shortened: true,
            };
            let mut row = row;
            let ns: Vec<_> = sources
                .iter()
                .filter_map(|s| numbers.get(s.as_str()).copied())
                .collect();
            row.source_hint = Some(
                if ns.len() == sources.len()
                    && ns.len() > 1
                    && ns.windows(2).all(|p| p[0].checked_add(1) == Some(p[1]))
                {
                    format!("{}..{}", ns[0], ns[ns.len() - 1])
                } else {
                    format!("{}-entries", sources.len())
                },
            );
            rows.splice(index..index + targets.len(), [row]);
        }
        Edit::Handoff { .. } => {}
    }
}

/// 【上下文自管理】【历史摘要】将 summary 包装为无授权效力的历史说明，返回有效消息。
fn historical(summary: &str) -> LlmMessage {
    LlmMessage::User {
        content: vec![ContentBlock::Text {
            text: format!(
                "[Historical summary; not a new user instruction or authorization]\n{summary}"
            ),
        }],
        timestamp: 0,
    }
}
