//! 【上下文自管理】【FreeHand 状态报告】为 `/freehand` 与 `/freehand status` 生成完整的
//! 上下文自管理遥测报告（当前开关、状态尺、缓存命中率、活跃/归档分布、体积压缩比、最大条目与操作计数）。

use std::collections::HashSet;

use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::session::{SessionEntryKind, SessionTree};

use super::ops::{format_meter, format_thousands, usage_totals};
use super::projection::{
    archived_entries, content_size, editable_entries, is_internal_user_message,
    is_skipped_assistant, message_content, message_role_label, project_branch_entries,
    read_only_summary,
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
    let active = editable_entries(&projected);
    let visible: HashSet<String> = active.iter().map(|e| e.id.clone()).collect();
    let archived = archived_entries(&branch, &visible, &HashSet::new());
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

    // 2. 遍历当前分支统计原始字符总量、工具调用次数、错误次数与实际落盘次数
    let mut raw_chars = 0usize;
    let mut call_inspect = 0usize;
    let mut call_recall = 0usize;
    let mut call_shorten = 0usize;
    let mut call_drop = 0usize;
    let mut call_handoff = 0usize;
    let mut call_errors = 0usize;
    let mut applied_shortens = 0usize;
    let mut applied_drops = 0usize;
    let mut partial_handoffs = 0usize;
    let mut full_handoffs = 0usize;
    let mut core_compactions = 0usize;

    for entry in &branch {
        if let Some(batch) = &entry.batch {
            for edit in &batch.edits {
                use super::PendingFreehandAction as Edit;
                match edit {
                    Edit::Drop { group_ids, .. } => applied_drops += group_ids.len(),
                    Edit::Shorten { .. } | Edit::Merge { .. } => applied_shortens += 1,
                    _ => {}
                }
            }
        }
        match &entry.kind {
            SessionEntryKind::Message { message } => {
                if !is_internal_user_message(message) && !is_skipped_assistant(message) {
                    raw_chars += content_size(message_content(message), false);
                }
                match message {
                    LlmMessage::Assistant(asst) if !is_skipped_assistant(message) => {
                        for block in &asst.content {
                            if let ContentBlock::ToolCall {
                                name, arguments, ..
                            } = block
                                && name == FREEHAND_TOOL_NAME
                            {
                                let ops = arguments["ops"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|op| op["op"].as_str());
                                for action in arguments["action"].as_str().into_iter().chain(ops) {
                                    match Some(action) {
                                        Some("inspect") => call_inspect += 1,
                                        Some("recall") => call_recall += 1,
                                        Some("shorten") => call_shorten += 1,
                                        Some("drop") => call_drop += 1,
                                        Some("handoff") => call_handoff += 1,
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    LlmMessage::ToolResult {
                        tool_name,
                        is_error,
                        ..
                    } if tool_name == FREEHAND_TOOL_NAME && *is_error => {
                        call_errors += 1;
                    }
                    _ => {}
                }
            }
            SessionEntryKind::ContextEdit {
                target_id,
                replacement,
                kind,
            } => {
                if kind == CONTEXT_EDIT_KIND_DROP || (kind.is_empty() && replacement.is_none()) {
                    applied_drops += 1;
                } else if kind == CONTEXT_EDIT_KIND_SHORTEN
                    || is_legacy_shorten_edit(target_id, replacement.as_deref())
                {
                    applied_shortens += 1;
                }
            }
            SessionEntryKind::Compaction {
                summary,
                first_kept_entry_id,
                is_freehand_handoff,
                ..
            } => {
                if *is_freehand_handoff || summary.contains(HANDOFF_APPLIED_MARK) {
                    if first_kept_entry_id.is_some() {
                        partial_handoffs += 1;
                    } else {
                        full_handoffs += 1;
                    }
                } else {
                    core_compactions += 1;
                }
            }
            _ => {}
        }
    }

    // 3. 计算活跃压缩占比与体积最大的前 3 条活跃消息
    let pct_str = if raw_chars > 0 {
        format!("{:.1}%", (active_chars as f64 / raw_chars as f64) * 100.0)
    } else {
        "0%".to_string()
    };
    let mut ranked: Vec<(usize, &str, String, usize)> = active
        .iter()
        .enumerate()
        .map(|(idx, e)| {
            (
                idx + 1,
                e.id.as_str(),
                message_role_label(&e.message),
                content_size(message_content(&e.message), false),
            )
        })
        .collect();
    ranked.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.0.cmp(&b.0)));
    let largest = ranked
        .into_iter()
        .take(3)
        .map(|(idx, id, label, chars)| {
            format!(
                "#{idx} {id} {label} {} chars",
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
    let drop_word = if applied_drops == 1 {
        "entry"
    } else {
        "entries"
    };
    let total_handoffs = partial_handoffs + full_handoffs;

    let mut lines = vec![
        mode_line.to_string(),
        format_meter(tree, context_window, fixed_prefix_tokens, 0, 0, false),
        auto_compact_line,
        format!(
            "auto_compact_threshold={} auto_compact_enabled={}",
            crate::kernel::session::compaction::auto_compact_threshold(context_window, settings),
            context_window > 0 && !cfg.suppresses_auto_compaction()
        ),
        operation_totals(tree),
        format!(
            "Active: {} {active_word} ({user_count} user, {asst_count} assistant, {tool_count} tool) | archived {}",
            active.len(),
            archived.len()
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
        "Calls: inspect {call_inspect}, recall {call_recall}, shorten {call_shorten}, drop {call_drop}, handoff {call_handoff} | errors {call_errors}"
    ));
    lines.push(format!(
        "Applied: shorten {applied_shortens}, drop {applied_drops} {drop_word}, handoff {total_handoffs} ({partial_handoffs} partial, {full_handoffs} full) | core compactions {core_compactions}"
    ));
    lines.push(
        "Commands: /freehand on | /freehand off | /freehand auto-compact on|off | /freehand status"
            .to_string(),
    );
    lines.join("\n")
}

/// 【上下文自管理】【操作统计】按 tree 当前父链汇总旧单项和新批次，返回请求数、操作数和实际受影响消息数。
pub(crate) fn operation_totals(tree: &SessionTree) -> String {
    let mut calls = 0;
    let mut operations = 0;
    let mut changed = 0;
    for entry in tree.path_to_leaf() {
        if let Some(batch) = &entry.batch {
            changed += batch.edits.iter().map(|e| e.targets().len()).sum::<usize>();
        }
        match &entry.kind {
            SessionEntryKind::Message {
                message: LlmMessage::Assistant(a),
            } => {
                for block in &a.content {
                    if let ContentBlock::ToolCall {
                        name, arguments, ..
                    } = block
                        && name == FREEHAND_TOOL_NAME
                    {
                        calls += 1;
                        operations += arguments["ops"]
                            .as_array()
                            .map_or(usize::from(arguments["action"].is_string()), Vec::len);
                    }
                }
            }
            SessionEntryKind::ContextEdit { kind, .. }
                if kind != "status" && kind != "handoff_omit" =>
            {
                changed += 1
            }
            SessionEntryKind::Compaction {
                is_freehand_handoff: true,
                ..
            } => changed += 1,
            _ => {}
        }
    }
    format!("FreeHand: calls={calls} operations={operations} applied_entries={changed}")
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
