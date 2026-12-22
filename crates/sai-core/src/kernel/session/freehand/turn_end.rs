//! 【上下文自管理】【回合提交】先复核在途快照和实际回执，再整行持久化；失败时不发布任何编辑。

use super::{
    CONTEXT_EDIT_KIND_STATUS, FreehandTurnCollector, PendingFreehandAction as Edit, estimate,
    selection::Snapshot, validation,
};
use crate::acp::{AcpEvent, SessionUpdate};
use crate::kernel::agent::{
    BuiltinSession,
    jev_bridge::persist_tool_visibility,
    loop_runner::{LoopRuntime, persist_entry_best_effort},
};
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::session::{SessionEntryKind as Kind, SessionTree};
use std::sync::Arc;
use tokio::sync::watch;

/// 【上下文自管理】【会话复核】核对 tree 中 collector 期望的父链和本轮 results，返回安全的候选树；window 和 fixed 用于计算最终状态。
pub(crate) fn candidate_tree(
    tree: &SessionTree,
    collector: &FreehandTurnCollector,
    results: &[String],
    window: u64,
    fixed: u64,
) -> Result<SessionTree, String> {
    if let Some(err) = &collector.failed {
        return Err(err.clone());
    }
    let version = validation::stamp(tree, &collector.assistant_entry_id, results)?;
    if collector.snapshot.as_ref() != Some(&version) {
        return Err("stale_snapshot: branch or targets changed".into());
    }
    let snapshot = Snapshot::new(tree, collector, false);
    let mut copy = tree.clone();
    estimate::stage(&mut copy, collector, results, window, fixed, None)?;
    let rows = super::projection::project_branch_entries(&copy);
    estimate::check_cost(&snapshot, collector, &rows)?;
    Ok(copy)
}

/// 【上下文自管理】【已锁定提交】在 guard 锁内依据 runtime、session_id、collector、results、fixed 和 cancel 复验，返回生效后的上下文用量，未编辑时返回空，失败时返回原因。
pub(crate) fn commit_freehand_turn_end(
    runtime: &LoopRuntime,
    guard: &mut BuiltinSession,
    session_id: &str,
    collector: &FreehandTurnCollector,
    results: &[String],
    fixed: u64,
    cancel: &watch::Receiver<bool>,
) -> Result<Option<u64>, String> {
    if results.is_empty() {
        return Ok(None);
    }
    if !collector.actions.is_empty()
        && let Some(reason) = &collector.failed
    {
        return Err(reason.clone());
    }
    if !guard.freehand.enabled || *cancel.borrow() || guard.tree.header.id != session_id {
        if collector.actions.is_empty() {
            return Ok(None);
        }
        return Err("cancelled_or_disabled".into());
    }
    let window = guard.model.effective_context_window();
    // 1. 【上下文自管理】【普通工具】仅记录独立状态行，不为只读回合升级格式
    if collector.actions.is_empty() {
        let reminder = guard
            .has_exposed_freehand_tool()
            .then_some(super::reminder::Reminder {
                settings: runtime.compaction,
                auto_compact: guard.freehand.auto_compact,
            });
        estimate::stage(&mut guard.tree, collector, results, window, fixed, reminder)?;
        persist_entry_best_effort(
            &runtime.store,
            guard.file_path.as_deref(),
            guard.tree.entries.last().unwrap(),
        );
        return Ok(None);
    }
    // 2. 【上下文自管理】【整批落盘】先校验实际工具组，再检查取消，持久化返回成功后才替换内存
    let pending = collector
        .pending
        .as_deref()
        .ok_or("final_write_required: missing pending call")?;
    let draft =
        super::terminal::checked_draft(&guard.tree, pending, &collector.assistant_entry_id)?;
    let copy = candidate_tree(&draft, collector, results, window, fixed)?;
    if *cancel.borrow() {
        return Err("cancelled".into());
    }
    publish(runtime, guard, copy)?;
    // 3. 【上下文自管理】【发布状态】成功后才重置全量交接的运行期基线和工具可见性
    if let Some(Edit::Handoff { keep_from_id, .. }) = collector.actions.first() {
        // 【上下文自管理】【指引复核】部分交接只核对可见指引，保留其他增量基线
        guard.runtime_context.freehand_guide = None;
        if keep_from_id.is_none() {
            guard.runtime_context.initialized = false;
            guard.tool_visibility.reset_after_full_compaction();
            persist_tool_visibility(guard, runtime);
        }
        guard.sync_compaction_state(&runtime.tools);
    }
    let used = guard.tree.estimate_context_tokens_with_overhead(fixed);
    let _ = runtime.event_tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::Usage { used, size: window },
    });
    Ok(Some(used))
}

