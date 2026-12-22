//! 【上下文自管理】【候选请求】预览和提交使用同一投影路径，只计算后续请求实际保留的内容。

use super::projection::{ProjectedBranchEntry as Row, is_sent_message, project_branch_entries};
use super::{
    CONTEXT_EDIT_KIND_STATUS, ContextEditBatch, FREEHAND_TOOL_NAME, FreehandTurnCollector,
    PendingFreehandAction as Edit,
};
use super::{ops::meter_at, reminder::Reminder, selection::Snapshot, validation};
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

/// 【上下文自管理】【候选记录】向 tree 副本写入 collector 中的操作，results 是同轮回执 ID，window 和 fixed 为窗口及固定开销，reminder 仅供普通回合使用，返回写入结果。
pub(super) fn stage(
    tree: &mut SessionTree,
    collector: &FreehandTurnCollector,
    results: &[String],
    window: u64,
    fixed: u64,
    reminder: Option<Reminder>,
) -> Result<(), String> {
    if collector.actions.is_empty() {
        return append_meter(tree, results, window, fixed, reminder);
    }
    let mut batch = ContextEditBatch {
        calls: collector.calls,
        operations: collector.operations,
        ..Default::default()
    };
    // 1. 【上下文自管理】【末段回收】预览和实际提交都移除管理调用，后续请求只为摘要和有效答复计费
    let answer =
        super::terminal::strip_call(tree, &collector.assistant_entry_id, results, &mut batch)?;
    let kind = if let Some(Edit::Handoff {
        summary,
        keep_from_id,
    }) = collector.actions.first()
    {
        // 2. 【上下文自管理】【交接归档】从有效前缀提取文件痕迹，不从原始树中找回已删除的正文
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
                .filter(|e| {
                    matches!(e.kind, Kind::Message { .. })
                        && (e.ctx.is_some() || !e.source_ids.is_empty())
                })
                .count(),
        );
        Kind::Compaction {
            summary: summary.clone(),
            first_kept_entry_id: keep_from_id.clone().or(answer),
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
            target_id: batch.edits[0].targets()[0].clone(),
            replacement: None,
            kind: CONTEXT_EDIT_KIND_STATUS.into(),
        }
    };
    // 3. 【上下文自管理】【原子提交】只保存编辑和统计，不附带队列回执或额外的状态尺
    tree.append(kind);
    tree.header.version = 4;
    tree.entries.last_mut().unwrap().batch = Some(batch);
    Ok(())
}

/// 【上下文自管理】【常规状态】按 results 最后一条结果、window、fixed 和 reminder 为 tree 附加状态，返回写入结果。
fn append_meter(
    tree: &mut SessionTree,
    results: &[String],
    window: u64,
    fixed: u64,
    reminder: Option<Reminder>,
) -> Result<(), String> {
    tree.append(Kind::ContextEdit {
        target_id: results.last().ok_or("missing_receipt")?.clone(),
        replacement: None,
        kind: CONTEXT_EDIT_KIND_STATUS.into(),
    });
    for pass in 0..2 {
        let used = if window > 0 {
            tree.estimate_context_tokens_with_overhead(fixed)
        } else {
            0
        };
        // 【上下文自管理】【尾部提醒】只在已计入基础状态行的第二次估算时决定，历史请求始终回放保存的文本
        let note = if pass == 1 {
            reminder
                .as_ref()
                .and_then(|policy| policy.suggest(tree, used, window))
        } else {
            None
        };
        let note = note.as_deref().unwrap_or_default();
        let total = used.saturating_add((note.len() as u64).div_ceil(4));
        let mut meter = meter_at(tree, window, total, 0, 0, false);
        meter.push_str(note);
        if let Kind::ContextEdit { replacement, .. } = &mut tree.entries.last_mut().unwrap().kind {
            *replacement = Some(vec![ContentBlock::Text { text: meter }]);
        }
    }
    Ok(())
}

