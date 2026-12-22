//! 【上下文自管理】【工具结算】在会话锁内区分临时写入和常规工具回执，提交后再决定模型是否续答。

use super::{
    BatchCompletion, BuiltinSession, FreehandTurnCollector, LoopRuntime, ToolSlotResult,
    persist_entry_best_effort,
};
use crate::kernel::ai::LlmMessage;
use crate::kernel::session::freehand::turn_end::{
    commit_freehand_turn_end, finish_pending, report_failure,
};
use tokio::sync::watch;

/// 【上下文自管理】【回合结算】在 guard 锁内按 runtime、session_id、collector、fixed 和 cancel 结算 results，返回终止标志和各工具执行情况。
pub(super) fn finish(
    runtime: &LoopRuntime,
    guard: &mut BuiltinSession,
    session_id: &str,
    collector: &mut FreehandTurnCollector,
    results: Vec<Option<ToolSlotResult>>,
    fixed: u64,
    cancel: &watch::Receiver<bool>,
) -> Result<(BatchCompletion, Vec<(String, bool)>), String> {
    if guard.tree.header.id != session_id {
        return Err("session_changed".into());
    }
    let terminal = collector.pending.is_some();
    if !terminal
        && !guard
            .tree
            .path_to_leaf()
            .iter()
            .any(|e| e.id == collector.assistant_entry_id)
    {
        return Err("branch_changed".into());
    }
    if terminal && results.len() != 1 {
        return Err("final_write_required: unexpected additional results".into());
    }
    let now = chrono::Utc::now().timestamp_millis();
    let mut terminate = !results.is_empty();
    let mut outcomes = Vec::with_capacity(results.len());
    let mut ids = Vec::with_capacity(results.len());
    for (call_id, wire_name, exec_name, out) in results.into_iter().flatten() {
        outcomes.push((exec_name, out.is_error));
        let message = LlmMessage::ToolResult {
            tool_call_id: call_id,
            tool_name: wire_name,
            content: out.content,
            is_error: out.is_error,
            timestamp: now,
        };
        // 1. 【上下文自管理】【末段写入】成功才结束本轮，失败回执仍交给模型处理
        if terminal {
            let committed = finish_pending(
                runtime, guard, session_id, collector, message, fixed, cancel,
            )?;
            return Ok((
                committed.map_or(BatchCompletion::Continue, BatchCompletion::Compacted),
                outcomes,
            ));
        }
        // 2. 【上下文自管理】【常规工具】按调用顺序保存业务结果、查询和预览，避免打乱协议配对
        terminate &= out.terminate;
        let entry = guard.append_input(message, Some(&collector.assistant_entry_id));
        persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
        ids.push(entry.id);
    }
    if let Err(reason) =
        commit_freehand_turn_end(runtime, guard, session_id, collector, &ids, fixed, cancel)
    {
        report_failure(runtime, guard, &ids, &reason);
    }
    let completion = if terminate {
        BatchCompletion::EndTurn
    } else {
        BatchCompletion::Continue
    };
    Ok((completion, outcomes))
}