/// 【上下文自管理】【发布草稿】用 runtime 中的存储复核 guard，写入 draft 后才替换活动会话，返回提交结果。
fn publish(
    runtime: &LoopRuntime,
    guard: &mut BuiltinSession,
    draft: SessionTree,
) -> Result<(), String> {
    match (&runtime.store, guard.file_path.as_deref()) {
        (Some(store), Some(path)) => store
            .append_terminal_turn(path, &guard.tree, &draft)
            .map_err(|e| format!("persistence_error: {e}"))?,
        (None, None) => {}
        (Some(_), None) => return Err("persistence_error: missing session file".into()),
        (None, Some(_)) => return Err("persistence_error: missing store".into()),
    }
    guard.tree = draft;
    Ok(())
}

/// 【上下文自管理】【末段回执】在 guard 锁内为 collector 临时分支补齐 message，按 runtime、session_id、fixed 和 cancel 提交，返回成功后的上下文用量，需要继续处理回执时返回空。
pub(crate) fn finish_pending(
    runtime: &LoopRuntime,
    guard: &mut BuiltinSession,
    session_id: &str,
    collector: &mut FreehandTurnCollector,
    message: LlmMessage,
    fixed: u64,
    cancel: &watch::Receiver<bool>,
) -> Result<Option<u64>, String> {
    let pending = collector.pending.as_mut().ok_or("missing_pending_call")?;
    // 1. 【上下文自管理】【完整回合】只有真实执行成功且通过配对校验的编辑才能结束，取消和失败不发布草稿
    let failed = matches!(&message, LlmMessage::ToolResult { is_error: true, .. });
    let receipt = Arc::make_mut(pending).append_model_message(
        message,
        true,
        Some(&collector.assistant_entry_id),
    );
    if !failed && !collector.actions.is_empty() {
        return commit_freehand_turn_end(
            runtime,
            guard,
            session_id,
            collector,
            &[receipt.id],
            fixed,
            cancel,
        );
    }
    // 2. 【上下文自管理】【错误恢复】保留真正需要模型处理的失败调用及其回执，不能把排队信息当成已提交结果
    if !failed {
        return Err("final_write_required: no valid edits were queued".into());
    }
    let draft = Arc::unwrap_or_clone(collector.pending.take().unwrap());
    if guard.tree.header.id != session_id {
        return Err("stale_snapshot: session changed during final write".into());
    }
    let checked =
        super::terminal::checked_draft(&guard.tree, &draft, &collector.assistant_entry_id)?;
    let updated = match checked {
        std::borrow::Cow::Owned(updated) => updated,
        std::borrow::Cow::Borrowed(_) => draft,
    };
    publish(runtime, guard, updated)?;
    Ok(None)
}

/// 【上下文自管理】【失败反馈】根据 runtime、guard、results 和 reason 在最后一条结果附加独立失败状态并通知客户端，不回滚业务工具，无返回值。
pub(crate) fn report_failure(
    runtime: &LoopRuntime,
    guard: &mut BuiltinSession,
    results: &[String],
    reason: &str,
) {
    let Some(id) = results.last() else { return };
    // 1. 【上下文自管理】【失败反馈】只能附着到原工具回合，不能把已切换的分支导航回旧叶节点
    let mut detail = reason.to_owned();
    if guard.tree.leaf_id.as_ref() == Some(id) {
        let mut copy = guard.tree.clone();
        let failure = copy.append(Kind::ContextEdit {
            target_id: id.clone(),
            replacement: Some(vec![ContentBlock::Text {
                text: format!("[context_freehand] turn rejected; no edits applied: {reason}"),
            }]),
            kind: CONTEXT_EDIT_KIND_STATUS.into(),
        });
        // 2. 【上下文自管理】【并发保护】磁盘分支已更新或写入失败时只向当前内存会话反馈，禁止盲目追加
        if let (Some(store), Some(path)) = (&runtime.store, guard.file_path.as_deref())
            && let Err(err) = store.append_checked(path, &guard.tree, &failure)
        {
            detail.push_str(&format!("，失败状态未写入会话文件，{err}"));
        }
        guard.tree = copy;
    }
    let _ = runtime.event_tx.send(AcpEvent::Error(format!(
        "【上下文自管理】【批次未提交】{detail}"
    )));
}
