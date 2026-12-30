//! 【内置内核】【请求前收件】将待处理消息按到达顺序追加到当前分支。

use super::{BuiltinSession, LoopRuntime, QueuedPromptEntry};
use super::{contains_user_images, persist_entry_best_effort};
use crate::kernel::session::{SessionEntry, SessionEntryKind};

/// 【共享服务】【后台起点】按 runtime 的宿主能力，为 sid 内部零编号输入生成展示编号，普通输入返回空。
pub(super) fn report_start(runtime: &LoopRuntime, sid: &str, prompt_id: u64) -> Option<u64> {
    if prompt_id != 0 || !runtime.config.launch().report_background_turns {
        return None;
    }
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 61);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let _ = runtime.event_tx.send(crate::acp::AcpEvent::TurnJoined {
        session_id: sid.into(),
        prompt_id: id,
    });
    Some(id)
}

/// 【内置内核】【退回插话】使用 runtime 通知尚未写入历史的 pending 和 queues，不重发工具或内部输入。
pub(super) fn reject_unconsumed(
    runtime: &LoopRuntime,
    queues: &super::TurnQueues,
    pending: Vec<QueuedPromptEntry>,
) {
    for item in pending
        .into_iter()
        .chain(queues.drain_steering())
        .chain(queues.drain_follow_up())
    {
        if item.prompt_id != 0 {
            let _ = runtime.event_tx.send(crate::acp::AcpEvent::PromptRejected {
                prompt_id: item.prompt_id,
                message: "回合提前结束，插话未被处理".into(),
            });
        }
    }
}

/// 【会话管理】【记录输入】向 session 追加排队输入 item 及来源，返回空闲唤醒或在途插话需要保存的同一份记录。
pub(super) fn record_prompt(session: &mut BuiltinSession, item: QueuedPromptEntry) -> SessionEntry {
    session.tree.append_with_source(
        SessionEntryKind::Message {
            message: item.message,
        },
        item.source,
    )
}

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
        let entry = record_prompt(session, item);
        persist_entry_best_effort(&runtime.store, session.file_path.as_deref(), &entry);
    }
    has_images
}
