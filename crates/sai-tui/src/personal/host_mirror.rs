//! 【多宿主桥接】【sai-tui 实时会话双向镜像】将当前终端中运行的普通会话与外部 ACP 会话
//! （`builtin` / `agy` / `codex` / `claude`，含活跃、运行中、待输入与待审批状态）实时镜像至本机
//! `sai daemon`，并接纳来自 Bot 协调器的下行控制指令，实现 `普通/ACP 会话 <--> Bot Worker` 无缝互转。

use sai_core::acp::{AcpCommand, AcpEvent, resolve_acp_spec};
use sai_server::ipc::host_bridge_client::HostBridgeClient;
use sai_server::protocol::host_bridge::HostBridgeDownstream;
use tokio::sync::mpsc;

use crate::app::{App, QueuedMessage};
use crate::personal::daemon_attach::DaemonAttachEvent;

/// 为 `sai-tui` 启动非阻塞自动重连的 `HostBridgeClient`，并将下行控制指令汇入现有 `daemon_tx`。
///
/// 参数:
/// - `enabled`: 非 demo 模式下启用
/// - `daemon_tx`: 复用既有主循环守护事件通道
///
/// 返回:
/// - 启用时返回 `Some(HostBridgeClient)`
pub fn spawn_tui_host_mirror(
    enabled: bool,
    daemon_tx: mpsc::UnboundedSender<DaemonAttachEvent>,
) -> Option<HostBridgeClient> {
    if !enabled {
        return None;
    }
    let (client, mut down_rx) = HostBridgeClient::spawn("sai-tui", None);
    tokio::spawn(async move {
        while let Some(cmd) = down_rx.recv().await {
            if daemon_tx.send(DaemonAttachEvent::HostCommand(cmd)).is_err() {
                break;
            }
        }
    });
    Some(client)
}

impl App {
    /// 挂载 `sai-tui` 宿主镜像客户端句柄。
    pub fn attach_host_bridge(&mut self, client: HostBridgeClient) {
        self.personal_live.host_bridge = Some(client);
    }

    /// 退出前优雅关闭宿主镜像连接并通知 `sai daemon` 清理当前会话。
    pub fn shutdown_host_bridge(&mut self) {
        if let Some(bridge) = self.personal_live.host_bridge.take() {
            if let Some(sid) = self.transcript.session_id.as_deref() {
                bridge.close_session(sid);
            }
            bridge.shutdown();
        }
    }

    /// 计算当前主后端（`builtin` / `agy` / `codex` / `claude`）的规范短标签。
    pub(crate) fn primary_backend_label(&self) -> String {
        if self.primary_host.is_builtin {
            "builtin".to_owned()
        } else {
            resolve_acp_spec(Some(&self.primary_host.current_spec), "builtin").label
        }
    }

    /// 将主后端收到的 `AcpEvent` 镜像至 `sai daemon`（自动跳过常驻 Bot 附着会话以免重复镜像）。
    pub(crate) fn mirror_primary_acp_event(&self, ev: &AcpEvent) {
        let Some(bridge) = &self.personal_live.host_bridge else {
            return;
        };
        if self.active_backend_id != 0 {
            return;
        }
        let backend = self.primary_backend_label();
        match ev {
            AcpEvent::SessionReady {
                session_id,
                current_mode,
                current_model_name,
                ..
            } => {
                if session_id.starts_with("bot_") {
                    return;
                }
                let title = self
                    .transcript
                    .title
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("{backend} 会话"));
                bridge.sync_session(
                    session_id.clone(),
                    backend,
                    self.cwd.clone(),
                    title,
                    self.busy,
                    current_model_name.clone(),
                    current_mode.clone(),
                );
            }
            _ => {
                let Some(sid) = self.transcript.session_id.as_deref() else {
                    return;
                };
                if sid.starts_with("bot_") {
                    return;
                }
                bridge.mirror_acp_event(sid, &backend, &self.cwd, ev);
            }
        }
    }

    /// 将主后端用户在 TUI 提交的新消息镜像至 `sai daemon`。
    pub(crate) fn mirror_primary_user_prompt(&self, session_id: &str, text: &str) {
        let Some(bridge) = &self.personal_live.host_bridge else {
            return;
        };
        if self.active_backend_id != 0 || session_id.starts_with("bot_") {
            return;
        }
        bridge.send_user_prompt(
            session_id.to_owned(),
            self.primary_backend_label(),
            self.cwd.clone(),
            text.to_owned(),
            Vec::new(),
        );
    }

    /// 处理来自 `sai daemon`（Bot 协调器或移动端）的下行控制指令，实现远程驱动本 TUI 活跃会话。
    pub(crate) fn handle_daemon_host_command(&mut self, cmd: HostBridgeDownstream) {
        match cmd {
            HostBridgeDownstream::Prompt {
                session_id, text, ..
            } => {
                if self.active_backend_id == 0
                    && self.transcript.session_id.as_deref() == Some(session_id.as_str())
                {
                    self.dispatch_prompt(QueuedMessage {
                        text,
                        images: Vec::new(),
                        already_displayed: false,
                    });
                } else if let Some(client) = &self.client {
                    let prompt_id = self.next_prompt_id;
                    self.next_prompt_id = self.next_prompt_id.wrapping_add(1).max(1);
                    client.send(AcpCommand::Prompt {
                        prompt_id,
                        session_id,
                        text,
                        images: Vec::new(),
                    });
                }
            }
            HostBridgeDownstream::Cancel { session_id, .. } => {
                if let Some(client) = &self.client {
                    client.send(AcpCommand::Cancel { session_id });
                }
            }
            HostBridgeDownstream::AnswerPermission {
                rpc_id, option_id, ..
            } => {
                if self
                    .permission
                    .as_ref()
                    .is_some_and(|(req, _)| req.rpc_id == rpc_id)
                {
                    self.permission = None;
                }
                if let Some(client) = &self.client {
                    client.send(AcpCommand::AnswerPermission { rpc_id, option_id });
                }
            }
            HostBridgeDownstream::AnswerElicitation {
                rpc_id,
                action,
                content,
                ..
            } => {
                if let Some(client) = &self.client {
                    client.send(AcpCommand::AnswerElicitation {
                        rpc_id,
                        action,
                        content,
                    });
                }
            }
            HostBridgeDownstream::SetConfigOption {
                session_id,
                config_id,
                value,
                ..
            } => {
                if let Some(client) = &self.client {
                    client.send(AcpCommand::SetConfigOption {
                        session_id,
                        config_id,
                        value,
                    });
                }
            }
            HostBridgeDownstream::SetMode {
                session_id,
                mode_id,
                ..
            } => {
                if let Some(client) = &self.client {
                    client.send(AcpCommand::SetMode {
                        session_id,
                        mode_id,
                    });
                }
            }
        }
    }
}
