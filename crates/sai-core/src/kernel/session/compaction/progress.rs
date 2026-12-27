//! 【上下文压缩】【实时进度】在一次压缩请求内管理重试、预览正文与提交结果。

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
    event_tx: &'a mpsc::UnboundedSender<AcpEvent>,
    active: Option<u64>,
}

impl<'a> CompactionProgressSink<'a> {
    /// 【上下文压缩】【建立预览】用 session_id 和 event_tx 建立请求级进度通道，首次调用模型时才分配编号。
    pub(crate) fn new(session_id: &'a str, event_tx: &'a mpsc::UnboundedSender<AcpEvent>) -> Self {
        Self {
            session_id,
            event_tx,
            active: None,
        }
    }

    /// 【上下文压缩】【摘要请求】按 model、context 和 options 调用 llm，监听 cancel 并转发正文，返回完整响应。
    pub(super) async fn stream(
        &mut self,
        llm: &dyn LlmClient,
        model: &ModelSpec,
        context: &LlmContext,
        options: &StreamOptions,
        mut cancel: watch::Receiver<bool>,
    ) -> AssistantMessage {
        // 1. 【上下文压缩】【候选切换】直接用新编号接续预览，重试前不发送结束事件
        let id = NEXT_ATTEMPT_ID.fetch_add(1, Ordering::Relaxed);
        self.active = Some(id);
        self.publish(id, CompactionProgress::Started);
        let (delta_tx, mut deltas) = mpsc::unbounded_channel();
        let mut response = llm.stream(model, context, options, Some(delta_tx), cancel.clone());
        let mut deltas_open = true;

        // 2. 【上下文压缩】【增量处理】取消或丢弃请求时不遗留独立的转发任务
        let reply = loop {
            tokio::select! {
                biased;
                () = wait_for_cancel(&mut cancel) => {
                    return AssistantMessage::failure(model, "上下文压缩已取消".into(), true);
                }
                reply = &mut response => break reply,
                delta = deltas.recv(), if deltas_open => match delta {
                    Some(delta) => self.forward(id, delta),
                    None => deltas_open = false,
                },
            }
        };

        // 3. 【上下文压缩】【末段补齐】完整响应和末段可能同时就绪，转发完毕后保留预览等待提交
        deltas.close();
        while !*cancel.borrow() {
            let Ok(delta) = deltas.try_recv() else { break };
            self.forward(id, delta);
        }
        reply
    }

    /// 【上下文压缩】【提交预览】自动压缩成功后以校验通过的正文 body 替换候选，无返回值。
    pub(crate) fn committed(&mut self, body: String) {
        if let Some(id) = self.active.take() {
            self.publish(id, CompactionProgress::Committed(body));
        }
    }

    /// 【上下文压缩】【手动提交】无参数，通知终端等待命令回执，避免重复发送整份摘要，无返回值。
    pub(crate) fn manual_committed(&mut self) {
        if let Some(id) = self.active.take() {
            self.publish(id, CompactionProgress::ManualCommitted);
        }
    }

    /// 【上下文压缩】【发送预览】将编号 id 的进度 progress 发往当前会话，无返回值。
    fn publish(&self, id: u64, progress: CompactionProgress) {
        let _ = self.event_tx.send(AcpEvent::Update {
            session_id: self.session_id.to_owned(),
            update: SessionUpdate::CompactionProgress { id, progress },
        });
    }

    /// 【上下文压缩】【增量过滤】为 id 仅发布 delta 中的非空正文，跳过思考和工具参数，无返回值。
    fn forward(&self, id: u64, delta: StreamDelta) {
        if let StreamDelta::Text(text) = delta
            && !text.is_empty()
        {
            self.publish(id, CompactionProgress::Text(text));
        }
    }
}

impl Drop for CompactionProgressSink<'_> {
    /// 【上下文压缩】【结束预览】失败、取消或请求被丢弃时关闭最后一个候选，无参数和返回值。
    fn drop(&mut self) {
        if let Some(id) = self.active.take() {
            self.publish(id, CompactionProgress::Finished);
        }
    }
}
