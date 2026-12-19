//! 【上下文自管理】【候选请求】预览和提交使用同一投影路径，净收益包含摘要、协议调用及回执。

use super::projection::{ProjectedBranchEntry as Row, project_branch_entries};
use super::{
    CONTEXT_EDIT_KIND_STATUS, ContextEditBatch, FREEHAND_TOOL_NAME, FreehandTurnCollector,
    PendingFreehandAction as Edit,
};
use super::{ops::format_meter, selection::Snapshot, validation};
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::session::{
    SessionEntryKind as Kind, SessionTree, compaction::extract_file_operations,
    estimate_message_tokens as tokens,
};

/// 【上下文自管理】【估算占用】按 rows 的实际请求副本计入前缀、状态尺和标注，返回消息总量。
fn measure(rows: &[Row]) -> u64 {
    rows.iter()
        .map(|r| tokens(&r.clone().into_model_message()))
        .sum()
}

/// 【上下文自管理】【候选记录】向 tree 副本写入 collector 中的操作，results 是同轮回执 ID，window 和 fixed 为窗口及固定开销，返回占用变化。
pub(super) fn stage(
    tree: &mut SessionTree,
    collector: &FreehandTurnCollector,
    results: &[String],
    window: u64,
    fixed: u64,
) -> Result<(), String> {
    let count = collector
        .actions
        .iter()
        .map(|e| e.targets().len())
        .sum::<usize>();
    let mut batch = ContextEditBatch {
        calls: collector.calls,
        operations: collector.operations,
        ..Default::default()
    };
    let handoff = matches!(collector.actions.first(), Some(Edit::Handoff { .. }));
    let kind = if let Some(Edit::Handoff {
        summary,
        keep_from_id,
    }) = collector.actions.first()
    {
        // 1. 【上下文自管理】【交接归档】从有效前缀提取文件痕迹，不从原始树中找回已删除的正文
        let effective = tree.effective_entries();
        let span: Vec<_> = effective
            .iter()
            .take_while(|e| {
                Some(&e.id) != keep_from_id.as_ref() && e.id != collector.assistant_entry_id
            })
            .collect();
        let (read_files, modified_files) = extract_file_operations(&span);
        let (archived_from_id, archived_to_id, _) =
            crate::kernel::session::snip::archived_range_metadata(&span);
        batch.archived_entries = Some(
            span.iter()
                .filter(|e| e.ctx.is_some() || !e.source_ids.is_empty())
                .count(),
        );
        batch.omitted.push(collector.assistant_entry_id.clone());
        batch.omitted.extend_from_slice(results);
        Kind::Compaction {
            summary: summary.clone(),
            first_kept_entry_id: keep_from_id.clone(),
            tokens_before: tree.estimate_context_tokens_with_overhead(fixed),
            read_files,
            modified_files,
            incremental: false,
            archived_from_id,
            archived_to_id,
            is_snip: false,
            is_freehand_handoff: true,
        }
    } else {
        batch.edits = collector.actions.clone();
        Kind::ContextEdit {
            target_id: results.last().ok_or("missing_receipt")?.clone(),
            replacement: None,
            kind: CONTEXT_EDIT_KIND_STATUS.into(),
        }
    };
    // 2. 【上下文自管理】【单条提交】编辑、状态与交接省略范围都依附这一个父链节点
    tree.append(kind);
    if !collector.actions.is_empty() {
        tree.header.version = 4;
        tree.entries.last_mut().unwrap().batch = Some(batch);
    }
    // 3. 【上下文自管理】【固定状态】先估算候选，再计入状态行自身的开销，历史回放不重算状态
    for _ in 0..2 {
        let meter = format_meter(tree, window, fixed, usize::from(count > 0), count, handoff);
        match &mut tree.entries.last_mut().unwrap().kind {
            Kind::Compaction { summary, .. } => {
                if let Edit::Handoff { summary: text, .. } = &collector.actions[0] {
                    *summary = format!("{text}\n\n{meter}");
                }
            }
            Kind::ContextEdit { replacement, .. } => {
                *replacement = Some(vec![ContentBlock::Text { text: meter }])
            }
            _ => unreachable!(),
        }
    }
    Ok(())
}

/// 【上下文自管理】【收益检查】核对 snapshot 中每份缩短与 candidate 的独立收益，返回仅缩短的收益和最早变化下标。
pub(super) fn check_cost(
    snapshot: &Snapshot<'_>,
    collector: &FreehandTurnCollector,
    candidate: &SessionTree,
) -> Result<(u64, usize), String> {
    let checks = validation::validate(snapshot, collector)?;
    let after = project_branch_entries(candidate);
    let mut savings = 0;
    let mut first = snapshot.rows.len();
    for edit in &collector.actions {
        let i = if matches!(edit, Edit::Handoff { .. }) {
            0
        } else {
            snapshot
                .rows
                .iter()
                .position(|r| edit.targets().contains(&r.entry_id))
                .ok_or("stale_target")?
        };
        first = first.min(i);
    }
    for index in checks {
        let op = collector.action_indices[index];
        let edit = &collector.actions[index];
        let id = match edit {
            Edit::Shorten { id, .. } | Edit::Merge { id, .. } => id,
            _ => unreachable!(),
        };
        let original = snapshot
            .rows
            .iter()
            .filter(|r| edit.targets().contains(&r.entry_id))
            .map(|r| tokens(&r.clone().into_model_message()))
            .sum::<u64>();
        let row = after
            .iter()
            .find(|r| r.entry_id == *id)
            .ok_or("stale_summary")?;
        let reduced = tokens(&row.clone().into_model_message());
        if original <= reduced {
            return Err(format!(
                "ops[{op}] not_smaller: {id} ({original} -> {reduced})"
            ));
        }
        savings += original - reduced;
    }
    Ok((savings, first))
}

