//! 【远程网关】【命令分派与托管后端事件泵】负责将移动端/附着端发来的 `ClientSessionCommand`
//! 精准路由至桌面嵌入式宿主（Winc）或本地托管 `BackendHandle` 池，并异步消费托管后端 `AcpEvent`。

use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::Result;
use tokio::sync::mpsc;

use sai_core::acp::{AcpCommand, AcpEvent, BackendHandle, resolve_acp_spec};

use crate::protocol::stream::ClientSessionCommand;

use super::bridge::{HostBridgeCommand, convert_client_images};
use super::session::LiveSessionState;
use super::{ManagedBackendSlot, SessionHub};

impl SessionHub {
    /// 执行来自手机端或 `--attach` 客户端的会话控制指令（自动路由至桌面宿主或托管后端）。
    ///
    /// 参数:
    /// - `session_id`: 目标会话 ID
    /// - `cmd`: 客户端指令载荷
    ///
    /// 返回:
    /// - 成功投递返回 `Ok(())`，会话不存在或请求 ID 不匹配时返回错误
    pub fn dispatch_command(&self, session_id: &str, cmd: ClientSessionCommand) -> Result<()> {
        // 1. 优先检查常驻 Personal Bot 会话信箱（零阻塞直接投递至 BotActor，由 BotActor 负责 steer 与事件镜像）
        {
            let guard = self.inner.lock().expect("SessionHub 锁中毒");
            if let Some(bot_tx) = guard.bot_sinks.get(session_id).cloned() {
                bot_tx
                    .send(cmd)
                    .map_err(|_| anyhow::anyhow!("常驻 Bot 会话已离线: {session_id}"))?;
                return Ok(());
            }
        }

        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        let (backend_id, is_desktop, host_id) = {
            let session = guard
                .sessions
                .get(session_id)
                .ok_or_else(|| anyhow::anyhow!("目标会话未处于活跃状态: {session_id}"))?;
            (
                session.backend.clone(),
                session.desktop_attached,
                session.host_id.clone(),
            )
        };
        let host_sink = host_id
            .as_deref()
            .and_then(|hid| guard.host_sinks.get(hid))
            .or_else(|| is_desktop.then(|| guard.host_sinks.get("desktop")).flatten())
            .cloned();

        match cmd {
            ClientSessionCommand::Prompt {
                text,
                images,
                steer,
            } => {
                let labels: Vec<String> = images
                    .iter()
                    .enumerate()
                    .map(|(i, img)| format!("图片#{} ({})", i + 1, img.mime_type))
                    .collect();
                let core_images = convert_client_images(images);
                if let Some(session) = guard.sessions.get_mut(session_id) {
                    session.record_user_prompt(text.clone(), labels);
                }
                if is_desktop && let Some(sink) = host_sink {
                    sink.send(HostBridgeCommand::Prompt {
                        session_id: session_id.to_owned(),
                        backend: backend_id,
                        text,
                        images: core_images,
                        steer,
                    })
                    .map_err(|_| anyhow::anyhow!("外部宿主已断开"))?;
                    return Ok(());
                }
                let prompt_id = self.next_prompt_id.fetch_add(1, Ordering::Relaxed);
                if let Some(detached) = guard.detached_backends.get(session_id) {
                    detached.send(AcpCommand::Prompt {
                        prompt_id,
                        session_id: session_id.to_owned(),
                        text,
                        images: core_images,
                    });
                    return Ok(());
                }
                let slot = guard
                    .backends
                    .get(&backend_id)
                    .ok_or_else(|| anyhow::anyhow!("托管后端 {backend_id} 未运行"))?;
                slot.handle.send(AcpCommand::Prompt {
                    prompt_id,
                    session_id: session_id.to_owned(),
                    text,
                    images: core_images,
                });
                Ok(())
            }
            ClientSessionCommand::Cancel => {
                if is_desktop && let Some(sink) = host_sink {
                    let _ = sink.send(HostBridgeCommand::Cancel {
                        session_id: session_id.to_owned(),
                        backend: backend_id,
                    });
                    return Ok(());
                }
                if let Some(detached) = guard.detached_backends.get(session_id) {
                    detached.send(AcpCommand::Cancel {
                        session_id: session_id.to_owned(),
                    });
                    return Ok(());
                }
                if let Some(slot) = guard.backends.get(&backend_id) {
                    slot.handle.send(AcpCommand::Cancel {
                        session_id: session_id.to_owned(),
                    });
                }
                Ok(())
            }
            ClientSessionCommand::AnswerPermission {
                request_id,
                option_id,
            } => {
                let req = guard
                    .sessions
                    .get_mut(session_id)
                    .and_then(|s| s.take_permission(&request_id))
                    .ok_or_else(|| anyhow::anyhow!("待审批请求已失效或已被处理: {request_id}"))?;
                if is_desktop && let Some(sink) = host_sink {
                    let _ = sink.send(HostBridgeCommand::AnswerPermission {
                        session_id: session_id.to_owned(),
                        backend: backend_id,
                        rpc_id: req.rpc_id,
                        option_id,
                    });
                    return Ok(());
                }
                if let Some(detached) = guard.detached_backends.get(session_id) {
                    detached.send(AcpCommand::AnswerPermission {
                        rpc_id: req.rpc_id,
                        option_id,
                    });
                    return Ok(());
                }
                if let Some(slot) = guard.backends.get(&backend_id) {
                    slot.handle.send(AcpCommand::AnswerPermission {
                        rpc_id: req.rpc_id,
                        option_id,
                    });
                }
                Ok(())
            }
            ClientSessionCommand::AnswerElicitation {
                request_id,
                action,
                content,
            } => {
                let req = guard
                    .sessions
                    .get_mut(session_id)
                    .and_then(|s| s.take_elicitation(&request_id))
                    .ok_or_else(|| anyhow::anyhow!("待回答提问已失效或已被处理: {request_id}"))?;
                if is_desktop && let Some(sink) = host_sink {
                    let _ = sink.send(HostBridgeCommand::AnswerElicitation {
                        session_id: session_id.to_owned(),
                        backend: backend_id,
                        rpc_id: req.rpc_id,
                        action,
                        content,
                    });
                    return Ok(());
                }
                if let Some(detached) = guard.detached_backends.get(session_id) {
                    detached.send(AcpCommand::AnswerElicitation {
                        rpc_id: req.rpc_id,
                        action,
                        content,
                    });
                    return Ok(());
                }
                if let Some(slot) = guard.backends.get(&backend_id) {
                    slot.handle.send(AcpCommand::AnswerElicitation {
                        rpc_id: req.rpc_id,
                        action,
                        content,
                    });
                }
                Ok(())
            }
            ClientSessionCommand::SetConfigOption { config_id, value } => {
                if is_desktop && let Some(sink) = host_sink {
                    let _ = sink.send(HostBridgeCommand::SetConfigOption {
                        session_id: session_id.to_owned(),
                        backend: backend_id,
                        config_id,
                        value,
                    });
                    return Ok(());
                }
                if let Some(detached) = guard.detached_backends.get(session_id) {
                    detached.send(AcpCommand::SetConfigOption {
                        session_id: session_id.to_owned(),
                        config_id,
                        value,
                    });
                    return Ok(());
                }
                if let Some(slot) = guard.backends.get(&backend_id) {
                    slot.handle.send(AcpCommand::SetConfigOption {
                        session_id: session_id.to_owned(),
                        config_id,
                        value,
                    });
                }
                Ok(())
            }
            ClientSessionCommand::SetMode { mode_id } => {
                if is_desktop && let Some(sink) = host_sink {
                    let _ = sink.send(HostBridgeCommand::SetMode {
                        session_id: session_id.to_owned(),
                        backend: backend_id,
                        mode_id,
                    });
                    return Ok(());
                }
                if let Some(detached) = guard.detached_backends.get(session_id) {
                    detached.send(AcpCommand::SetMode {
                        session_id: session_id.to_owned(),
                        mode_id,
                    });
                    return Ok(());
                }
                if let Some(slot) = guard.backends.get(&backend_id) {
                    slot.handle.send(AcpCommand::SetMode {
                        session_id: session_id.to_owned(),
                        mode_id,
                    });
                }
                Ok(())
            }
            ClientSessionCommand::Ping { .. } | ClientSessionCommand::Ack { .. } => Ok(()),
        }
    }

