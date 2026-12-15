//! 【内置内核】【请求前收件】将待处理消息按到达顺序追加到当前分支。

use super::{BuiltinSession, LoopRuntime, QueuedPromptEntry, SessionEntryKind};
use super::{contains_user_images, persist_entry_best_effort};

/// 【内置内核】【写入消息】将 messages 追加到 session 并通过 runtime 持久化，
/// 将待结算编号写入 settled_prompt_ids，返回本批消息是否包含图片。
pub(super) fn append_messages(
    session: &mut BuiltinSession,
    runtime: &LoopRuntime,
    messages: impl IntoIterator<Item = QueuedPromptEntry>,
    settled_prompt_ids: &mut Vec<u64>,
) -> bool {
    let mut has_images = false;
    for item in messages {
        has_images |= contains_user_images(&item.message);
        settled_prompt_ids.push(item.prompt_id);
        let entry = session.tree.append(SessionEntryKind::Message {
            message: item.message,
        });
        persist_entry_best_effort(&runtime.store, session.file_path.as_deref(), &entry);
    }
    has_images
}
