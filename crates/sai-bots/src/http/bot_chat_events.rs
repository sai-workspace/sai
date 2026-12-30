//! 【网页对话】【事件筛选】仅向聊天页面发送正文、交互请求和简短状态，保留工作视图的完整事件。

use crate::protocol::stream::ServerSessionEvent;

#[derive(Default)]
pub(super) struct BotChatEvents {
    phase: Option<&'static str>,
}

impl BotChatEvents {
    /// 【网页对话】【状态切换】接收新阶段，首次进入时返回状态帧，相同阶段的增量不重复发送。
    fn transition(&mut self, phase: &'static str) -> Option<String> {
        if self.phase == Some(phase) {
            return None;
        }
        self.phase = Some(phase);
        Some(serde_json::json!({"type":"chat_activity","phase":phase}).to_string())
    }

    /// 【网页对话】【事件筛选】接收会话事件，返回网页聊天帧。命令参数、计划、输出和思考原文不进入该流。
    pub(super) fn encode(&mut self, event: &ServerSessionEvent) -> Option<String> {
        use ServerSessionEvent::*;
        match event {
            // 1. 工具的后续输出可能晚于本轮结束，不能因此重新显示运行状态
            AgentThoughtChunk { .. } => return self.transition("thinking"),
            ToolCall { .. } | Plan { .. } => return self.transition("working"),
            ToolCallUpdate { .. }
            | ToolCallOutputDelta { .. }
            | ToolCallArgumentDelta { .. }
            | ContextCompacted
            | TurnMetrics { .. }
            | Usage { .. } => return None,
            // 2. 限定状态的生命周期，保留需要用户操作的原始审批信息
            UserMessage { .. }
            | AgentMessageChunk { .. }
            | PermissionRequested { .. }
            | ElicitationRequested { .. }
            | PromptFinished { .. }
            | PromptRejected { .. }
            | Error { .. } => self.phase = None,
            SessionTitle { .. }
            | ConfigOptions { .. }
            | CurrentMode { .. }
            | PermissionResolved { .. }
            | ElicitationResolved { .. }
            | Pong { .. } => {}
            // 3. 初始快照和补发快照只从聊天历史生成，不转发普通会话的整份快照
            Snapshot { .. } => return None,
        }
        serde_json::to_string(event).ok()
    }
}
