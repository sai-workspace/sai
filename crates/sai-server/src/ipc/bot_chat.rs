//! 【个人助手】【聊天视图】终端和桌面共用消息投影，工具执行记录留在服务端，审批与普通提问分开处理。

use crate::hub::bot_hooks::BOT_REVIEW_PREFIX;
use crate::protocol::dto::TimelineItemDto;
use crate::protocol::stream::{
    ClientSessionCommand, ElicitationRequestDto, PermissionOptionDto, PermissionRequestDto,
    ServerSessionEvent as Event,
};
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct BotChat {
    reviews: VecDeque<PermissionRequestDto>,
    has_text: bool,
    separate: bool,
}

/// 【个人助手】【审批识别】传入提问表单，只有服务端单次审批使用权限界面。
fn is_review(request: &ElicitationRequestDto) -> bool {
    request.request_id.starts_with(BOT_REVIEW_PREFIX)
        && request.fields.len() == 1
        && request.fields[0].key == "confirm_bot_tool"
}

/// 【个人助手】【审批详情】接收待确认的操作，保留原始编号和完整命令，返回只允许本次裁决的权限卡。
fn permission(request: ElicitationRequestDto) -> PermissionRequestDto {
    let (title, raw_input) = match request.message.split_once("\nBash\n") {
        Some((reason, command)) => (
            reason.to_owned(),
            Some(serde_json::json!({"command":command})),
        ),
        None => (request.message, None),
    };
    PermissionRequestDto {
        tool_call_id: request.elicitation_id,
        rpc_id: request.rpc_id,
        request_id: request.request_id,
        session_id: request.session_id,
        title,
        kind: "other".into(),
        raw_input,
        options: [("reject_once", "拒绝"), ("allow_once", "允许本次")]
            .into_iter()
            .map(|(id, label)| PermissionOptionDto {
                option_id: id.into(),
                name: label.into(),
                kind: id.into(),
            })
            .collect(),
        audit_escalation: None,
    }
}

/// 【个人助手】【提交审批】接收会话、原请求编号和选择，仅将明确允许的 Bot 审批转换为单次批准。
pub(super) fn answer(
    sid: &str,
    request_id: String,
    option_id: Option<String>,
) -> ClientSessionCommand {
    if sid.starts_with("bot_") && request_id.starts_with(BOT_REVIEW_PREFIX) {
        let allow = option_id.as_deref() == Some("allow_once");
        return ClientSessionCommand::AnswerElicitation {
            request_id,
            action: if allow { "accept" } else { "decline" }.into(),
            content: allow.then(|| serde_json::json!({"confirm_bot_tool":true})),
        };
    }
    ClientSessionCommand::AnswerPermission {
        request_id,
        option_id,
    }
}

impl BotChat {
    /// 【个人助手】【聊天投影】接收服务端事件，返回界面需要的事件，运行中复用客户端已有的单行状态。
    pub(super) fn project(&mut self, event: Event) -> Option<Event> {
        match event {
            Event::Snapshot { mut snapshot } => {
                *self = Self::default();
                snapshot.timeline.retain_mut(|item| match item {
                    TimelineItemDto::User { .. } => {
                        self.has_text = false;
                        true
                    }
                    TimelineItemDto::Assistant { text, .. } => {
                        if self.has_text {
                            text.insert_str(0, "\n\n");
                        }
                        self.has_text = true;
                        true
                    }
                    TimelineItemDto::Notice { is_error, .. } => *is_error,
                    _ => false,
                });
                snapshot.pending_elicitations.retain(|req| {
                    if is_review(req) {
                        self.reviews.push_back(permission(req.clone()));
                        false
                    } else {
                        true
                    }
                });
                snapshot
                    .pending_permissions
                    .extend(self.reviews.front().cloned());
                Some(Event::Snapshot { snapshot })
            }
            Event::ToolCall { .. } | Event::Plan { .. } | Event::AgentThoughtChunk { .. } => {
                self.separate = self.has_text;
                None
            }
            Event::ToolCallUpdate { .. } | Event::ToolCallOutputDelta { .. } => None,
            Event::AgentMessageChunk { mut text } if !text.is_empty() => {
                if self.separate {
                    text.insert_str(0, "\n\n");
                }
                self.has_text = true;
                self.separate = false;
                Some(Event::AgentMessageChunk { text })
            }
            Event::UserMessage { .. }
            | Event::PromptFinished { .. }
            | Event::PromptRejected { .. } => {
                self.has_text = false;
                self.separate = false;
                Some(event)
            }
            Event::ElicitationRequested { request } if is_review(&request) => {
                if self
                    .reviews
                    .iter()
                    .any(|r| r.request_id == request.request_id)
                {
                    return None;
                }
                self.reviews.push_back(permission(request));
                (self.reviews.len() == 1).then(|| Event::PermissionRequested {
                    request: self.reviews[0].clone(),
                })
            }
            other => Some(other),
        }
    }

