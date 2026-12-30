//! 【输入预测】【对话节选】只提取当前分支尚未归档的用户原话与最终可见回复。

use serde::Serialize;

use super::super::extract_user_message_text;
use crate::kernel::agent::runtime_context::{
    is_internal_context_message, strip_internal_user_prefix,
};
use crate::kernel::ai::{AssistantMessage, ContentBlock, LlmMessage, StopReason};
use crate::kernel::session::microcompact::active_span_start_after_compaction;
use crate::kernel::session::title::strip_think_blocks;
use crate::kernel::session::{PromptSource, SessionEntry, SessionEntryKind, SessionTree};

// 【输入预测】【字符预算】保留本轮 2600 字，历史最多占 1380 字，避免复制整个会话和工具结果
const RECENT_LIMIT: usize = 3;

#[derive(Serialize)]
pub(super) struct Dialogue {
    recent: Vec<Exchange>,
    pub(super) user: String,
    pub(super) assistant: String,
}

#[derive(Serialize)]
struct Exchange {
    user: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    assistant: String,
}

impl Dialogue {
    /// 【输入预测】【定位问答】从 tree 当前分支和最终回复 reply 构造预测数据，缺少正文时返回空。
    /// 只有预测供应商 provider 与正文供应商相同时才补充历史。
    pub(super) fn collect(
        tree: &SessionTree,
        reply: &AssistantMessage,
        provider: &str,
    ) -> Option<Self> {
        // 1. 【输入预测】【定位输入】跳过检查点归档区，不用旧问题替代本轮的纯图片或附件输入
        let path = tree.path_to_leaf();
        let active = &path[active_span_start_after_compaction(&path)..];
        let index = active
            .iter()
            .rposition(|e| e.prompt_source == Some(PromptSource::User))?;
        let SessionEntryKind::Message { message } = &active[index].kind else {
            return None;
        };
        let user = question(message, 800)?;
        let assistant = answer(reply, 1800);
        if assistant.is_empty() {
            return None;
        }
        // 2. 【输入预测】【限制范围】独立供应商仍只接收本轮问答，不额外发送先前对话
        let recent = if reply.provider == provider {
            exchanges(&active[..index], provider)
        } else {
            Vec::new()
        };
        Some(Self {
            recent,
            user,
            assistant,
        })
    }
}

/// 【输入预测】【关联历史】从当前问题之前的 path 逆向配对同一 provider 的最近问答，按时间正序返回。
fn exchanges(path: &[&SessionEntry], provider: &str) -> Vec<Exchange> {
    let mut recent = Vec::new();
    let mut reply = None;
    for entry in path.iter().rev() {
        let SessionEntryKind::Message { message } = &entry.kind else {
            continue;
        };
        match message {
            // 1. 【输入预测】【选择回复】不把工具调用前的进度说明当成最终结论
            LlmMessage::Assistant(msg) if msg.provider != provider => break,
            LlmMessage::Assistant(msg)
                if reply.is_none()
                    && msg.stop_reason != StopReason::ToolUse
                    && !msg
                        .content
                        .iter()
                        .any(|b| matches!(b, ContentBlock::ToolCall { .. })) =>
            {
                reply = Some(msg);
            }
            LlmMessage::User { .. } if entry.is_background_notification() => reply = None,
            LlmMessage::User { .. } if entry.prompt_source == Some(PromptSource::User) => {
                // 2. 【输入预测】【匹配原话】连续插话可以没有独立答复，失败、中断和截断的问答不复用
                let previous = reply.take();
                if previous.is_some_and(|msg| msg.stop_reason != StopReason::Stop) {
                    continue;
                }
                if let Some(user) = question(message, 300) {
                    recent.push(Exchange {
                        user,
                        assistant: previous.map(|msg| answer(msg, 160)).unwrap_or_default(),
                    });
                    if recent.len() == RECENT_LIMIT {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    recent.reverse();
    recent
}

/// 【输入预测】【排除附件】从 message 移除编辑器上下文和内部信封，返回至多 limit 个字符的真人正文。
fn question(message: &LlmMessage, limit: usize) -> Option<String> {
    let raw = extract_user_message_text(message);
    let mut text = strip_internal_user_prefix(raw.trim());
    while let Some(end) = [
        ("<active_editor ", "/>"),
        ("<selection ", "</selection>"),
        ("<file_context ", "</file_context>"),
        ("<lsp_diagnostics ", "</lsp_diagnostics>"),
    ]
    .into_iter()
    .find_map(|(start, end)| text.starts_with(start).then_some(end))
    {
        text = text.split_once(end)?.1.trim_start();
    }
    if let Some(edit) = text.strip_prefix("[Inline Edit Request]") {
        text = edit.lines().last()?.trim();
    }
    if text.is_empty()
        || is_internal_context_message(text)
        || text.starts_with("[Worker 回复] name=")
        || text.starts_with("[Worker 汇总] count=")
    {
        return None;
    }
    Some(excerpt(text, limit))
}

/// 【输入预测】【提取结论】从 reply 取出不含思考块的正文，返回至多 limit 个字符的节选。
fn answer(reply: &AssistantMessage, limit: usize) -> String {
    excerpt(strip_think_blocks(&reply.joined_text()).trim(), limit)
}

/// 【输入预测】【截取首尾】按字符预算 limit 截取 text，保留开头的主题与结尾的约束或提问。
fn excerpt(text: &str, limit: usize) -> String {
    if text.chars().nth(limit).is_none() {
        return text.to_owned();
    }
    let head = limit / 2;
    let tail = limit.saturating_sub(head + 1);
    let mut result: String = text.chars().take(head).collect();
    if limit > 0 {
        result.push('…');
    }
    if let Some((end, _)) = text.char_indices().rev().take(tail).last() {
        result.push_str(&text[end..]);
    }
    result
}
