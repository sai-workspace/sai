//! 【上下文自管理】【FreeHand 状态报告】为 `/freehand` 与 `/freehand status` 生成完整的
//! 上下文自管理遥测报告（当前开关、状态尺、缓存命中率、活跃/归档分布、体积压缩比、最大条目与操作计数）。

use std::collections::HashSet;

use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::session::{SessionEntry, SessionEntryKind, SessionTree};

use super::ops::{format_meter, format_thousands, usage_totals};
use super::projection::{
    content_size, message_content, message_role_label, project_branch_entries, read_only_summary,
};
use super::{
    CONTEXT_EDIT_KIND_DROP, CONTEXT_EDIT_KIND_SHORTEN, ContextFreehandConfig, FREEHAND_TOOL_NAME,
    HANDOFF_APPLIED_MARK, SUMMARY_MARK,
};

/// 【上下文自管理】【生成状态报告】汇总 FreeHand 开关状态、当前上下文指标与历史操作遥测。
///
/// 参数:
/// - `tree`: 当前会话树
/// - `context_window`: 模型有效上下文窗口上限
/// - `fixed_prefix_tokens`: 冻结系统提示词与静态工具 Schema 估算 Token 数
/// - `cfg`: 当前生效的 FreeHand 配置
///
/// 返回:
/// - 多行 Markdown 友好状态报告文本
pub fn format_freehand_status_report(
    tree: &SessionTree,
    context_window: u64,
    fixed_prefix_tokens: u64,
    cfg: ContextFreehandConfig,
) -> String {
    status_with_settings(
        tree,
        context_window,
        fixed_prefix_tokens,
        cfg,
        Default::default(),
    )
}

