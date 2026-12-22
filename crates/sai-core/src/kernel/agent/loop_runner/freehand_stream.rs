//! 【上下文自管理】【流式输出】只暂缓管理工具之后的文本，前置答复照常流式显示。

use super::LoopRuntime;
use crate::acp::{AcpEvent, SessionUpdate};
use crate::kernel::ai::{AssistantMessage, ContentBlock, StreamDelta, WireApi};
use crate::kernel::session::freehand::{FREEHAND_TOOL_NAME, terminal};
use crate::kernel::tools::discovery::INVOKE_TOOL_NAME;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct FreehandStream {
    call_id: Option<String>,
    tail: Vec<SessionUpdate>,
}

impl FreehandStream {
    /// 【上下文自管理】【流式分流】根据 delta 识别管理调用和尾随文本，返回是否已处理本次增量。
    pub(super) fn hold(&mut self, delta: &StreamDelta) -> bool {
        match delta {
            StreamDelta::ToolCallStart { id, name }
            | StreamDelta::ToolCallReady { id, name, .. }
                if FREEHAND_TOOL_NAME.starts_with(name) || INVOKE_TOOL_NAME.starts_with(name) =>
            {
                self.call_id = Some(id.clone());
                // 【上下文自管理】【调度屏障】继续转发 Ready 给预读器，防止越过串行调用预执行
                false
            }
            StreamDelta::ToolCallArguments { id, chunk } if self.call_id.as_ref() == Some(id) => {
                self.tail.push(SessionUpdate::ToolCallArgumentDelta {
                    call_id: id.clone(),
                    chunk: chunk.clone(),
                });
                true
            }
            StreamDelta::Text(text) if self.call_id.is_some() => {
                self.tail
                    .push(SessionUpdate::AgentMessageChunk(text.clone()));
                true
            }
            StreamDelta::Thinking(text) if self.call_id.is_some() => {
                self.tail
                    .push(SessionUpdate::AgentThoughtChunk(text.clone()));
                true
            }
            _ => false,
        }
    }

    /// 【上下文自管理】【结束分流】根据完整 reply 判断是否保留尾段，经 runtime 向 session_id 补发只读或失败响应，无返回值。
    pub(super) fn finish(
        self,
        reply: &mut AssistantMessage,
        runtime: &LoopRuntime,
        session_id: &str,
    ) {
        if self.tail.is_empty() {
            return;
        }
        if let Some(index) = terminal::position(reply) {
            // 1. 【上下文自管理】【协议合并】部分协议会合并工具前后的文字，仅从合并块移除确定匹配的尾段
            if matches!(
                reply.api,
                WireApi::OpenAiCompletions | WireApi::OpenAiResponses | WireApi::GoogleGenerativeAi
            ) && index + 1 == reply.content.len()
            {
                let suffix: String = self
                    .tail
                    .iter()
                    .filter_map(|update| match update {
                        SessionUpdate::AgentMessageChunk(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                if let Some(ContentBlock::Text { text }) = reply.content[..index].last_mut()
                    && text.ends_with(&suffix)
                {
                    text.truncate(text.len() - suffix.len());
                }
            }
            return;
        }
        // 2. 【上下文自管理】【查询回执】只读和预览请求仍然按原顺序显示延迟的文本
        for update in self.tail {
            let _ = runtime.event_tx.send(AcpEvent::Update {
                session_id: session_id.into(),
                update,
            });
        }
    }
}
