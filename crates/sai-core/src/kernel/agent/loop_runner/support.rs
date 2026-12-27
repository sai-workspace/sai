//! 【内置内核】【回合辅助】提供回合主循环使用的消息提取、Token 统计与会话落盘辅助。

use crate::kernel::ai::{AssistantMessage, ContentBlock, LlmMessage, LlmUsage};
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::session::{SessionEntry, SessionEntryKind};

use super::super::BuiltinSession;

/// 【会话管理】【保存启动选择】首次提交消息时，把 session 实际使用的模型和等级写入 store。
/// 只查看历史或进入后立即退出时保留磁盘原文，返回后无需再次记录启动参数。
pub(super) fn record_launch_selection(
    session: &mut BuiltinSession,
    store: &Option<JsonlSessionStore>,
) {
    if !std::mem::take(&mut session.pending_launch_selection) {
        return;
    }
    // 1. 【会话管理】【核对分支】启动后可能又通过选择器切换过模型，优先记录当下的选择
    let context = session.tree.model_selection();
    let current = (session.model.provider.clone(), session.model.id.clone());
    if context.model.as_ref() != Some(&current) {
        let entry = session.tree.append(SessionEntryKind::ModelChange {
            provider: current.0,
            model_id: current.1,
        });
        persist_entry_best_effort(store, session.file_path.as_deref(), &entry);
    }
    // 2. 【会话管理】【保留等级】模型选择和等级在历史中分别记录
    if context.thinking != Some(session.thinking) {
        let entry = session.tree.append(SessionEntryKind::ThinkingLevelChange {
            level: session.thinking,
        });
        persist_entry_best_effort(store, session.file_path.as_deref(), &entry);
    }
}

#[derive(Default)]
pub(super) struct StreamTiming {
    pub(super) first_token: Option<std::time::Instant>,
}

/// 【内置内核】【记录回复】持久化助手回复并返回其会话树节点 ID。
pub(super) fn record_assistant(
    runtime: &super::LoopRuntime,
    guard: &mut BuiltinSession,
    reply: &AssistantMessage,
) -> String {
    let entry = guard.append_input(LlmMessage::Assistant(reply.clone()), None);
    persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
    entry.id
}

/// 根据用量字段推导本回合实际生成的 Token 数，兼容包含思考 Token 的不同后端口径。
pub(super) fn generated_output_tokens(usage: &LlmUsage) -> u64 {
    if usage.thought == 0 {
        return usage.output;
    }
    let without_thought = usage.input.saturating_add(usage.output);
    let with_cache = without_thought.saturating_add(usage.cache_read);
    if usage.total_tokens > 0
        && (usage.total_tokens == without_thought || usage.total_tokens == with_cache)
    {
        usage.output
    } else {
        usage.output.saturating_add(usage.thought)
    }
}

/// 提取 `LlmMessage::User` 中的纯文本段落，供回合起点 Jev 路由使用。
pub(super) fn extract_user_message_text(msg: &LlmMessage) -> String {
    match msg {
        LlmMessage::User { content, .. } => content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// 当会话首次出现实质内容时创建 JSONL 文件，已有文件则追加当前节点。
///
/// 参数:
/// - `store`: 可选持久化会话仓库
/// - `session`: 目标内置会话可变引用
/// - `entry`: 刚追加进会话树的实质节点
///
/// 返回:
/// - 本次调用首次创建会话文件时返回 `true`
pub fn persist_substantive_entry(
    store: &Option<JsonlSessionStore>,
    session: &mut BuiltinSession,
    entry: &SessionEntry,
) -> bool {
    let Some(st) = store else {
        return false;
    };
    if let Some(path) = session.file_path.as_deref() {
        let _ = st.append(path, entry);
        return false;
    }
    if let Ok(path) = st.create(&session.tree) {
        session.file_path = Some(path);
        return true;
    }
    false
}

/// 尽最大努力追加持久化节点，临时会话或未建档草稿会静默跳过。
pub fn persist_entry_best_effort(
    store: &Option<JsonlSessionStore>,
    file_path: Option<&std::path::Path>,
    entry: &SessionEntry,
) {
    if let (Some(st), Some(path)) = (store, file_path) {
        let _ = st.append(path, entry);
    }
}

/// 检查用户消息是否包含真实图片块。
pub(super) fn contains_user_images(message: &LlmMessage) -> bool {
    matches!(message, LlmMessage::User { content, .. }
        if content.iter().any(|block| matches!(block, ContentBlock::Image { .. })))
}