/// 【上下文自管理】【收益检查】按 snapshot 和 collector 复核候选 rows，返回协议和逐项缩小检查结果。
pub(super) fn check_cost(
    snapshot: &Snapshot<'_>,
    collector: &FreehandTurnCollector,
    rows: &[Row],
) -> Result<(), String> {
    let checks = validation::validate(snapshot, collector)?;
    super::protocol::validate(snapshot, collector, rows)?;
    // 1. 【上下文自管理】【单项检查】每份摘要必须比自己的来源小，不能借用另一段被移除历史的节省量
    for index in checks {
        let op = collector.action_indices[index];
        let edit = &collector.actions[index];
        let id = match edit {
            Edit::Shorten { id, .. } | Edit::Merge { id, .. } => id,
            _ => unreachable!(),
        };
        let targets = edit.targets();
        let start = snapshot
            .rows
            .iter()
            .position(|r| Some(&r.entry_id) == targets.first())
            .ok_or("stale_target")?;
        let original = measure(
            snapshot
                .rows
                .get(start..start + targets.len())
                .ok_or("stale_target")?,
        );
        let row = rows
            .iter()
            .find(|r| r.entry_id == *id)
            .ok_or("stale_summary")?;
        let reduced = tokens(&row.clone().into_model_message());
        if original <= reduced {
            return Err(format!(
                "ops[{op}] not_smaller: {id} ({original} -> {reduced})"
            ));
        }
    }
    Ok(())
}

/// 【上下文自管理】【请求顺序】按 tree 的图文绑定排列 rows，返回排除中止和失败回复后的实际消息副本。
fn sent_messages(tree: &SessionTree, mut rows: Vec<Row>) -> Vec<LlmMessage> {
    tree.order_model_rows(&mut rows);
    rows.into_iter()
        .filter(|r| is_sent_message(&r.message))
        .map(Row::into_model_message)
        .collect()
}

/// 【上下文自管理】【预览建议】按 net 每次预计净节省和 suffix 修改后仍要发送的历史量返回建议，避免假设供应商价格和缓存状态。
fn preview_advice(net: i128, suffix: u64) -> &'static str {
    if net <= 0 {
        " | No net savings. Skip unless you need the recall or reset."
    } else if i128::from(suffix) > net {
        " | If few turns remain, consider a later target or skip this edit."
    } else {
        ""
    }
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
    stage(
        &mut copy,
        collector,
        std::slice::from_ref(&result.id),
        window,
        fixed,
        None,
    )?;
    let mut rows = project_branch_entries(&copy);
    check_cost(snapshot, collector, &rows)?;
    // 1. 【上下文自管理】【历史边界】同轮业务输入只影响总占用，不纳入历史变化范围或管理成本
    let history_len = rows
        .iter()
        .position(|r| r.entry_id == collector.assistant_entry_id)
        .unwrap_or(rows.len());
    let current = measure(&rows[history_len..]);
    rows.truncate(history_len);
    let before = sent_messages(tree, before);
    let after = sent_messages(&copy, rows);
    // 2. 【上下文自管理】【复用范围】按请求副本求公共前缀，分别计算原有缓存覆盖范围和修改后的历史后缀
    let changed = before
        .iter()
        .zip(&after)
        .take_while(|(a, b)| a == b)
        .count();
    let invalidated: u64 = before[changed..].iter().map(tokens).sum();
    let suffix: u64 = after[changed..].iter().map(tokens).sum();
    let edit_net = i128::from(invalidated) - i128::from(suffix);
    let extra = if reads.is_empty() {
        0
    } else {
        tokens(&LlmMessage::User {
            content: reads.to_vec(),
            timestamp: 0,
        })
    };
    // 3. 【上下文自管理】【完整占用】只计已知输入和本次召回，供应商端的命中情况无法从本地推断
    let total = fixed + after.iter().map(tokens).sum::<u64>() + current + extra;
    let net = edit_net - i128::from(extra);
    let advice = preview_advice(net, suffix);
    let threshold =
        crate::kernel::session::compaction::auto_compact_threshold(window, collector.settings);
    let auto = collector.auto_compact && window > 0;
    Ok(format!(
        "estimated: first_changed={} edit_net_saved={edit_net} net_saved={net} after={total} possible_reprocess={invalidated} new_suffix={suffix} tokens | auto_compact_enabled={auto} auto_compact_threshold={threshold}{advice}",
        changed + 1
    ))
}
