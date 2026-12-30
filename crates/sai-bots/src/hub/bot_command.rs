//! 【个人助手】【命令准入】统一校验聊天页和桌面订阅发送的命令，审批只接受服务端已经展示的表单。
use super::{
    HubInner,
    dispatch::{validate_config_option, validate_mode},
};
use crate::protocol::stream::ClientSessionCommand as Command;
use anyhow::{Context, Result, bail};

impl HubInner {
    /// 【个人助手】【单次投递】在中枢锁内核对 sid 和 command，向在线信箱成功投递后才移除表单。
    pub(super) fn send_bot_command(&mut self, sid: &str, command: Command) -> Result<()> {
        let session = self.sessions.get_mut(sid).context("助手会话不存在")?;
        // 1. 审批仅使用单次确认表单，Worker 原始选项由专用接口和执行器核对
        let mut claim = None;
        match &command {
            Command::AnswerElicitation {
                request_id,
                action,
                content,
            } => {
                let (_, req) = session
                    .pending_elicitations
                    .iter()
                    .find(|(id, _)| id == request_id)
                    .context("表单已失效或已处理")?;
                req.validate_answer(action, content.as_ref())?;
                claim = Some(request_id.clone());
            }
            Command::AnswerPermission { .. } => bail!("请使用当前助手会话的审批表单"),
            Command::SetMode { mode_id } => validate_mode(session, mode_id)?,
            Command::SetConfigOption { config_id, value } => {
                validate_config_option(session, config_id, value)?
            }
            _ => {}
        }
        // 2. 入队表示受理，不代表执行成功；离线时不启动助手，也不消费申请
        self.bot_sinks
            .get(sid)
            .context("助手已离线")?
            .send(command)
            .map_err(|_| anyhow::anyhow!("助手已离线，命令未发送"))?;
        if let Some(id) = claim {
            session.take_elicitation(&id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::SessionHub;
    use sai_core::acp::{AcpEvent, ElicitationField, ElicitationFieldKind, ElicitationRequest};
    use serde_json::json;

    /// 【个人助手】【多端审批】核对迟到、非法、重复答复均不入队，其他会话和普通消息不能消费申请。
    #[test]
    fn only_the_matching_answer_reaches_the_mailbox_once() {
        let hub = SessionHub::new(".".into(), vec![], "builtin".into());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        hub.register_bot_session("bot_a".into(), "a".into(), ".".into(), None, tx)
            .unwrap();
        let (replacement, _) = tokio::sync::mpsc::unbounded_channel();
        assert!(
            hub.register_bot_session("bot_a".into(), "b".into(), ".".into(), None, replacement)
                .is_err()
        );
        let req = ElicitationRequest {
            rpc_id: json!("r1"),
            session_id: "bot_a".into(),
            elicitation_id: "question".into(),
            message: String::new(),
            mode: "form".into(),
            url: None,
            fields: vec![ElicitationField {
                key: "confirm_bot_tool".into(),
                title: String::new(),
                description: String::new(),
                kind: ElicitationFieldKind::Boolean { default: false },
                required: true,
                other_key: None,
                other_title: String::new(),
            }],
        };
        hub.ingest_bot_event("bot_a", &AcpEvent::ElicitationRequested(req));
        let answer = |id: &str, value| Command::AnswerElicitation {
            request_id: id.into(),
            action: "accept".into(),
            content: Some(json!({"confirm_bot_tool":value})),
        };
        assert!(
            hub.dispatch_command(
                "bot_a",
                Command::SetMode {
                    mode_id: "yolo".into()
                }
            )
            .is_err()
        );
        assert!(
            hub.dispatch_command("bot_a", answer("rpc_old", json!(true)))
                .is_err()
        );
        assert!(
            hub.dispatch_command("bot_b", answer("rpc_r1", json!(true)))
                .is_err()
        );
        assert!(
            hub.dispatch_command("bot_a", answer("rpc_r1", json!("true")))
                .is_err()
        );
        assert_eq!(hub.stats().1, 1);
        assert!(rx.try_recv().is_err());
        hub.dispatch_command("bot_a", answer("rpc_r1", json!(true)))
            .unwrap();
        assert!(
            hub.dispatch_command("bot_a", answer("rpc_r1", json!(true)))
                .is_err()
        );
        assert_eq!(hub.stats().1, 0);
        assert!(matches!(
            rx.try_recv(),
            Ok(Command::AnswerElicitation { .. })
        ));
        assert!(rx.try_recv().is_err());
    }
}
