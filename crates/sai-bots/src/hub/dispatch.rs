//! 【远程网关】【命令分派】负责将网页/附着端发来的 `ClientSessionCommand`
//! 精准路由至桌面嵌入式宿主（Winc）、常驻 Bot 或已脱离 Worker 的后端，并核对审批请求。

use std::sync::atomic::Ordering;

use anyhow::Result;
use sai_core::acp::{AcpCommand, BackendHandle};

use crate::protocol::stream::ClientSessionCommand;

use super::SessionHub;
use super::bridge::{HostBridgeCommand, convert_client_images};
use super::session::LiveSessionState;

impl SessionHub {
    /// 执行来自网页端或 `--attach` 客户端的会话控制指令（自动路由至桌面宿主、Bot 或脱离后端）。
    ///
    /// 参数:
    /// - `session_id`: 目标会话 ID
    /// - `cmd`: 客户端指令载荷
    ///
    /// 返回:
    /// - 成功投递返回 `Ok(())`，会话不存在或请求 ID 不匹配时返回错误
    pub fn dispatch_command(&self, session_id: &str, cmd: ClientSessionCommand) -> Result<()> {
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        // 1. 【个人助手】【命令准入】与网页会话共用校验和认领逻辑
        if guard.bot_sinks.contains_key(session_id) || guard.bot_history.contains_key(session_id) {
            return guard.send_bot_command(session_id, cmd);
        }
        // 2. 【共享服务】【原子受理】先释放中枢锁，再由真实会话核对并认领，避免与原生客户端同时报成功
        if let Some(session) = guard.sessions.get(session_id)
            && let Some(sink) = session.shared_sink.clone()
        {
            let command = session.shared_command(cmd)?;
            drop(guard);
            return command.map_or(Ok(()), |cmd| sink(cmd));
        }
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
            .or_else(|| {
                is_desktop
                    .then(|| guard.host_sinks.get("desktop"))
                    .flatten()
            })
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
                // 1. 【子代理】【消息投递】先确认目标可接收指令，失败时保留会话原有运行状态
                if is_desktop && let Some(sink) = host_sink {
                    sink.send(HostBridgeCommand::Prompt {
                        session_id: session_id.to_owned(),
                        backend: backend_id,
                        text: text.clone(),
                        images: core_images,
                        steer,
                    })
                    .map_err(|_| anyhow::anyhow!("外部宿主已断开"))?;
                } else {
                    let handle = guard
                        .detached_backends
                        .get(session_id)
                        .ok_or_else(|| anyhow::anyhow!("托管后端 {backend_id} 未运行"))?;
                    handle.send(AcpCommand::Prompt {
                        prompt_id: self.next_prompt_id.fetch_add(1, Ordering::Relaxed),
                        session_id: session_id.to_owned(),
                        text: text.clone(),
                        images: core_images,
                    });
                }
                // 2. 【子代理】【会话状态】释放会话锁前写入消息，确保先于后端事件展示
                if let Some(session) = guard.sessions.get_mut(session_id) {
                    session.record_user_prompt(text, labels);
                }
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
                Ok(())
            }
            ClientSessionCommand::AnswerPermission {
                request_id,
                option_id,
            } => {
                // 1. 【远程网关】【审批核对】先只读验证请求存在且选项属于该请求，失败时不消费卡片
                let rpc_id = {
                    let session = guard
                        .sessions
                        .get(session_id)
                        .ok_or_else(|| anyhow::anyhow!("目标会话未处于活跃状态: {session_id}"))?;
                    let (_, req) = session
                        .pending_permissions
                        .iter()
                        .find(|(id, _)| id == &request_id)
                        .ok_or_else(|| {
                            anyhow::anyhow!("待审批请求已失效或已被处理: {request_id}")
                        })?;
                    if let Some(option) = option_id.as_deref()
                        && !req.options.iter().any(|o| o.option_id == option)
                    {
                        anyhow::bail!("审批选项不属于当前请求: {option}");
                    }
                    req.rpc_id.clone()
                };
                // 2. 【远程网关】【审批路由】先投递到目标宿主或脱离后端，发送失败时保留待审批卡片
                if is_desktop && let Some(sink) = host_sink {
                    sink.send(HostBridgeCommand::AnswerPermission {
                        session_id: session_id.to_owned(),
                        backend: backend_id,
                        rpc_id,
                        option_id: option_id.clone(),
                    })
                    .map_err(|_| anyhow::anyhow!("外部宿主已断开"))?;
                } else if let Some(detached) = guard.detached_backends.get(session_id) {
                    detached.send(AcpCommand::AnswerPermission { rpc_id, option_id });
                } else {
                    anyhow::bail!("托管后端 {backend_id} 未运行");
                }
                // 3. 【远程网关】【审批消费】投递成功后再移除卡片并广播已解决事件
                guard
                    .sessions
                    .get_mut(session_id)
                    .and_then(|s| s.take_permission(&request_id))
                    .ok_or_else(|| anyhow::anyhow!("待审批请求已失效或已被处理: {request_id}"))?;
                Ok(())
            }
            ClientSessionCommand::AnswerElicitation {
                request_id,
                action,
                content,
            } => {
                let session = guard
                    .sessions
                    .get(session_id)
                    .ok_or_else(|| anyhow::anyhow!("会话已离线"))?;
                let (_, req) = session
                    .pending_elicitations
                    .iter()
                    .find(|(id, _)| id == &request_id)
                    .ok_or_else(|| anyhow::anyhow!("表单已失效"))?;
                req.validate_answer(&action, content.as_ref())?;
                let rpc_id = req.rpc_id.clone();
                if is_desktop && let Some(sink) = host_sink {
                    sink.send(HostBridgeCommand::AnswerElicitation {
                        session_id: session_id.to_owned(),
                        backend: backend_id,
                        rpc_id,
                        action,
                        content,
                    })
                    .map_err(|_| anyhow::anyhow!("外部宿主已断开"))?;
                } else if let Some(detached) = guard.detached_backends.get(session_id) {
                    detached.send(AcpCommand::AnswerElicitation {
                        rpc_id,
                        action,
                        content,
                    });
                } else {
                    anyhow::bail!("目标会话未运行");
                }
                if let Some(session) = guard.sessions.get_mut(session_id) {
                    session.take_elicitation(&request_id);
                }
                Ok(())
            }
            ClientSessionCommand::SetConfigOption { config_id, value } => {
                // 1. 【远程网关】【配置校验】仅允许当前内核已声明且选项合法的公开配置项
                let session = guard
                    .sessions
                    .get(session_id)
                    .ok_or_else(|| anyhow::anyhow!("目标会话未处于活跃状态: {session_id}"))?;
                validate_config_option(session, &config_id, &value)?;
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
                Ok(())
            }
            ClientSessionCommand::SetMode { mode_id } => {
                // 1. 【远程网关】【模式校验】仅允许当前内核已声明的模式
                let session = guard
                    .sessions
                    .get(session_id)
                    .ok_or_else(|| anyhow::anyhow!("目标会话未处于活跃状态: {session_id}"))?;
                validate_mode(session, &mode_id)?;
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
                Ok(())
            }
            ClientSessionCommand::Ping { .. } | ClientSessionCommand::Ack { .. } => Ok(()),
        }
    }

    /// 优雅关闭托管池内全部后端实例。
    pub async fn shutdown_managed_backends(&self) {
        let mut handles: Vec<BackendHandle> = {
            let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
            let list: Vec<BackendHandle> =
                guard.detached_backends.drain().map(|(_, h)| h).collect();
            list
        };
        for handle in handles.drain(..) {
            handle.shutdown().await;
        }
    }
}

