//! 【上下文自管理】【回合结束原子提交】在工具批次全部落盘且未被取消后：
//! 1. 若排队了合法独占 `handoff`，写入 `Compaction(is_freehand_handoff = true)`，部分交接时附带
//!    `handoff_omit` 隐藏交接回合自身，全量交接时重置运行期上下文基线与工具可见性；
//! 2. 否则按序批量写入 `shorten` / `drop` 的 `ContextEdit` 节点，并在尾条 `ToolResult` 上以
//!    `ContextEdit(kind = "status")` 附着单行 `[context_freehand]` 状态尺，不引入额外 User 消息。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::sync::Mutex as AsyncMutex;

use crate::acp::{AcpEvent, SessionUpdate};
use crate::kernel::agent::BuiltinSession;
use crate::kernel::agent::jev_bridge::persist_tool_visibility;
use crate::kernel::agent::loop_runner::{LoopRuntime, persist_entry_best_effort};
use crate::kernel::ai::ContentBlock;
use crate::kernel::session::SessionEntryKind;
use crate::kernel::session::compaction::extract_file_operations;

use super::ops::format_meter;
use super::projection::{
    content_size, editable_entries, message_content, project_branch_entries, shortened_blocks,
};
use super::rules::{drop_group, valid_keep_from};
use super::{
    CONTEXT_EDIT_KIND_DROP, CONTEXT_EDIT_KIND_HANDOFF_OMIT, CONTEXT_EDIT_KIND_SHORTEN,
    CONTEXT_EDIT_KIND_STATUS, FreehandTurnCollector, PendingFreehandAction, SUMMARY_LIMIT,
};

/// 单条待提交的 `ContextEdit` 草稿。
struct EditDraft {
    target_id: String,
    replacement: Option<Vec<ContentBlock>>,
    kind: &'static str,
}

/// 【上下文自管理】【回合结束提交入口】在工具结果持久化完成后，原子落盘本轮 FreeHand 变更并附着状态尺。
///
/// 参数:
/// - `runtime`: 内核共享运行时依赖
/// - `session`: 当前内置会话状态锁
/// - `session_id`: 当前会话 ID
/// - `collector`: 本轮收集到的待提交动作
/// - `assistant_entry_id`: 本轮助手消息在会话树中的节点 ID
/// - `tool_result_entries`: 本轮按调用序持久化的 `(tool_result_entry_id, content)` 列表
/// - `fixed_prefix_tokens`: 冻结系统提示词与静态工具 Schema 估算 Token 数
pub async fn commit_freehand_turn_end(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    collector: &FreehandTurnCollector,
    assistant_entry_id: &str,
    tool_result_entries: &[(String, Vec<ContentBlock>)],
    fixed_prefix_tokens: u64,
) {
    if tool_result_entries.is_empty() {
        return;
    }

    let mut guard = session.lock().await;
    if !guard.freehand.enabled {
        return;
    }

    let context_window = guard.model.effective_context_window();
    let projected = project_branch_entries(&guard.tree);
    let all_editable = editable_entries(&projected);
    let mut busy: HashSet<String> = HashSet::with_capacity(1 + tool_result_entries.len());
    busy.insert(assistant_entry_id.to_string());
    for (tr_id, _) in tool_result_entries {
        busy.insert(tr_id.clone());
    }
    let entries: Vec<_> = all_editable
        .iter()
        .filter(|e| !busy.contains(&e.id))
        .cloned()
        .collect();

    // 1. 独占单工具 `handoff` 分支：写入 FreeHand 交接检查点（部分保留或全量清零）
    if collector.total_tool_calls == 1
        && collector.actions.len() == 1
        && let PendingFreehandAction::Handoff {
            summary,
            keep_from_id,
        } = &collector.actions[0]
    {
        let valid_summary = !summary.trim().is_empty() && summary.chars().count() <= SUMMARY_LIMIT;
        let valid_keep = match keep_from_id.as_deref() {
            None => true,
            Some(kid) => valid_keep_from(&projected, &entries, kid),
        };
        if valid_summary && valid_keep {
            commit_handoff_locked(
                runtime,
                &mut guard,
                session_id,
                summary,
                keep_from_id.as_deref(),
                assistant_entry_id,
                tool_result_entries,
                fixed_prefix_tokens,
                context_window,
            );
            return;
        }
    }

    // 2. 常规 `shorten` / `drop` 批量原子提交（按调用序复验并去重，同目标后者胜出）
    let mut ordered_ids: Vec<String> = Vec::new();
    let mut edits: HashMap<String, EditDraft> = HashMap::new();
    let mut record_edit = |draft: EditDraft| {
        if !edits.contains_key(&draft.target_id) {
            ordered_ids.push(draft.target_id.clone());
        }
        edits.insert(draft.target_id.clone(), draft);
    };

    for action in &collector.actions {
        if let PendingFreehandAction::Shorten { id, summary } = action {
            let Some(target) = entries.iter().find(|e| e.id == *id) else {
                continue;
            };
            if summary.trim().is_empty()
                || summary.chars().count() > SUMMARY_LIMIT
                || content_size(message_content(&target.message), true) == 0
            {
                continue;
            }
            record_edit(EditDraft {
                target_id: target.id.clone(),
                replacement: Some(shortened_blocks(&target.message, &target.id, summary)),
                kind: CONTEXT_EDIT_KIND_SHORTEN,
            });
        }
    }

    let mut dropped = HashSet::new();
    for action in &collector.actions {
        if let PendingFreehandAction::Drop { target_id, .. } = action {
            let Some(group) = drop_group(&all_editable, &busy, &projected, target_id, &dropped)
            else {
                continue;
            };
            for item in group {
                dropped.insert(item.id.clone());
                record_edit(EditDraft {
                    target_id: item.id,
                    replacement: None,
                    kind: CONTEXT_EDIT_KIND_DROP,
                });
            }
        }
    }

    // 3. 统计本轮编辑释放的字符量并持久化全部 ContextEdit 节点
    let mut saved_chars = 0usize;
    let edit_count = ordered_ids.len();
    for target_id in &ordered_ids {
        if let Some(draft) = edits.get(target_id)
            && let Some(before) = entries.iter().find(|e| e.id == *target_id)
        {
            let before_sz = content_size(message_content(&before.message), false);
            let after_sz = draft
                .replacement
                .as_deref()
                .map_or(0, |blocks| content_size(blocks, false));
            saved_chars = saved_chars.saturating_add(before_sz.saturating_sub(after_sz));
        }
    }

    for target_id in ordered_ids {
        if let Some(draft) = edits.remove(&target_id) {
            let entry = guard.tree.append(SessionEntryKind::ContextEdit {
                target_id: draft.target_id,
                replacement: draft.replacement,
                kind: draft.kind.to_string(),
            });
            persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
        }
    }

    // 4. 在尾条 ToolResult 上附着 `[context_freehand]` 状态尺（仅影响 LLM 上下文，原始结果保持纯净）
    let meter_line = format_meter(
        &guard.tree,
        context_window,
        fixed_prefix_tokens,
        saved_chars,
        edit_count,
        false,
    );
    if let Some((last_tr_id, last_tr_content)) = tool_result_entries.last() {
        let mut with_meter = last_tr_content.clone();
        with_meter.push(ContentBlock::Text { text: meter_line });
        let status_entry = guard.tree.append(SessionEntryKind::ContextEdit {
            target_id: last_tr_id.clone(),
            replacement: Some(with_meter),
            kind: CONTEXT_EDIT_KIND_STATUS.to_string(),
        });
        persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &status_entry);
    }

    // 5. 若本轮实际执行了裁剪，立即向前端刷新估算上下文占用
    if edit_count > 0 {
        let updated_used = guard
            .tree
            .estimate_context_tokens_with_overhead(fixed_prefix_tokens);
        let _ = runtime.event_tx.send(AcpEvent::Update {
            session_id: session_id.to_string(),
            update: SessionUpdate::Usage {
                used: updated_used,
                size: context_window,
            },
        });
    }
}

