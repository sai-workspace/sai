//! 【上下文自管理】【末段提交】隔离写入请求，保留工具之前的有效答复和计费信息。

use super::{ContextEditBatch, FREEHAND_TOOL_NAME, FreehandTurnCollector, batch};
use crate::kernel::ai::{AssistantMessage, ContentBlock, LlmMessage, StopReason};
use crate::kernel::session::{SessionEntryKind as Kind, SessionTree};
use serde_json::Value;
use std::sync::Arc;

/// 【上下文自管理】【末段识别】根据工具名 name 和完整参数 args 返回是否为一次纯写入。
pub(crate) fn is_write(name: &str, args: &Value) -> bool {
    name == FREEHAND_TOOL_NAME && batch::parse(args).is_ok_and(|request| request.terminal())
}

/// 【上下文自管理】【写入位置】根据 reply 的结束原因和调用数组返回独占写入的位置，其他响应返回空。
pub(crate) fn position(reply: &AssistantMessage) -> Option<usize> {
    if !matches!(reply.stop_reason, StopReason::Stop | StopReason::ToolUse) {
        return None;
    }
    // 1. 【上下文自管理】【独占检查】不能吞掉业务工具、只读结果、预览或尚未生成完毕的参数
    let mut calls = reply
        .content
        .iter()
        .enumerate()
        .filter_map(|(i, block)| match block {
            ContentBlock::ToolCall {
                name, arguments, ..
            } => Some((i, name, arguments)),
            _ => None,
        });
    let (position, name, args) = calls.next()?;
    (calls.next().is_none() && is_write(name, args)).then_some(position)
}

/// 【上下文自管理】【临时调用】用 tree 的副本暂存独占写入的 reply，返回收集器，普通回合仍按原流程记录。
pub(crate) fn prepare(
    tree: &SessionTree,
    reply: &AssistantMessage,
) -> Option<FreehandTurnCollector> {
    let position = position(reply)?;
    // 【上下文自管理】【末段边界】工具之前的正文属于本轮答复，工具之后不再接受附加确认语
    let mut owner = reply.clone();
    owner.content.truncate(position + 1);
    let mut copy = tree.clone();
    let entry = copy.append_model_message(LlmMessage::Assistant(owner), true, None);
    let mut collector = FreehandTurnCollector::new(entry.id, 1);
    collector.pending = Some(Arc::new(copy));
    Some(collector)
}

/// 【上下文自管理】【分支检查】根据 tree、pending 及 owner 校验临时调用仍紧接当前叶节点，返回是否允许提交。
pub(crate) fn matches_base(tree: &SessionTree, pending: &SessionTree, owner: &str) -> bool {
    tree.header == pending.header
        && pending.entries.get(..tree.entries.len()) == Some(tree.entries.as_slice())
        && pending
            .entries
            .get(tree.entries.len())
            .is_some_and(|entry| entry.id == owner && entry.parent_id == tree.leaf_id)
}

/// 【上下文自管理】【回收编号】从候选 tree 删除从 start 起的临时消息，回收未向模型公开的编号，无返回值。
fn discard_tail(tree: &mut SessionTree, start: usize) {
    tree.leaf_id = tree.entries[start].parent_id.clone();
    for entry in tree.entries.drain(start..) {
        tree.index_by_id.remove(&entry.id);
        if let Some(label) = entry.ctx {
            tree.next_number = tree.next_number.min(label.number);
        }
    }
}

/// 【上下文自管理】【移除临时记录】核对 tree 尾部的 owner 与 results，按需将用量转移到 batch，返回保留的答复 ID。
pub(super) fn strip_call(
    tree: &mut SessionTree,
    owner: &str,
    results: &[String],
    batch: &mut ContextEditBatch,
) -> Result<Option<String>, String> {
    let start = *tree
        .index_by_id
        .get(owner)
        .ok_or("stale_snapshot: missing final call")?;
    let [receipt] = results else {
        return Err("final_write_required: use a single context_freehand call".into());
    };
    if start + 2 != tree.entries.len()
        || tree.leaf_id.as_ref() != Some(receipt)
        || tree.entries[start + 1].parent_id.as_deref() != Some(owner)
    {
        return Err("stale_snapshot: the final call must end the turn".into());
    }
    let Kind::Message {
        message: LlmMessage::Assistant(reply),
    } = &mut tree.entries[start].kind
    else {
        return Err("stale_snapshot: missing final assistant".into());
    };
    if !matches!(reply.content.last(), Some(ContentBlock::ToolCall { name, .. }) if name == FREEHAND_TOOL_NAME)
        || reply.tool_calls().len() != 1
    {
        return Err(
            "final_write_required: finish other tools and answer before the final edit".into(),
        );
    }
    // 1. 【上下文自管理】【正文保留】仅删除最后的工具块，已有答复及其签名推理保持原序
    reply.content.pop();
    reply.stop_reason = StopReason::Stop;
    batch.terminal = true;
    if !reply.joined_text().trim().is_empty()
        || reply
            .content
            .iter()
            .any(|b| matches!(b, ContentBlock::Image { .. }))
    {
        discard_tail(tree, start + 1);
        return Ok(Some(owner.to_owned()));
    }
    // 2. 【上下文自管理】【静默写入】不制造空助手消息，计费仍归属本次编辑
    batch.silent_usage = Some(reply.usage.clone());
    discard_tail(tree, start);
    Ok(None)
}
