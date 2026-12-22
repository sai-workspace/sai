//! 【上下文自管理】【末段提交】隔离写入请求，保留工具之前的有效答复和计费信息。

use super::{ContextEditBatch, FREEHAND_TOOL_NAME, FreehandTurnCollector, batch};
use crate::kernel::ai::{AssistantMessage, ContentBlock, LlmMessage, StopReason};
use crate::kernel::session::{SessionEntryKind as Kind, SessionTree};
use crate::kernel::tools::discovery::INVOKE_TOOL_NAME;
use serde_json::Value;
use std::borrow::Cow;
use std::sync::Arc;

/// 【上下文自管理】【协议识别】按原始工具名 name 和 args 返回直连或网关转发的管理参数，授权仍由工具路由检查。
pub(crate) fn arguments<'a>(name: &str, args: &'a Value) -> Option<&'a Value> {
    match name {
        FREEHAND_TOOL_NAME => Some(args),
        INVOKE_TOOL_NAME if args["tool_name"].as_str()?.trim() == FREEHAND_TOOL_NAME => {
            args.get("arguments")
        }
        _ => None,
    }
}

/// 【上下文自管理】【末段识别】根据工具名 name 和完整参数 args 返回是否为一次纯写入。
pub(crate) fn is_write(name: &str, args: &Value) -> bool {
    arguments(name, args)
        .is_some_and(|params| batch::parse(params).is_ok_and(|request| request.terminal()))
}

/// 【上下文自管理】【中断清理】依据 cancelled 和 reply 的结束原因清除永远不会执行的管理工具组，保留已生成正文，无返回值。
pub(crate) fn discard_interrupted_calls(reply: &mut AssistantMessage, cancelled: bool) {
    if (cancelled || matches!(reply.stop_reason, StopReason::Aborted | StopReason::Error))
        && reply.content.iter().any(|block| {
            matches!(block,
            ContentBlock::ToolCall { name, arguments: args, .. } if arguments(name, args).is_some())
        })
    {
        reply
            .content
            .retain(|block| !matches!(block, ContentBlock::ToolCall { .. }));
        if cancelled {
            reply.stop_reason = StopReason::Aborted;
        }
    }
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

/// 【上下文自管理】【分支检查】核对 tree 与 pending 在 owner 之前的完整历史，返回合入新增标题的草稿，拒绝其他并发变化。
pub(super) fn checked_draft<'a>(
    tree: &SessionTree,
    pending: &'a SessionTree,
    owner: &str,
) -> Result<Cow<'a, SessionTree>, String> {
    let stale = "stale_snapshot: branch changed during final write";
    let base = *pending.index_by_id.get(owner).ok_or(stale)?;
    if tree.header != pending.header
        || pending.entries[base].parent_id != tree.leaf_id
        || !tree.entries.starts_with(&pending.entries[..base])
    {
        return Err(stale.into());
    }
    // 1. 【上下文自管理】【快照复用】通常没有新增节点，直接借用已校验的草稿
    let extra = &tree.entries[base..];
    if extra.is_empty() {
        return Ok(Cow::Borrowed(pending));
    }
    // 2. 【上下文自管理】【标题合并】标题不改变叶节点和编号，保留原始落盘顺序，分支来回导航仍视作冲突
    if !extra
        .iter()
        .all(|entry| matches!(entry.kind, Kind::SessionInfo { .. }))
    {
        return Err(stale.into());
    }
    let mut entries = tree.entries.clone();
    entries.extend_from_slice(&pending.entries[base..]);
    Ok(Cow::Owned(SessionTree::from_parts(
        tree.header.clone(),
        entries,
    )))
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
    if !matches!(reply.content.last(), Some(ContentBlock::ToolCall { name, arguments: args, .. }) if arguments(name, args).is_some())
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