/// 【远程网关】【内部标识】判断配置项或模式是否属于内核内部保留标识。
fn is_internal_id(id: &str) -> bool {
    id.trim().starts_with("__")
}

/// 【远程网关】【配置校验】核对配置编号与取值均属于当前内核已声明选项。
pub(super) fn validate_config_option(
    session: &LiveSessionState,
    config_id: &str,
    value: &str,
) -> Result<()> {
    if is_internal_id(config_id) {
        anyhow::bail!("不允许设置内部配置项: {config_id}");
    }
    let option = session
        .config_options
        .iter()
        .find(|opt| opt.id == config_id)
        .ok_or_else(|| anyhow::anyhow!("当前内核未声明配置项: {config_id}"))?;
    if !option.options.iter().any(|choice| choice.value == value) {
        anyhow::bail!("配置项 {config_id} 不支持选项: {value}");
    }
    Ok(())
}

/// 【远程网关】【模式校验】核对 `SetMode` 是否属于当前内核已声明的模式。
pub(super) fn validate_mode(session: &LiveSessionState, mode_id: &str) -> Result<()> {
    if is_internal_id(mode_id) {
        anyhow::bail!("不允许设置内部模式: {mode_id}");
    }
    let declared = session.declared_modes.iter().any(|mode| mode.id == mode_id)
        || session
            .config_options
            .iter()
            .find(|opt| opt.id == "mode")
            .is_some_and(|opt| opt.options.iter().any(|choice| choice.value == mode_id));
    if !declared {
        anyhow::bail!("当前内核未授权模式: {mode_id}");
    }
    Ok(())
}
