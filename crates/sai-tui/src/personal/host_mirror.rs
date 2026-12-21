//! 【多宿主桥接】【sai-tui 实时会话双向镜像】将当前终端中运行的普通会话与外部 ACP 会话
//! （`builtin` / `agy` / `codex` / `claude`，无论位于前台还是停泊在后台并行槽位中）实时镜像至本机
//! `sai daemon`，并接纳来自 Bot 协调器的下行控制指令，实现 `普通/ACP 会话 <--> Bot Worker` 无缝互转。

use sai_core::acp::{AcpCommand, AcpEvent, resolve_acp_spec};
use sai_server::ipc::host_bridge_client::HostBridgeClient;
use sai_server::protocol::host_bridge::HostBridgeDownstream;
use tokio::sync::mpsc;

use crate::app::{App, InFlightPrompt, QueuedMessage};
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

    /// 退出前优雅关闭宿主镜像连接并通知 `sai daemon` 清理当前所有主后端普通/ACP 会话。
    pub fn shutdown_host_bridge(&mut self) {
        if let Some(bridge) = self.personal_live.host_bridge.take() {
            if self.active_backend_id == 0
                && let Some(sid) = self.transcript.session_id.as_deref()
            {
                bridge.close_session(sid);
            }
            for slot in self.parallel_sessions.values() {
                if slot.backend_id == 0 && !slot.session_id.is_empty() {
                    bridge.close_session(&slot.session_id);
                }
            }
            if let Some(prev) = self.personal_live.last_mirrored_primary_sid.take() {
                bridge.close_session(&prev);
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

    /// 将主后端（`backend_id == 0`，覆盖前台与已停泊后台槽位）收到的 `AcpEvent` 镜像至 `sai daemon`。
    /// 即使当前用户切入 Bot 标签页，原终端普通/ACP 会话事件仍持续镜像，确保 Bot 协调不断链。
    pub(crate) fn mirror_primary_acp_event(&mut self, ev: &AcpEvent) {
        let Some(bridge) = self.personal_live.host_bridge.clone() else {
            return;
        };
        let backend = self.primary_backend_label();
        match ev {
            AcpEvent::SessionReady {
                session_id,
                current_mode,
                current_model_name,
                ..
            } => {
                if session_id.trim().is_empty() || session_id.starts_with("bot_") {
                    return;
                }
                // 1. 若旧主后端会话不再停泊于 parallel_sessions 中，通知 daemon 摘除陈旧镜像
                if let Some(prev) = self.personal_live.last_mirrored_primary_sid.as_deref()
                    && prev != session_id.as_str()
                    && !self
                        .parallel_sessions
                        .values()
                        .any(|s| s.session_id == prev)
                {
                    bridge.close_session(prev);
                }
                self.personal_live.last_mirrored_primary_sid = Some(session_id.clone());

                // 2. 精确读取该会话所属槽位（前台或停泊后台）的标题、目录与运行态
                let (cwd, title, running) = if let Some(slot) = self
                    .parallel_sessions
                    .values()
                    .find(|s| s.backend_id == 0 && s.session_id == *session_id)
                {
                    let t = slot
                        .transcript
                        .title
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format!("{backend} 会话"));
                    (slot.cwd.clone(), t, slot.is_generating())
                } else {
                    let t = self
                        .transcript
                        .title
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format!("{backend} 会话"));
                    (
                        self.cwd.clone(),
                        t,
                        self.active_backend_id == 0 && self.is_generating(),
                    )
                };
                bridge.sync_session(
                    session_id.clone(),
                    backend,
                    cwd,
                    title,
                    running,
                    current_model_name.clone(),
                    current_mode.clone(),
                );
            }
            _ => {
                let (sid, cwd) = self.resolve_primary_mirror_target(ev);
                let Some(sid) = sid else {
                    return;
                };
                if sid.starts_with("bot_") {
                    return;
                }
                bridge.mirror_acp_event(&sid, &backend, &cwd, ev);
            }
        }
    }

    /// 将主后端用户在 TUI 本地提交的新消息镜像至 `sai daemon`。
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

    /// 处理来自 `sai daemon`（Bot 协调器或移动端）的下行控制指令，同时支持前台与停泊后台的普通/ACP 会话。
    pub(crate) fn handle_daemon_host_command(&mut self, cmd: HostBridgeDownstream) {
        match cmd {
            HostBridgeDownstream::Prompt {
                session_id, text, ..
            } => {
                // 1. 命中当前前台主后端会话：置位防回声标志后复用 dispatch_prompt
                if self.active_backend_id == 0
                    && self.transcript.session_id.as_deref() == Some(session_id.as_str())
                {
                    self.personal_live.suppress_mirror_prompt = true;
                    self.dispatch_prompt(QueuedMessage {
                        text,
                        images: Vec::new(),
                        already_displayed: false,
                        from_user: false,
                    });
                    self.personal_live.suppress_mirror_prompt = false;
                    return;
                }

                // 2. 命中停泊在后台并行池中的主后端会话（例如用户已切入 /bots 标签）：更新槽位状态并派发指令
                let prompt_id = self.next_prompt_id;
                self.next_prompt_id = self.next_prompt_id.wrapping_add(1).max(1);
                if let Some(slot) = self
                    .parallel_sessions
                    .values_mut()
                    .find(|s| s.backend_id == 0 && s.session_id == session_id)
                {
                    let was_concurrent = !slot.in_flight_prompts.is_empty();
                    if !was_concurrent {
                        slot.transcript.begin_turn();
                    }
                    if was_concurrent {
                        slot.transcript.push_steer_user(text.clone(), Vec::new());
                    } else {
                        slot.transcript.push_user(text.clone(), Vec::new());
                    }
                    let user_entry_id = slot.transcript.entries.last().map(|e| e.id);
                    slot.in_flight_prompts.push(InFlightPrompt {
                        id: prompt_id,
                        message: QueuedMessage {
                            text: text.clone(),
                            images: Vec::new(),
                            already_displayed: false,
                            from_user: false,
                        },
                        user_entry_id,
                        was_concurrent,
                    });
                    slot.busy = true;
                }
                if let Some(client) = &self.client {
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
                session_id,
                rpc_id,
                option_id,
                ..
            } => {
                if self
                    .permission
                    .as_ref()
                    .is_some_and(|(req, _)| req.rpc_id == rpc_id)
                {
                    self.permission = None;
                }
                for slot in self.parallel_sessions.values_mut() {
                    if slot.session_id == session_id
                        && slot
                            .permission
                            .as_ref()
                            .is_some_and(|(req, _)| req.rpc_id == rpc_id)
                    {
                        slot.permission = None;
                    }
                }
                if let Some(client) = &self.client {
                    client.send(AcpCommand::AnswerPermission { rpc_id, option_id });
                }
            }
            HostBridgeDownstream::AnswerElicitation {
                session_id,
                rpc_id,
                action,
                content,
                ..
            } => {
                if self
                    .elicitation
                    .as_ref()
                    .is_some_and(|e| e.req.rpc_id == rpc_id)
                {
                    self.elicitation = None;
                }
                for slot in self.parallel_sessions.values_mut() {
                    if slot.session_id == session_id
                        && slot
                            .elicitation
                            .as_ref()
                            .is_some_and(|e| e.req.rpc_id == rpc_id)
                    {
                        slot.elicitation = None;
                    }
                }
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

    /// 按显式 `session_id`、`prompt_id` 精确反查主后端事件归属的会话 ID 与工作目录（同时覆盖前台与停泊后台槽位）。
    fn resolve_primary_mirror_target(&self, ev: &AcpEvent) -> (Option<String>, String) {
        // 1. 事件自身携带 session_id 时优先精确匹配
        let explicit_sid = match ev {
            AcpEvent::Update { session_id, .. } if !session_id.is_empty() => {
                Some(session_id.clone())
            }
            AcpEvent::PermissionRequested(req) if !req.session_id.is_empty() => {
                Some(req.session_id.clone())
            }
            AcpEvent::ElicitationRequested(req) if !req.session_id.is_empty() => {
                Some(req.session_id.clone())
            }
            _ => None,
        };
        if let Some(sid) = explicit_sid {
            if let Some(slot) = self
                .parallel_sessions
                .values()
                .find(|s| s.backend_id == 0 && s.session_id == sid)
            {
                return (Some(sid), slot.cwd.clone());
            }
            return (Some(sid), self.cwd.clone());
        }

        // 2. PromptFinished / PromptRejected 按 prompt_id 反查在途槽位，避免多会话串台
        let event_prompt_id = match ev {
            AcpEvent::PromptFinished { prompt_id, .. }
            | AcpEvent::PromptRejected { prompt_id, .. }
                if *prompt_id != 0 =>
            {
                Some(*prompt_id)
            }
            _ => None,
        };
        if let Some(pid) = event_prompt_id {
            if self.active_backend_id == 0
                && self.in_flight_prompts.iter().any(|p| p.id == pid)
                && let Some(sid) = self.transcript.session_id.clone()
            {
                return (Some(sid), self.cwd.clone());
            }
            if let Some(slot) = self
                .parallel_sessions
                .values()
                .find(|s| s.backend_id == 0 && s.in_flight_prompts.iter().any(|p| p.id == pid))
            {
                return (Some(slot.session_id.clone()), slot.cwd.clone());
            }
        }

        // 3. 兜底：若前台正是主后端则返回前台；否则回退到最近活跃的停泊主后端会话
        if self.active_backend_id == 0
            && let Some(sid) = self.transcript.session_id.clone()
        {
            return (Some(sid), self.cwd.clone());
        }
        if let Some(slot) = self
            .parallel_sessions
            .values()
            .filter(|s| s.backend_id == 0 && !s.session_id.is_empty())
            .max_by_key(|s| s.last_activity_at)
        {
            return (Some(slot.session_id.clone()), slot.cwd.clone());
        }
        (
            self.personal_live.last_mirrored_primary_sid.clone(),
            self.cwd.clone(),
        )
    }
}