/// 【上下文自管理】【状态明细】按 tree、context_window、fixed_prefix_tokens、cfg 与实际 settings 返回状态和触发线。
pub(crate) fn status_with_settings(
    tree: &SessionTree,
    context_window: u64,
    fixed_prefix_tokens: u64,
    cfg: ContextFreehandConfig,
    settings: crate::kernel::session::compaction::CompactionSettings,
) -> String {
    let projected = project_branch_entries(tree);
    let branch = tree.path_to_leaf();
    let active: Vec<_> = projected.iter().filter(|e| e.editable).collect();
    let visible: HashSet<_> = active.iter().map(|e| &e.entry_id).collect();
    let archived = branch
        .iter()
        .filter(|e| e.ctx.is_some() && !visible.contains(&e.id))
        .count();
    let totals = usage_totals(tree);
    let cache_hit = if totals.input > 0 {
        format!(
            "{:.1}%",
            (totals.cache_read as f64 / totals.input as f64) * 100.0
        )
    } else {
        "n/a".to_string()
    };

    // 1. 统计活跃角色分布与当前活跃字符总量（含只读检查点与运行期上下文）
    let mut user_count = 0usize;
    let mut asst_count = 0usize;
    let mut tool_count = 0usize;
    let mut active_chars = 0usize;
    for item in &active {
        match item.message {
            LlmMessage::User { .. } => user_count += 1,
            LlmMessage::Assistant(_) => asst_count += 1,
            LlmMessage::ToolResult { .. } => tool_count += 1,
        }
        active_chars += content_size(message_content(&item.message), false);
    }
    for entry in &projected {
        if !entry.editable {
            active_chars += content_size(message_content(&entry.message), false);
        }
    }

    // 2. 【上下文自管理】【分支统计】统计可寻址原文，操作数与 inspect 及回放共用同一口径
    let raw_chars: usize = branch
        .iter()
        .filter_map(|e| match &e.kind {
            SessionEntryKind::Message { message } if e.ctx.is_some() => {
                Some(content_size(message_content(message), false))
            }
            _ => None,
        })
        .sum();
    let stats = Counts::collect(&branch);

    // 3. 计算活跃压缩占比与体积最大的前 3 条活跃消息
    let pct_str = if raw_chars > 0 {
        format!("{:.1}%", (active_chars as f64 / raw_chars as f64) * 100.0)
    } else {
        "0%".to_string()
    };
    let mut ranked: Vec<_> = active
        .iter()
        .map(|e| (e, content_size(message_content(&e.message), false)))
        .collect();
    ranked.sort_by_key(|(_, chars)| std::cmp::Reverse(*chars));
    let largest = ranked
        .into_iter()
        .take(3)
        .map(|(row, chars)| {
            format!(
                "#{} {} {} {} chars",
                row.display_id(),
                row.entry_id,
                message_role_label(&row.message),
                format_thousands(chars as u64)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");

    let mode_line = if cfg.enabled {
        "FreeHand (experimental): on (model self-manages context)"
    } else {
        "FreeHand (experimental): off (using sai core compaction)"
    };
    let auto_compact_line = if !cfg.enabled {
        format!("Auto-compact: on (sai core default) | cache hit {cache_hit}")
    } else if cfg.auto_compact {
        format!("Auto-compact: on (fallback enabled alongside FreeHand) | cache hit {cache_hit}")
    } else {
        format!(
            "Auto-compact: off (FreeHand manages; overflow recovery stays on) | cache hit {cache_hit}"
        )
    };

    let active_word = if active.len() == 1 {
        "entry"
    } else {
        "entries"
    };
    let drop_word = if stats.dropped == 1 {
        "entry"
    } else {
        "entries"
    };
    let total_handoffs = stats.partial + stats.full;

    let mut lines = vec![
        mode_line.to_string(),
        format_meter(tree, context_window, fixed_prefix_tokens, 0, 0, false),
        auto_compact_line,
        format!(
            "auto_compact_threshold={} auto_compact_enabled={}",
            crate::kernel::session::compaction::auto_compact_threshold(context_window, settings),
            context_window > 0 && !cfg.suppresses_auto_compaction()
        ),
        stats.totals(),
        format!(
            "Active: {} {active_word} ({user_count} user, {asst_count} assistant, {tool_count} tool) | archived {}",
            active.len(),
            archived
        ),
    ];
    if let Some(ro) = read_only_summary(&projected) {
        lines.push(ro);
    }
    lines.push(format!(
        "Size: active {} of {} raw chars on this branch ({pct_str}, includes /compact)",
        format_thousands(active_chars as u64),
        format_thousands(raw_chars as u64)
    ));
    if !largest.is_empty() {
        lines.push(format!("Largest: {largest}"));
    }
    lines.push(format!(
        "Operations: inspect {}, recall {}, shorten {}, drop {}, handoff {} | errors {}",
        stats.inspect, stats.recall, stats.shorten, stats.drop, stats.handoff, stats.errors
    ));
    lines.push(format!(
        "Applied: shorten {}, drop {} {drop_word}, handoff {total_handoffs} ({} partial, {} full) | core compactions {}",
        stats.shortened, stats.dropped, stats.partial, stats.full, stats.core
    ));
    lines.push(
        "Commands: /freehand on | /freehand off | /freehand auto-compact on|off | /freehand status"
            .to_string(),
    );
    lines.join("\n")
}

#[derive(Default)]
struct Counts {
    calls: usize,
    operations: usize,
    changed: usize,
    inspect: usize,
    recall: usize,
    shorten: usize,
    drop: usize,
    handoff: usize,
    errors: usize,
    shortened: usize,
    dropped: usize,
    partial: usize,
    full: usize,
    core: usize,
}

impl Counts {
    /// 【上下文自管理】【分支统计】按 branch 汇总旧记录和新批次，返回调用、操作及实际生效数量。
    fn collect(branch: &[&SessionEntry]) -> Self {
        let mut stats = Self::default();
        for &entry in branch {
            if let Some(batch) = &entry.batch {
                // 1. 【上下文自管理】【末段统计】旧批次仍从调用记录计数，新批次没有可重放的管理调用
                if batch.terminal {
                    stats.calls += batch.calls;
                    stats.operations += batch.operations;
                    if batch.archived_entries.is_some() {
                        stats.handoff += 1;
                    } else {
                        let shortened = batch
                            .edits
                            .iter()
                            .filter(|edit| {
                                matches!(
                                    edit,
                                    super::PendingFreehandAction::Shorten { .. }
                                        | super::PendingFreehandAction::Merge { .. }
                                )
                            })
                            .count();
                        stats.shorten += shortened;
                        stats.drop += batch.operations.saturating_sub(shortened);
                    }
                }
                for edit in &batch.edits {
                    use super::PendingFreehandAction as Edit;
                    stats.changed += edit.targets().len();
                    match edit {
                        Edit::Drop { group_ids, .. } => stats.dropped += group_ids.len(),
                        Edit::Shorten { .. } | Edit::Merge { .. } => stats.shortened += 1,
                        Edit::Handoff { .. } => {}
                    }
                }
            }
            match &entry.kind {
                SessionEntryKind::Message {
                    message: LlmMessage::Assistant(asst),
                } if entry.ctx.is_some() => {
                    for block in &asst.content {
                        if let ContentBlock::ToolCall {
                            name, arguments, ..
                        } = block
                            && let Some(arguments) = super::terminal::arguments(name, arguments)
                        {
                            stats.calls += 1;
                            let ops = arguments["ops"].as_array();
                            stats.operations +=
                                ops.map_or(usize::from(arguments["action"].is_string()), Vec::len);
                            let actions =
                                ops.into_iter().flatten().filter_map(|op| op["op"].as_str());
                            for action in arguments["action"].as_str().into_iter().chain(actions) {
                                match action {
                                    "inspect" => stats.inspect += 1,
                                    "recall" => stats.recall += 1,
                                    "shorten" => stats.shorten += 1,
                                    "drop" => stats.drop += 1,
                                    "handoff" => stats.handoff += 1,
                                    _ => {}
                                }
                            }
                        }
                    }
                }
                SessionEntryKind::Message {
                    message:
                        LlmMessage::ToolResult {
                            tool_name,
                            is_error: true,
                            ..
                        },
                } if tool_name == FREEHAND_TOOL_NAME => stats.errors += 1,
                SessionEntryKind::ContextEdit {
                    target_id,
                    replacement,
                    kind,
                } => {
                    if kind == CONTEXT_EDIT_KIND_DROP || (kind.is_empty() && replacement.is_none())
                    {
                        stats.dropped += 1;
                        stats.changed += 1;
                    } else if kind == CONTEXT_EDIT_KIND_SHORTEN
                        || (kind.is_empty()
                            && is_legacy_shorten_edit(target_id, replacement.as_deref()))
                    {
                        stats.shortened += 1;
                        stats.changed += 1;
                    }
                }
                SessionEntryKind::Compaction {
                    summary,
                    first_kept_entry_id,
                    is_freehand_handoff,
                    archived_from_id,
                    archived_to_id,
                    ..
                } => {
                    if *is_freehand_handoff
                        || (entry.batch.is_none() && summary.contains(HANDOFF_APPLIED_MARK))
                    {
                        // 2. 【上下文自管理】【交接边界】全量交接也可能保留本次调用前的答复
                        let only_answer =
                            entry.batch.as_ref().is_some_and(|batch| {
                                batch.terminal && batch.silent_usage.is_none()
                            }) && first_kept_entry_id == &entry.parent_id;
                        if first_kept_entry_id.is_some() && !only_answer {
                            stats.partial += 1;
                        } else {
                            stats.full += 1;
                        }
                        stats.changed += entry
                            .batch
                            .as_ref()
                            .and_then(|b| b.archived_entries)
                            .or_else(|| {
                                // 【上下文自管理】【旧版统计】只统计有明确边界的可寻址历史消息
                                let first = branch
                                    .iter()
                                    .position(|e| Some(&e.id) == archived_from_id.as_ref())?;
                                let last = branch
                                    .iter()
                                    .position(|e| Some(&e.id) == archived_to_id.as_ref())?;
                                branch
                                    .get(first..=last)
                                    .map(|span| span.iter().filter(|e| e.ctx.is_some()).count())
                            })
                            .unwrap_or_default();
                    } else {
                        stats.core += 1;
                    }
                }
                _ => {}
            }
        }
        stats
    }

    /// 【上下文自管理】【合计】无参数，返回状态报告、回放与工具查询共用的总数。
    fn totals(&self) -> String {
        format!(
            "FreeHand: calls={} operations={} applied_entries={}",
            self.calls, self.operations, self.changed
        )
    }
}

/// 【上下文自管理】【操作统计】按 tree 当前父链返回调用次数、操作数和实际影响消息数。
pub(crate) fn operation_totals(tree: &SessionTree) -> String {
    Counts::collect(&tree.path_to_leaf()).totals()
}

/// 兼容历史未标注 `kind` 的 `shorten` 替换块检测。
fn is_legacy_shorten_edit(target_id: &str, replacement: Option<&[ContentBlock]>) -> bool {
    let Some(blocks) = replacement else {
        return false;
    };
    let expected_prefix = format!("{SUMMARY_MARK}{target_id};");
    blocks
        .iter()
        .find_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .is_some_and(|text| text.starts_with(&expected_prefix))
}
