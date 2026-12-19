//! 【上下文自管理】【批次验证】所有操作基于同一份有效历史，合并后验证不可分割的调用组和用户约束。

use super::projection::{content_size, message_content};
use super::{
    FreehandTurnCollector, PendingFreehandAction as Edit, batch::Op, constraints, rules,
    selection::Snapshot,
};
use crate::kernel::session::SessionTree;
use std::collections::{HashMap, HashSet};

/// 【上下文自管理】【版本戳】按 tree、owner 和获准追加的 results 返回分支版本，拒绝外来回执和截断调用组。
pub(super) fn stamp(
    tree: &SessionTree,
    owner: &str,
    results: &[String],
) -> Result<(String, Vec<String>), String> {
    use crate::kernel::ai::{ContentBlock, LlmMessage};
    use crate::kernel::session::SessionEntryKind as Kind;
    let mut ids = Vec::new();
    let mut assistant = None;
    let mut calls = Vec::new();
    let mut seen = 0;
    for entry in tree.path_to_leaf() {
        if !matches!(
            entry.kind,
            Kind::Message { .. }
                | Kind::MicroCompact { .. }
                | Kind::Compaction { .. }
                | Kind::ContextEdit { .. }
                | Kind::ModelChange { .. }
        ) {
            continue;
        }
        // 1. 【上下文自管理】【固定调用组】以真实助手和协议调用顺序为准，不能仅凭提交方提供的 ID 豁免消息
        if entry.id == owner {
            let Kind::Message {
                message: LlmMessage::Assistant(msg),
            } = &entry.kind
            else {
                return Err(format!("stale_snapshot: not an assistant {owner}"));
            };
            assistant = Some(
                entry
                    .ctx
                    .as_ref()
                    .ok_or("stale_snapshot: missing assistant label")?
                    .number,
            );
            for block in &msg.content {
                if let ContentBlock::ToolCall {
                    id,
                    name,
                    arguments,
                    ..
                } = block
                {
                    calls.push((id, name, arguments["preview"].as_bool() == Some(true)));
                }
            }
        } else if assistant.is_some()
            && let Kind::Message { message } = &entry.kind
        {
            let LlmMessage::ToolResult {
                tool_call_id,
                tool_name,
                is_error,
                ..
            } = message
            else {
                return Err(format!("stale_snapshot: unexpected message {}", entry.id));
            };
            if results.get(seen) != Some(&entry.id)
                || entry.ctx.as_ref().and_then(|l| l.assistant) != assistant
                || !matches!(calls.get(seen),Some((id,name,_)) if *id==tool_call_id && *name==tool_name)
            {
                return Err(format!("stale_snapshot: unexpected receipt {}", entry.id));
            }
            if *is_error && tool_name == super::FREEHAND_TOOL_NAME && !calls[seen].2 {
                return Err(format!("turn_rejected: failed call {tool_call_id}"));
            }
            seen += 1;
            continue;
        }
        ids.push(entry.id.clone());
    }
    if assistant.is_none() || seen != results.len() || !results.is_empty() && seen != calls.len() {
        return Err(format!("stale_snapshot: assistant {owner}"));
    }
    // 2. 【上下文自管理】【切换分支】即使导航回同一叶节点，也不接受离开前排队的动作
    if let Some(nav) = tree
        .entries
        .iter()
        .rev()
        .find(|e| matches!(e.kind, Kind::Leaf { .. }))
    {
        ids.push(nav.id.clone());
    }
    Ok((tree.header.id.clone(), ids))
}