    /// 优雅关闭托管池内全部后端实例。
    pub async fn shutdown_managed_backends(&self) {
        let mut handles: Vec<BackendHandle> = {
            let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
            let mut list: Vec<BackendHandle> = guard
                .backends
                .drain()
                .map(|(_, slot)| slot.handle)
                .collect();
            list.extend(guard.detached_backends.drain().map(|(_, h)| h));
            list
        };
        for handle in handles.drain(..) {
            handle.shutdown().await;
        }
    }

    /// 按需惰性启动指定规范标识的托管后端并拉起事件泵任务。
    pub(super) fn ensure_managed_backend(self: &Arc<Self>, backend_id: &str, cwd: &str) -> Result<()> {
        let launch = {
            let guard = self.inner.lock().expect("SessionHub 锁中毒");
            if guard.backends.contains_key(backend_id) {
                return Ok(());
            }
            guard.launch.clone()
        };

        let spec = resolve_acp_spec(Some(backend_id), "builtin");
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<AcpEvent>();
        let handle = if spec.is_builtin {
            BackendHandle::spawn_builtin(cwd.to_owned(), Vec::new(), launch, event_tx)?
        } else {
            BackendHandle::spawn_external_with_env(
                spec.program.clone(),
                spec.args.clone(),
                cwd.to_owned(),
                spec.env.clone(),
                event_tx,
            )?
        };

        {
            let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
            guard.backends.insert(
                backend_id.to_owned(),
                ManagedBackendSlot {
                    handle,
                    create_waiters: Vec::new(),
                },
            );
        }

        // 启动后台事件泵，将托管后端的 AcpEvent 投影到对应 LiveSessionState 与推送队列
        let hub = Arc::clone(self);
        let key = backend_id.to_owned();
        let default_cwd = cwd.to_owned();
        tokio::spawn(async move {
            let mut active_sid: Option<String> = None;
            while let Some(ev) = event_rx.recv().await {
                hub.handle_managed_backend_event(&key, &default_cwd, &mut active_sid, ev);
            }
            let mut guard = hub.inner.lock().expect("SessionHub 锁中毒");
            guard.backends.remove(&key);
        });

        Ok(())
    }

