//! 【内置内核】【工具结算】按原调用顺序落盘全部工具回执，并决定模型是否续答。

use super::{
    BatchCompletion, BuiltinSession, LoopRuntime, ToolSlotResult, persist_entry_best_effort,
};
use crate::kernel::ai::LlmMessage;

/// 【内置内核】【回合结算】落盘 tool results，返回终止标志和各工具执行情况。
pub(super) fn finish(
    runtime: &LoopRuntime,
    guard: &mut BuiltinSession,
    session_id: &str,
    assistant_entry_id: &str,
    results: Vec<Option<ToolSlotResult>>,
) -> Result<(BatchCompletion, Vec<(String, bool)>), String> {
    if guard.tree.header.id != session_id {
        return Err("session_changed".into());
    }
    if !guard
        .tree
        .path_to_leaf()
        .iter()
        .any(|e| e.id == assistant_entry_id)
    {
        return Err("branch_changed".into());
    }
    let now = chrono::Utc::now().timestamp_millis();
    let mut terminate = !results.is_empty();
    let mut outcomes = Vec::with_capacity(results.len());
    for (call_id, wire_name, exec_name, out) in results.into_iter().flatten() {
        outcomes.push((exec_name, out.is_error));
        let message = LlmMessage::ToolResult {
            tool_call_id: call_id,
            tool_name: wire_name,
            content: out.content,
            is_error: out.is_error,
            timestamp: now,
        };
        terminate &= out.terminate;
        let entry = guard.append_input(message, Some(assistant_entry_id));
        persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
    }
    let completion = if terminate {
        BatchCompletion::EndTurn
    } else {
        BatchCompletion::Continue
    };
    Ok((completion, outcomes))
}
