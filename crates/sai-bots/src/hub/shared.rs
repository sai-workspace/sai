//! 【共享服务】【网页请求】网页使用原生会话的命令入口，确认帧只报告执行器是否受理。
use super::{
    SessionHub,
    bridge::convert_client_images,
    dispatch::{validate_config_option, validate_mode},
    session::LiveSessionState,
};
use crate::protocol::stream::ClientSessionCommand as Web;
use anyhow::{Context, Result, ensure};
use sai_core::acp::{AcpCommand as Cmd, AcpEvent};
use std::sync::Arc;

pub(super) type SharedSink = Arc<dyn Fn(Cmd) -> Result<()> + Send + Sync>;

impl SessionHub {
    /// 【共享服务】【发布会话】用 id、backend、cwd 和已有更新构建只读投影，注册弱引用回调 sink，遇编号冲突拒绝覆盖。
    pub fn register_shared_session<'a>(
        &self,
        id: &str,
        backend: &str,
        cwd: &str,
        history: impl Iterator<Item = &'a AcpEvent>,
        ready: &AcpEvent,
        sink: impl Fn(Cmd) -> Result<()> + Send + Sync + 'static,
    ) -> Result<()> {
        let mut session = LiveSessionState::new(id.into(), backend.into(), cwd.into(), true);
        session.host_id = Some("app-server".into());
        session.host_kind = session.host_id.clone();
        session.shared_sink = Some(Arc::new(sink));
        for event in history {
            session.apply_acp_event(event);
        }
        session.running = false;
        session.transcript.mark_loaded_turns_finished();
        session.apply_acp_event(ready);
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        ensure!(!guard.sessions.contains_key(id), "会话编号已登记");
        guard.sessions.insert(id.into(), session);
        Ok(())
    }

    /// 【共享服务】【清理空会话】按 id 判断网页是否仍有订阅，防止只读连接误触发空闲回收。
    pub fn has_web_subscribers(&self, id: &str) -> bool {
        self.inner
            .lock()
            .expect("SessionHub 锁中毒")
            .sessions
            .get(id)
            .is_some_and(|session| session.events_tx.receiver_count() > 0)
    }
}

impl LiveSessionState {
    /// 【共享服务】【核对操作】把网页请求 web 转为会话命令，不提前消费审批或更新历史，心跳返回空。
    pub(super) fn shared_command(&self, web: Web) -> Result<Option<Cmd>> {
        let session_id = self.session_id.clone();
        Ok(Some(match web {
            Web::Prompt { text, images, .. } => Cmd::Prompt {
                session_id,
                prompt_id: 0,
                text,
                images: convert_client_images(images),
            },
            Web::Cancel => Cmd::Cancel { session_id },
            Web::AnswerPermission {
                request_id,
                option_id,
            } => {
                let (_, req) = self
                    .pending_permissions
                    .iter()
                    .find(|(key, _)| key == &request_id)
                    .context("审批已失效")?;
                Cmd::AnswerPermission {
                    rpc_id: req.rpc_id.clone(),
                    option_id,
                }
            }
            Web::AnswerElicitation {
                request_id,
                action,
                content,
            } => {
                let (_, req) = self
                    .pending_elicitations
                    .iter()
                    .find(|(key, _)| key == &request_id)
                    .context("表单已失效")?;
                Cmd::AnswerElicitation {
                    rpc_id: req.rpc_id.clone(),
                    action,
                    content,
                }
            }
            Web::SetConfigOption { config_id, value } => {
                validate_config_option(self, &config_id, &value)?;
                Cmd::SetConfigOption {
                    session_id,
                    config_id,
                    value,
                }
            }
            Web::SetMode { mode_id } => {
                validate_mode(self, &mode_id)?;
                Cmd::SetMode {
                    session_id,
                    mode_id,
                }
            }
            Web::Ping { .. } | Web::Ack { .. } => return Ok(None),
        }))
    }
}