/// 【上下文自管理】【写操作】用 snapshot 解析 op，在 actions 中追加草稿，collector 控制独占交接，返回解析结果。
pub(super) fn plan(
    snapshot: &Snapshot<'_>,
    collector: &FreehandTurnCollector,
    actions: &mut Vec<Edit>,
    op: &Op,
) -> Result<(), String> {
    let edit = match op {
        Op::Shorten { ids, text } => {
            let selected = snapshot.select(&ids[0])?;
            let summary = text.trim().to_string();
            if selected.len() == 1 {
                let row = &selected[0];
                if content_size(message_content(&row.message), true) == 0 {
                    return Err(format!("nothing_replaceable: {}", row.display_id()));
                }
                Edit::Shorten {
                    id: row.entry_id.clone(),
                    summary,
                }
            } else {
                let number = snapshot.next_summary
                    + actions
                        .iter()
                        .filter(|e| matches!(e, Edit::Merge { .. }))
                        .count();
                let targets = selected
                    .iter()
                    .map(|r| r.entry_id.clone())
                    .collect::<Vec<_>>();
                let mut sources = Vec::new();
                for row in selected {
                    if row.sources.is_empty() {
                        sources.push(row.entry_id.clone());
                    } else {
                        sources.extend(row.sources.iter().cloned());
                    }
                }
                let mut seen = HashSet::new();
                sources.retain(|id| seen.insert(id.clone()));
                Edit::Merge {
                    id: format!("s{number}"),
                    targets,
                    sources,
                    summary,
                }
            }
        }
        Op::Drop { ids } => {
            let mut group_ids = rules::expand_drop(snapshot, ids)?;
            group_ids.retain(|id| {
                !actions
                    .iter()
                    .any(|e| matches!(e,Edit::Drop{group_ids,..} if group_ids.contains(id)))
            });
            if group_ids.is_empty() {
                return Ok(());
            }
            Edit::Drop {
                target_id: group_ids[0].clone(),
                group_ids,
            }
        }
        Op::Handoff { text, keep_from } => {
            if collector.total_tool_calls != 1 || !actions.is_empty() {
                return Err("handoff_exclusive: Call handoff alone in its own turn".into());
            }
            Edit::Handoff {
                summary: text.trim().into(),
                keep_from_id: keep_from.as_deref().map(|s| snapshot.keep(s)).transpose()?,
            }
        }
        _ => return Ok(()),
    };
    if let Some(id) = edit
        .targets()
        .iter()
        .find(|id| actions.iter().any(|other| other.targets().contains(id)))
    {
        return Err(format!("conflict: {id}"));
    }
    actions.push(edit);
    Ok(())
}

/// 【上下文自管理】【最终校验】复核 snapshot 和 collector 的目标、冲突及组边界，返回需逐项核算的缩短下标。
pub(super) fn validate(
    snapshot: &Snapshot<'_>,
    collector: &FreehandTurnCollector,
) -> Result<Vec<usize>, String> {
    let rows = &snapshot.rows;
    let indexed: HashMap<_, _> = rows.iter().map(|r| (&r.entry_id, r)).collect();
    let mut affected = HashSet::new();
    let mut dropped = HashSet::new();
    let mut gains = Vec::new();
    for (i, edit) in collector.actions.iter().enumerate() {
        let idx = collector.action_indices[i];
        for id in edit.targets() {
            let row = indexed
                .get(id)
                .ok_or_else(|| format!("ops[{idx}] stale_target: {id}"))?;
            snapshot
                .check(std::slice::from_ref(*row))
                .map_err(|err| format!("ops[{idx}] {err}"))?;
            if !affected.insert(id.clone()) {
                return Err(format!("ops[{idx}] conflict: {id}"));
            }
        }
        match edit {
            Edit::Drop { group_ids, .. } => dropped.extend(group_ids.iter().cloned()),
            Edit::Handoff { keep_from_id, .. } => {
                if collector.actions.len() != 1 || collector.total_tool_calls != 1 {
                    return Err("handoff_exclusive".into());
                }
                if let Some(id) = keep_from_id {
                    snapshot.keep(id)?;
                }
            }
            Edit::Merge { targets, .. } => {
                rules::complete_groups(snapshot, &targets.iter().cloned().collect())
                    .map_err(|err| format!("ops[{idx}] {err}"))?;
                gains.push(i);
            }
            Edit::Shorten { .. } => gains.push(i),
        }
    }
    if !dropped.is_empty() {
        let first_drop = collector
            .actions
            .iter()
            .position(|a| matches!(a, Edit::Drop { .. }))
            .unwrap();
        let idx = collector.action_indices[first_drop];
        rules::complete_groups(snapshot, &dropped).map_err(|err| format!("ops[{idx}] {err}"))?;
        if rules::breaks_alternation(rows, &dropped, &dropped) {
            return Err(format!("ops[{idx}] invalid_roles: {dropped:?}"));
        }
    }
    constraints::check(snapshot, collector)?;
    Ok(gains)
}
