//! 【上下文自管理】【候选请求】预览和提交使用同一投影路径，净收益包含摘要、协议调用及回执。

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
                .filter(|e| {
                    matches!(e.kind, Kind::Message { .. })
                        && (e.ctx.is_some() || !e.source_ids.is_empty())
                })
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
    for pass in 0..2 {
        let used = if window > 0 && !handoff {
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
        let mut meter = meter_at(tree, window, total, usize::from(count > 0), count, handoff);
        meter.push_str(note);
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

/// 【上下文自管理】【收益检查】按 snapshot 和 collector 复核候选 rows，preview_id 仅标识试算回执，返回保留的管理开销。
pub(super) fn check_cost(
    snapshot: &Snapshot<'_>,
    collector: &FreehandTurnCollector,
    rows: &[Row],
    preview_id: Option<&str>,
) -> Result<u64, String> {
    let checks = validation::validate(snapshot, collector)?;
    super::protocol::validate(snapshot, collector, rows, preview_id.is_some())?;
    let mut savings = 0;
    let mut first_shorten = None;
    // 1. 【上下文自管理】【单项检查】每份摘要必须比自己的来源小，不能借用另一段被移除历史的节省量
    for index in checks {
        let op = collector.action_indices[index];
        let edit = &collector.actions[index];
        let id = match edit {
            Edit::Shorten { id, .. } | Edit::Merge { id, .. } => id,
            _ => unreachable!(),
        };
        first_shorten.get_or_insert((op, id));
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
        savings += original - reduced;
    }
    // 2. 【上下文自管理】【整批净收益】预览和回合提交共用门槛，召回正文和其他业务工具均不抵扣缩短收益
    let overhead = management_cost(rows, collector, preview_id);
    if let Some((op, id)) = first_shorten
        && savings <= overhead
    {
        return Err(format!(
            "ops[{op}] not_smaller: {id} edits save {savings} but retained management costs {overhead}"
        ));
    }
    Ok(overhead)
}

/// 【上下文自管理】【管理开销】统计 rows 中 collector 所属助手的管理参数、回执和固定状态，preview_id 表示未附召回正文的预估回执，返回估算 token 数。
fn management_cost(
    rows: &[Row],
    collector: &FreehandTurnCollector,
    preview_id: Option<&str>,
) -> u64 {
    let Some(start) = rows
        .iter()
        .position(|r| r.entry_id == collector.assistant_entry_id)
    else {
        // 【上下文自管理】【交接省略】交接成功时请求副本不再包含本轮调用及结果
        return 0;
    };
    let mut overhead = 0;
    let mut reads = std::collections::HashMap::new();
    for row in &rows[start..] {
        match &row.message {
            LlmMessage::Assistant(msg) => {
                let mut retained = msg.clone();
                retained.content.retain(|b| {
                    let ContentBlock::ToolCall {
                        id,
                        name,
                        arguments,
                        ..
                    } = b
                    else {
                        return false;
                    };
                    if name != FREEHAND_TOOL_NAME {
                        return false;
                    }
                    // 1. 【上下文自管理】【召回边界】只读召回没有回执标题，混合操作保留第一块检查或排队信息
                    if arguments["action"] == "recall" {
                        reads.insert(id.clone(), 0);
                    } else if let Some(ops) = arguments["ops"].as_array()
                        && ops.iter().any(|o| o["op"] == "recall")
                    {
                        reads.insert(
                            id.clone(),
                            usize::from(ops.iter().any(|o| o["op"] != "recall")),
                        );
                    }
                    true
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
                // 2. 【上下文自管理】【回执成本】在原始块层面分离召回正文，再统一附加标注和状态，不依赖它们的位置
                let mut receipt = row.clone();
                if preview_id != Some(&row.entry_id)
                    && let Some(&keep) = reads.get(tool_call_id)
                    && let LlmMessage::ToolResult { content, .. } = &mut receipt.message
                {
                    content.truncate(keep);
                }
                overhead += tokens(&receipt.into_model_message());
            }
            _ => {
                // 3. 【上下文自管理】【独立状态】最后一条结果可能属于业务工具，此时只计状态行
                if let Some(meter) = &row.meter {
                    overhead += (meter.len() as u64 / 4).max(1);
                }
            }
        }
    }
    overhead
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
    let overhead = check_cost(snapshot, collector, &rows, Some(&result.id))?;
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
    let edit_net = i128::from(invalidated) - i128::from(suffix) - i128::from(overhead);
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
