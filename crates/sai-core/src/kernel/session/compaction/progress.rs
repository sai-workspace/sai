//! 【上下文压缩】【实时进度】在摘要请求内转发正文，不写入会话历史。

use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::{mpsc, watch};

use crate::acp::{AcpEvent, CompactionProgress, SessionUpdate};
use crate::kernel::ai::sse::wait_for_cancel;
use crate::kernel::ai::{
    AssistantMessage, LlmClient, LlmContext, ModelSpec, StreamDelta, StreamOptions,
};

static NEXT_ATTEMPT_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) struct CompactionProgressSink<'a> {
    pub session_id: &'a str,
    pub event_tx: &'a mpsc::UnboundedSender<AcpEvent>,
}

impl CompactionProgressSink<'_> {
    /// 【上下文压缩】【摘要请求】按 model、context 和 options 调用 llm，仅转发本次正文增量，返回完整响应。
    pub(super) async fn stream(
        &self,
        llm: &dyn LlmClient,
        model: &ModelSpec,
        context: &LlmContext,
        options: &StreamOptions,
        mut cancel: watch::Receiver<bool>,
    ) -> AssistantMessage {
        // 1. 每次候选使用独立编号，重试不续写上一份摘要
        let attempt = Attempt {
            id: NEXT_ATTEMPT_ID.fetch_add(1, Ordering::Relaxed),
            sink: self,
        };
        attempt.publish(CompactionProgress::Started);
        let (delta_tx, mut deltas) = mpsc::unbounded_channel();
        let mut response = llm.stream(model, context, options, Some(delta_tx), cancel.clone());
        let mut deltas_open = true;

        // 2. 在同一 Future 内处理请求和增量；取消或丢弃时不遗留独立任务
        let reply = loop {
            tokio::select! {
                biased;
                () = wait_for_cancel(&mut cancel) => {
                    return AssistantMessage::failure(model, "上下文压缩已取消".into(), true);
                }
                reply = &mut response => break reply,
                delta = deltas.recv(), if deltas_open => match delta {
                    Some(delta) => attempt.forward(delta),
                    None => deltas_open = false,
                },
            }
        };

        // 3. 完整响应可能与最后一段同时就绪，先转发已接收的正文，再结束预览
        deltas.close();
        while !*cancel.borrow() {
            let Ok(delta) = deltas.try_recv() else { break };
            attempt.forward(delta);
        }
        reply
    }
}

struct Attempt<'a> {
    id: u64,
    sink: &'a CompactionProgressSink<'a>,
}

impl Attempt<'_> {
    /// 【上下文压缩】【发送预览】将 progress 标记为本次候选的会话更新，无返回值。
    fn publish(&self, progress: CompactionProgress) {
        let _ = self.sink.event_tx.send(AcpEvent::Update {
            session_id: self.sink.session_id.to_owned(),
            update: SessionUpdate::CompactionProgress {
                id: self.id,
                progress,
            },
        });
    }

    /// 【上下文压缩】【增量过滤】只发布 delta 中的非空正文，不展示思考或工具参数，无返回值。
    fn forward(&self, delta: StreamDelta) {
        if let StreamDelta::Text(text) = delta
            && !text.is_empty()
        {
            self.publish(CompactionProgress::Text(text));
        }
    }
}

impl Drop for Attempt<'_> {
    /// 【上下文压缩】【结束预览】正常返回、失败或 Future 被丢弃时关闭本次预览，无返回值。
    fn drop(&mut self) {
        self.publish(CompactionProgress::Finished);
    }
}