    fn handle_managed_backend_event(
        &self,
        backend_id: &str,
        fallback_cwd: &str,
        active_sid: &mut Option<String>,
        event: AcpEvent,
    ) {
        let pushes = {
            let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
            match &event {
                AcpEvent::SessionReady {
                    session_id, is_load, ..
                } => {
                    *active_sid = Some(session_id.clone());
                    let waiter = if !*is_load {
                        guard.backends.get_mut(backend_id).and_then(|slot| {
                            if slot.create_waiters.is_empty() {
                                None
                            } else {
                                Some(slot.create_waiters.remove(0))
                            }
                        })
                    } else {
                        None
                    };
                    let cwd = waiter
                        .as_ref()
                        .map(|w| w.cwd.clone())
                        .unwrap_or_else(|| fallback_cwd.to_owned());
                    let session = guard
                        .sessions
                        .entry(session_id.clone())
                        .or_insert_with(|| {
                            LiveSessionState::new(
                                session_id.clone(),
                                backend_id.to_owned(),
                                cwd,
                                false,
                            )
                        });
                    let p = session.apply_acp_event(&event);
                    if let Some(w) = waiter {
                        let _ = w.reply.send(Ok(session_id.clone()));
                    }
                    p
                }
                _ => {
                    let target_sid = extract_event_session_id(&event)
                        .map(str::to_owned)
                        .or_else(|| active_sid.clone());
                    let Some(sid) = target_sid else {
                        return;
                    };
                    let session = guard.sessions.entry(sid.clone()).or_insert_with(|| {
                        LiveSessionState::new(
                            sid,
                            backend_id.to_owned(),
                            fallback_cwd.to_owned(),
                            false,
                        )
                    });
                    session.apply_acp_event(&event)
                }
            }
        };
        for p in pushes {
            self.push.broadcast(p);
        }
    }
}

fn extract_event_session_id(event: &AcpEvent) -> Option<&str> {
    match event {
        AcpEvent::SessionReady { session_id, .. } => Some(session_id.as_str()),
        AcpEvent::Update { session_id, .. } => Some(session_id.as_str()),
        AcpEvent::PermissionRequested(req) => Some(req.session_id.as_str()),
        AcpEvent::ElicitationRequested(req) => Some(req.session_id.as_str()),
        _ => None,
    }
}