/// 【上下文自管理】【请求预览】以 tree 和 snapshot 为基准，按 collector、window、fixed 及回执 receipt 与召回 reads 估算前缀损失和净收益，返回说明。
pub(super) fn preview(
    tree: &SessionTree,
    snapshot: &Snapshot<'_>,
    collector: &FreehandTurnCollector,
    window: u64,
    fixed: u64,
    receipt: &str,
    reads: &[ContentBlock],
) -> Result<String, String> {
    let before: Vec<_> = snapshot
        .rows
        .iter()
        .filter(|r| !snapshot.busy.contains(&r.entry_id))
        .cloned()
        .collect();
    let mut copy = tree.clone();
    let result = copy.append_model_message(
        LlmMessage::ToolResult {
            tool_call_id: "preview".into(),
            tool_name: FREEHAND_TOOL_NAME.into(),
            content: vec![ContentBlock::Text {
                text: receipt.to_owned(),
            }],
            is_error: false,
            timestamp: 0,
        },
        true,
        Some(&collector.assistant_entry_id),
    );
    stage(&mut copy, collector, &[result.id], window, fixed)?;
    let (savings, first) = check_cost(snapshot, collector, &copy)?;
    let baseline = fixed + measure(&before);
    let cost = fixed + measure(&project_branch_entries(&copy));
    let extra = if reads.is_empty() {
        0
    } else {
        tokens(&LlmMessage::User {
            content: reads.to_vec(),
            timestamp: 0,
        })
    };
    let total = cost + extra;
    let changed = first.min(before.len());
    let invalidated = measure(&before[changed..]);
    let edit_net = i128::from(baseline) - i128::from(cost);
    // 【上下文自管理】【独立收益】移除操作的收益不能抵消一次无效的缩短；召回不参与门禁
    let dropped: u64 = collector
        .actions
        .iter()
        .filter_map(|a| match a {
            Edit::Drop { group_ids, .. } => Some(group_ids),
            _ => None,
        })
        .flat_map(|ids| before.iter().filter(|r| ids.contains(&r.entry_id)))
        .map(|r| tokens(&r.clone().into_model_message()))
        .sum();
    if savings > 0 && edit_net <= i128::from(dropped) {
        return Err("not_smaller: retained call, receipt and labels exceed shorten savings".into());
    }
    let threshold =
        crate::kernel::session::compaction::auto_compact_threshold(window, collector.settings);
    let auto = collector.auto_compact && window > 0;
    Ok(format!(
        "estimated: first_changed={} edit_net_saved={edit_net} net_saved={} after={total} possible_reprocess={invalidated} tokens; auto_compact_enabled={auto} auto_compact_threshold={threshold}",
        changed + 1,
        i128::from(baseline) - i128::from(total)
    ))
}

/// 【上下文自管理】【实际成本】按 snapshot 和候选 tree 复核 collector 中的缩短总收益 saved，扣除管理调用、回执和状态，不惩罚召回与无关业务工具。
pub(super) fn check_retained_cost(
    snapshot: &Snapshot<'_>,
    tree: &SessionTree,
    collector: &FreehandTurnCollector,
    saved: u64,
) -> Result<(), String> {
    let mut overhead = 0;
    let mut reads = std::collections::HashSet::new();
    let rows = project_branch_entries(tree);
    for row in rows.iter().filter(|r| snapshot.busy.contains(&r.entry_id)) {
        match &row.message {
            LlmMessage::Assistant(msg) if row.entry_id == collector.assistant_entry_id => {
                let mut retained = msg.clone();
                retained.content.retain(|b| {
                    if let ContentBlock::ToolCall {
                        id,
                        name,
                        arguments,
                        ..
                    } = b
                        && name == FREEHAND_TOOL_NAME
                    {
                        if arguments["action"] == "recall"
                            || arguments["ops"]
                                .as_array()
                                .is_some_and(|ops| ops.iter().any(|o| o["op"] == "recall"))
                        {
                            reads.insert(id.clone());
                        }
                        true
                    } else {
                        false
                    }
                });
                if !retained.content.is_empty() {
                    overhead += tokens(&LlmMessage::Assistant(retained));
                }
            }
            LlmMessage::ToolResult {
                tool_name,
                tool_call_id,
                ..
            } if tool_name == FREEHAND_TOOL_NAME => {
                let mut receipt = row.clone().into_model_message();
                if reads.contains(tool_call_id)
                    && let LlmMessage::ToolResult { content, .. } = &mut receipt
                {
                    let end = content.len().saturating_sub(1);
                    if end > 2 {
                        content.drain(2..end);
                    }
                }
                overhead += tokens(&receipt);
            }
            _ => {}
        }
    }
    if saved <= overhead {
        return Err(format!(
            "not_smaller: edits save {saved} but retained management costs {overhead}"
        ));
    }
    Ok(())
}