    /// 【个人助手】【审批队列】接收任一端已裁决的编号，当前卡关闭后返回下一张待处理的卡。
    pub(super) fn resolve(&mut self, id: &str) -> Option<Event> {
        let index = self.reviews.iter().position(|r| r.request_id == id)?;
        self.reviews.remove(index);
        if index != 0 {
            return None;
        }
        self.reviews
            .front()
            .cloned()
            .map(|request| Event::PermissionRequested { request })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::dto::SessionActivityState;
    use crate::protocol::stream::{
        ElicitationFieldDto, ElicitationFieldKindDto, SessionSnapshotDto,
    };
    use serde_json::json;

    /// 【个人助手】【模拟审批】传入操作编号，返回具有完整执行内容的权限请求表单。
    fn review(id: &str) -> ElicitationRequestDto {
        let key = format!("bot_review_{id}");
        ElicitationRequestDto {
            request_id: format!("rpc_{key}"),
            rpc_id: json!(key),
            session_id: "bot_test".into(),
            elicitation_id: key,
            mode: "form".into(),
            message: "单次确认\n工作目录：/project\nBash\nprintf test".into(),
            url: None,
            fields: vec![ElicitationFieldDto {
                key: "confirm_bot_tool".into(),
                title: "允许本次操作吗？".into(),
                description: String::new(),
                required: true,
                kind: ElicitationFieldKindDto::Boolean { default: false },
                other_key: None,
                other_title: String::new(),
            }],
        }
    }

    /// 【个人助手】【回放过滤】无参数，验证重连和实时事件只展示消息，审批与问答互不占用。
    #[test]
    fn history_and_live_events_hide_tools_but_keep_decisions() {
        let mut chat = BotChat::default();
        let mut question = review("question");
        question.request_id = "rpc_question".into();
        let snapshot = SessionSnapshotDto {
            session_id: "bot_test".into(),
            title: String::new(),
            cwd: String::new(),
            backend: "builtin".into(),
            state: SessionActivityState::Idle,
            timeline: vec![
                TimelineItemDto::User {
                    id: 1,
                    text: "开始".into(),
                    image_labels: vec![],
                },
                TimelineItemDto::Thought {
                    id: 2,
                    text: "思考".into(),
                    elapsed_ms: None,
                },
                TimelineItemDto::Tool {
                    id: 3,
                    call_id: "call".into(),
                    name: "bash".into(),
                    title: "命令".into(),
                    tool_kind: "execute".into(),
                    status: "completed".into(),
                    raw_input: None,
                    output: "执行记录".into(),
                    diffs: vec![],
                },
                TimelineItemDto::Assistant {
                    id: 4,
                    text: "完成".into(),
                    done_line: None,
                },
            ],
            pending_permissions: vec![],
            pending_elicitations: vec![review("a"), review("b"), question],
            config_options: vec![],
            current_mode: None,
            current_model: None,
            context_used: 0,
            context_window: 0,
        };
        let Some(Event::Snapshot { snapshot }) = chat.project(Event::Snapshot { snapshot }) else {
            panic!("应保留聊天快照");
        };
        assert_eq!(snapshot.timeline.len(), 2);
        assert_eq!(snapshot.pending_elicitations[0].request_id, "rpc_question");
        assert_eq!(snapshot.pending_permissions.len(), 1);
        let card = &snapshot.pending_permissions[0];
        assert_eq!(card.request_id, "rpc_bot_review_a");
        assert_eq!(card.raw_input.as_ref().unwrap()["command"], "printf test");
        assert!(
            chat.project(Event::ElicitationRequested {
                request: review("a")
            })
            .is_none()
        );
        assert!(
            matches!(chat.resolve("rpc_bot_review_a"), Some(Event::PermissionRequested { request }) if request.request_id == "rpc_bot_review_b")
        );
        assert!(
            chat.project(Event::ToolCallOutputDelta {
                call_id: "a".into(),
                chunk: "日志".into()
            })
            .is_none()
        );
        assert!(
            chat.project(Event::AgentThoughtChunk {
                text: "思考".into()
            })
            .is_none()
        );
        assert!(
            matches!(chat.project(Event::AgentMessageChunk { text: "结果".into() }), Some(Event::AgentMessageChunk { text }) if text.ends_with("结果"))
        );
    }

    /// 【个人助手】【裁决回传】无参数，验证仅明确批准时发送原表单确认，普通会话仍走权限协议。
    #[test]
    fn review_answers_match_original_request_and_default_to_decline() {
        let id = "rpc_bot_review_a";
        for option in [
            None,
            Some("reject_once"),
            Some("allow_always"),
            Some("allow_once"),
        ] {
            let ClientSessionCommand::AnswerElicitation {
                request_id,
                action,
                content,
            } = answer("bot_test", id.into(), option.map(String::from))
            else {
                panic!("应答复原审批表单")
            };
            assert_eq!(request_id, id);
            if option == Some("allow_once") {
                assert_eq!(action, "accept");
                assert_eq!(content.unwrap()["confirm_bot_tool"], true);
            } else {
                assert_eq!(action, "decline");
                assert!(content.is_none());
            }
        }
        assert!(matches!(
            answer("normal", id.into(), None),
            ClientSessionCommand::AnswerPermission { .. }
        ));
    }
}