/// 在已持有会话锁的状态下原子提交 FreeHand `handoff` 检查点与必要的省略叠加层。
#[allow(clippy::too_many_arguments)]
fn commit_handoff_locked(
    runtime: &LoopRuntime,
    guard: &mut BuiltinSession,
    session_id: &str,
    summary: &str,
    keep_from_id: Option<&str>,
    assistant_entry_id: &str,
    tool_result_entries: &[(String, Vec<ContentBlock>)],
    fixed_prefix_tokens: u64,
    context_window: u64,
) {
    // 1. 计算压缩前 Token 占用、归档区间起止 ID 与文件读写摘要
    let tokens_before = guard
        .tree
        .estimate_context_tokens_with_overhead(fixed_prefix_tokens);
    let path = guard.tree.path_to_leaf();
    let cut_idx = keep_from_id
        .and_then(|kid| path.iter().position(|e| e.id == kid))
        .unwrap_or(path.len());
    let archived_slice = &path[..cut_idx];
    let archived_from_id = archived_slice
        .iter()
        .find(|e| matches!(e.kind, SessionEntryKind::Message { .. }))
        .map(|e| e.id.clone());
    let archived_to_id = archived_slice
        .iter()
        .rev()
        .find(|e| matches!(e.kind, SessionEntryKind::Message { .. }))
        .map(|e| e.id.clone());
    let (read_files, modified_files) = extract_file_operations(archived_slice);

    let meter_handoff = format_meter(&guard.tree, context_window, fixed_prefix_tokens, 0, 0, true);
    let final_summary = format!("{}\n\n{meter_handoff}", summary.trim());

    // 2. 持久化 FreeHand 交接检查点
    let comp_entry = guard.tree.append(SessionEntryKind::Compaction {
        summary: final_summary,
        first_kept_entry_id: keep_from_id.map(ToOwned::to_owned),
        tokens_before,
        read_files,
        modified_files,
        incremental: false,
        archived_from_id,
        archived_to_id,
        is_snip: false,
        is_freehand_handoff: true,
    });
    persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &comp_entry);

    // 3. 部分交接时隐藏交接回合自身的助手调用与结果，避免摘要文本在工具参数中重复出现；
    //    全量交接时重置运行期上下文基线与工具可见性，确保新窗口重新锚定当前环境
    if keep_from_id.is_some() {
        let omit_asst = guard.tree.append(SessionEntryKind::ContextEdit {
            target_id: assistant_entry_id.to_string(),
            replacement: None,
            kind: CONTEXT_EDIT_KIND_HANDOFF_OMIT.to_string(),
        });
        persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &omit_asst);
        for (tr_id, _) in tool_result_entries {
            let omit_tr = guard.tree.append(SessionEntryKind::ContextEdit {
                target_id: tr_id.clone(),
                replacement: None,
                kind: CONTEXT_EDIT_KIND_HANDOFF_OMIT.to_string(),
            });
            persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &omit_tr);
        }
    } else {
        guard.runtime_context.initialized = false;
        guard.tool_visibility.reset_after_full_compaction();
        persist_tool_visibility(guard, runtime);
    }

    guard.sync_compaction_state(&runtime.tools);
    let updated_used = guard
        .tree
        .estimate_context_tokens_with_overhead(fixed_prefix_tokens);
    let _ = runtime.event_tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::Usage {
            used: updated_used,
            size: context_window,
        },
    });
}
