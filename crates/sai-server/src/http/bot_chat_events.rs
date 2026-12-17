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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 【网页对话】【事件筛选】无参数，验证思考和执行过程不会进入聊天流，正文、提问及结束通知照常发送。
    #[test]
    fn only_chat_content_and_phase_changes_reach_the_browser() {
        let mut chat = BotChatEvents::default();
        let mut send = |frame| {
            let event = serde_json::from_value(frame).unwrap();
            chat.encode(&event)
                .map(|s| serde_json::from_str::<serde_json::Value>(&s).unwrap())
        };
        let thought = json!({"type":"agent_thought_chunk","text":"思考原文"});
        let tool = json!({"type":"tool_call","call_id":"a","name":"bash","title":"命令",
            "kind":"execute","status":"running","raw_input":{"command":"echo test"},"output":"命令输出"});
        assert_eq!(
            send(thought.clone()),
            Some(json!({"type":"chat_activity","phase":"thinking"}))
        );
        assert_eq!(send(thought.clone()), None);
        assert_eq!(
            send(tool),
            Some(json!({"type":"chat_activity","phase":"working"}))
        );
        assert_eq!(
            send(json!({"type":"plan","items":[{"content":"计划正文","status":"pending"}]})),
            None
        );
        assert_eq!(
            send(json!({"type":"tool_call_update","call_id":"a","output":"工作日志"})),
            None
        );
        for frame in [
            json!({"type":"permission_resolved","request_id":"approved"}),
            json!({"type":"agent_message_chunk","text":"已完成"}),
            json!({"type":"prompt_finished","prompt_id":42,"stop_reason":"end_turn"}),
        ] {
            assert_eq!(send(frame.clone()), Some(frame));
        }
        assert_eq!(
            send(json!({"type":"tool_call_output_delta","call_id":"a","chunk":"后台输出"})),
            None
        );
        assert!(send(thought).is_some());
    }
}
