//! 【内置内核】【输入分发】将普通输入和后台完成通知送入同一会话队列，保留原工具调用身份。

use std::sync::Arc;

use tokio::sync::{Mutex, watch};

use crate::kernel::adapter_prompt_inspect::build_user_llm_message;
use crate::kernel::agent::loop_runner::{LoopRuntime, run_agent_turn};
use crate::kernel::agent::{ActiveTurnHandle, BuiltinSession, QueuedPromptEntry, TurnQueues};
use crate::kernel::session::PromptSource;
use crate::kernel::tools::background::BackgroundTaskCompleted;

/// 【后台任务】【唤醒会话】将 done 转为模型输入，通过 runtime 交给目标 session，调用信息仅供回放使用，无返回值。
pub(super) async fn wake(
    runtime: &LoopRuntime,
    session: Arc<Mutex<BuiltinSession>>,
    done: BackgroundTaskCompleted,
) {
    let entry = QueuedPromptEntry {
        prompt_id: 0,
        message: build_user_llm_message(done.format_wakeup_prompt(), Vec::new()),
        source: Some(PromptSource::Background {
            call_id: done.call_id,
            name: done.name.into(),
        }),
    };
    dispatch(runtime, session, entry).await;
}

/// 【内置内核】【分发输入】通过 runtime 把 entry 交给 session 的当前回合，空闲时启动新回合，无返回值。
pub(super) async fn dispatch(
    runtime: &LoopRuntime,
    session: Arc<Mutex<BuiltinSession>>,
    entry: QueuedPromptEntry,
) {
    // 1. 【内置内核】【运行中插入】在会话锁内判断回合状态，避免与回合收尾竞争
    let mut guard = session.lock().await;
    if let Some(turn) = &guard.active_turn {
        turn.queues.push_steer(entry);
        return;
    }

    // 2. 【目标管理】【持续任务】必须先接纳真实输入，内部零编号通知和插话不创建独立目标
    if entry.prompt_id != 0
        && runtime.worker_depth == 0
        && let crate::kernel::ai::LlmMessage::User { content, .. } = &entry.message
        && let Some(crate::kernel::ai::ContentBlock::Text { text }) = content.first()
        && let Err(message) = guard.accept_persistent_task(text)
    {
        let _ = runtime.event_tx.send(crate::acp::AcpEvent::PromptRejected {
            prompt_id: entry.prompt_id,
            message,
        });
        return;
    }

    // 3. 【内置内核】【空闲启动】登记控制句柄后释放会话锁，交给独立任务执行
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let queues = Arc::new(TurnQueues::default());
    guard.active_turn = Some(ActiveTurnHandle {
        cancel_tx,
        queues: Arc::clone(&queues),
    });
    drop(guard);
    tokio::spawn(run_agent_turn(
        runtime.clone(),
        session,
        entry,
        queues,
        cancel_rx,
    ));
}
