//! ACP v1 JSON-RPC 2.0 异步客户端事件循环与指令下发。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::Result;
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;

use super::PendingKind;
use super::incoming::handle_incoming;
use super::process::{
    send_json, spawn_child, terminate_process_group, terminate_process_tree_async,
};
use super::quota::{self, QuotaClient, QuotaError};
use super::types::*;

/// 基于 stdio JSON-RPC 2.0 传输的外部 ACP v1 客户端。
pub struct AcpClient {
    /// 当前进程的账号额度查询与通知通道
    pub quota: QuotaClient,
    cmd_tx: mpsc::UnboundedSender<AcpCommand>,
    /// 原子持有的子进程 PID（`0` 表示无子进程或已清理，避免重复终止或误杀复用 PID）
    child_pid: Arc<AtomicU32>,
}

impl AcpClient {
    /// 启动默认不带附加环境变量的外部 ACP 子进程。
    ///
    /// # Errors
    ///
    /// 当目标程序不存在、无法创建子进程或获取 stdio 管道失败时返回错误。
    #[allow(dead_code)]
    pub fn spawn(
        program: String,
        args: Vec<String>,
        cwd: String,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
    ) -> Result<Self> {
        Self::spawn_with_env(program, args, cwd, Vec::new(), event_tx)
    }

    /// 【ACP 客户端】【带环境变量启动后端】启动 ACP 子进程并注入附加环境变量。
    ///
    /// # Errors
    ///
    /// 当子进程启动或获取 stdio 句柄失败时返回错误。
    pub fn spawn_with_env(
        program: String,
        args: Vec<String>,
        cwd: String,
        extra_env: Vec<(String, String)>,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
    ) -> Result<Self> {
        let auto_authenticate = !has_gemini_api_key(&extra_env);
        let mut spawned = spawn_child(&program, &args, &cwd, extra_env)?;
        let child_pid = Arc::new(AtomicU32::new(spawned.child_pid.unwrap_or(0)));
        let loop_pid = Arc::clone(&child_pid);
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<AcpCommand>();

        let (quota, mut quota_link) = quota::channel();

        tokio::spawn(async move {
            let mut writer = spawned.stdin;
            let mut reader = tokio::io::BufReader::new(spawned.stdout).lines();
            let mut next_id: u64 = 1;
            let mut pending: HashMap<u64, PendingKind> = HashMap::new();
            let mut legacy_model_option: Option<ConfigOption> = None;

            // 1. 立即发送 initialize 握手请求
            let init_id = next_id;
            next_id += 1;
            pending.insert(init_id, PendingKind::Initialize);
            let init_req = json!({
                "jsonrpc": "2.0",
                "id": init_id,
                "method": "initialize",
                "params": {
                    "protocolVersion": 1,
                    "clientCapabilities": {
                        "fs": {
                            "readTextFile": true,
                            "writeTextFile": true
                        },
                        "terminal": false,
                        "elicitation": {
                            "form": {}
                        }
                    },
                    "clientInfo": {
                        "name": "winc",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            });
            if send_json(&mut writer, &init_req).await.is_err() {
                let _ = event_tx.send(AcpEvent::Disconnected("ACP 管道写入失败".into()));
                return;
            }

            // 2. 【ACP】【复用连接】会话命令与账号额度查询共享请求序号，独立接收响应
            loop {
                tokio::select! {
                    maybe_cmd = cmd_rx.recv() => {
                        let Some(cmd) = maybe_cmd else { break; };
                        if matches!(cmd, AcpCommand::Shutdown) {
                            terminate_process_tree_async(take_pid(&loop_pid)).await;
                            let _ = spawned.child.kill().await;
                            break;
                        }
                        dispatch_command(
                            cmd,
                            &mut next_id,
                            &mut pending,
                            &legacy_model_option,
                            &mut writer,
                            &event_tx,
                        )
                        .await;
                    }
                    Some(reply) = quota_link.requests.recv(), if quota_link.ready() => {
                        if !quota_link.supported() {
                            let _ = reply.send(Err(QuotaError::Unsupported));
                            continue;
                        }
                        // 【ACP】【清理超时请求】丢弃接收端已关闭的请求，避免无响应时持续积累
                        pending.retain(|_, kind| !matches!(kind, PendingKind::QuotaStatus(tx) if tx.is_closed()));
                        if reply.is_closed() {
                            continue;
                        }
                        let id = next_id;
                        next_id += 1;
                        let request = json!({"jsonrpc":"2.0","id":id,"method":"quota/status","params":{}});
                        if send_json(&mut writer, &request).await.is_ok() {
                            pending.insert(id, PendingKind::QuotaStatus(reply));
                        } else {
                            let _ = reply.send(Err(QuotaError::Disconnected));
                        }
                    }
                    line_res = reader.next_line() => {
                        match line_res {
                            Ok(Some(line)) => {
                                let trimmed = line.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                                    continue;
                                };
                                handle_incoming(
                                    &msg,
                                    &mut pending,
                                    &mut legacy_model_option,
                                    &mut writer,
                                    &event_tx,
                                    &quota_link,
                                    &mut next_id,
                                    auto_authenticate,
                                )
                                .await;
                            }
                            Ok(None) => {
                                loop_pid.store(0, Ordering::Release);
                                let tail = spawned.stderr_buf.lock().await.join(" | ");
                                let reason = if tail.is_empty() {
                                    "ACP 后端进程已退出".to_string()
                                } else {
                                    format!("ACP 后端进程已退出: {tail}")
                                };
                                let _ = event_tx.send(AcpEvent::Disconnected(reason));
                                break;
                            }
                            Err(err) => {
                                loop_pid.store(0, Ordering::Release);
                                let _ = event_tx.send(AcpEvent::Disconnected(format!(
                                    "读取 ACP 输出失败: {err}"
                                )));
                                break;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            cmd_tx,
            child_pid,
            quota,
        })
    }

    /// 投递协议命令给外部 ACP 子进程。
    pub fn send(&self, cmd: AcpCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// 构造测试用桩客户端句柄。
    #[cfg(any(test, feature = "test-support"))]
    pub fn dummy_for_test(cmd_tx: mpsc::UnboundedSender<AcpCommand>) -> Self {
        Self {
            cmd_tx,
            child_pid: Arc::new(AtomicU32::new(0)),
            quota: quota::channel().0,
        }
    }

    /// 优雅终止 ACP 后端及其整棵进程树。
    pub async fn shutdown(&self) {
        let _ = self.cmd_tx.send(AcpCommand::Shutdown);
        terminate_process_tree_async(take_pid(&self.child_pid)).await;
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(AcpCommand::Shutdown);
        terminate_process_group(take_pid(&self.child_pid));
    }
}

/// 【ACP 客户端】【认证环境探测】判断子进程是否已具备可用的 `GEMINI_API_KEY` 网关凭据。
///
/// 参数:
/// - `extra_env`: 启动 ACP 子进程时附加的环境变量列表
///
/// 返回:
/// - 存在非空 `GEMINI_API_KEY`（附加环境优先，其次继承当前进程环境）时返回 `true`
fn has_gemini_api_key(extra_env: &[(String, String)]) -> bool {
    if let Some((_, value)) = extra_env
        .iter()
        .rev()
        .find(|(key, _)| key == "GEMINI_API_KEY")
    {
        return !value.trim().is_empty();
    }
    std::env::var("GEMINI_API_KEY")
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

/// 原子取出并清零子进程 PID，确保同一进程树只会被终止一次。
fn take_pid(slot: &AtomicU32) -> Option<u32> {
    let pid = slot.swap(0, Ordering::AcqRel);
    (pid > 0).then_some(pid)
}

async fn dispatch_command(
    cmd: AcpCommand,
    next_id: &mut u64,
    pending: &mut HashMap<u64, PendingKind>,
    legacy_model_option: &Option<ConfigOption>,
    writer: &mut tokio::process::ChildStdin,
    event_tx: &mpsc::UnboundedSender<AcpEvent>,
) {
    match cmd {
        AcpCommand::Shutdown => {}
        AcpCommand::NewSession { cwd } => {
            let id = *next_id;
            *next_id += 1;
            pending.insert(id, PendingKind::NewSession);
            let req = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/new",
                "params": { "cwd": cwd, "mcpServers": [] }
            });
            let _ = send_json(writer, &req).await;
        }
        AcpCommand::LoadSession { session_id, cwd } => {
            let id = *next_id;
            *next_id += 1;
            pending.insert(
                id,
                PendingKind::LoadSession {
                    session_id: session_id.clone(),
                },
            );
            let req = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/load",
                "params": { "sessionId": session_id, "cwd": cwd, "mcpServers": [] }
            });
            let _ = send_json(writer, &req).await;
        }
        AcpCommand::ListSessions { cwd } => {
            let id = *next_id;
            *next_id += 1;
            pending.insert(id, PendingKind::ListSessions);
            let params = match cwd {
                Some(c) => json!({ "cwd": c }),
                None => json!({}),
            };
            let req = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/list",
                "params": params
            });
            let _ = send_json(writer, &req).await;
        }
        AcpCommand::Prompt {
            prompt_id,
            session_id,
            text,
            images,
        } => {
            let id = *next_id;
            *next_id += 1;
            pending.insert(id, PendingKind::Prompt { prompt_id });
            let mut prompt_blocks: Vec<Value> = Vec::with_capacity(images.len() + 1);
            for img in images {
                prompt_blocks.push(json!({
                    "type": "image",
                    "mimeType": img.mime_type,
                    "data": img.base64_data
                }));
            }
            if !text.trim().is_empty() || prompt_blocks.is_empty() {
                prompt_blocks.push(json!({ "type": "text", "text": text }));
            }
            let req = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/prompt",
                "params": { "sessionId": session_id, "prompt": prompt_blocks }
            });
            let _ = send_json(writer, &req).await;
        }
        AcpCommand::Cancel { session_id } => {
            let notif = json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": { "sessionId": session_id }
            });
            let _ = send_json(writer, &notif).await;
        }
        AcpCommand::SetConfigOption {
            session_id,
            config_id,
            value,
        } => {
            let id = *next_id;
            *next_id += 1;
            if config_id == "model" && legacy_model_option.is_some() {
                pending.insert(
                    id,
                    PendingKind::SetLegacyModel {
                        model_id: value.clone(),
                    },
                );
                let req = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "session/set_model",
                    "params": { "sessionId": session_id, "modelId": value }
                });
                let _ = send_json(writer, &req).await;
            } else {
                pending.insert(id, PendingKind::SetConfigOption);
                let req = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "session/set_config_option",
                    "params": { "sessionId": session_id, "configId": config_id, "value": value }
                });
                let _ = send_json(writer, &req).await;
            }
        }
        AcpCommand::SetMode {
            session_id,
            mode_id,
        } => {
            let id = *next_id;
            *next_id += 1;
            pending.insert(id, PendingKind::SetMode);
            let req = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/set_mode",
                "params": { "sessionId": session_id, "modeId": mode_id }
            });
            let _ = send_json(writer, &req).await;
        }
        AcpCommand::GoalOp { .. } => {
            let _ = event_tx.send(AcpEvent::Error(
                "当前外部 ACP 后端不支持内置结构化 GoalOp（请使用 `/goal` 指令由后端处理）".into(),
            ));
        }
        AcpCommand::ExportRequest { session_id, .. } => {
            let _ = event_tx.send(AcpEvent::RequestExported {
                session_id,
                result: Err(std::io::ErrorKind::Unsupported.into()),
            });
        }
        AcpCommand::InspectSystemPrompt { .. } => {
            let _ = event_tx.send(AcpEvent::Error(
                "当前外部 ACP 后端未暴露内部系统提示词，仅内置内核支持 `/system-prompt`".into(),
            ));
        }
        AcpCommand::InspectSessionTree { .. }
        | AcpCommand::NavigateSessionTree { .. }
        | AcpCommand::ForkSessionFromNode { .. } => {
            let _ = event_tx.send(AcpEvent::Error(
                "当前外部 ACP 后端不支持会话分支树交互跳转，请切换至内置内核".into(),
            ));
        }
        AcpCommand::AskBtw {
            btw_id, session_id, ..
        } => {
            let _ = event_tx.send(AcpEvent::BtwFinished {
                btw_id,
                session_id,
                usage: None,
                error: Some(
                    "当前外部 ACP 后端暂不支持 /btw 旁路追问，请切换至内置内核 (builtin) 使用"
                        .into(),
                ),
                cancelled: false,
            });
        }
        AcpCommand::CancelBtw { .. } => {}
        AcpCommand::AnswerPermission { rpc_id, option_id } => {
            let outcome = match option_id {
                Some(opt) => json!({ "outcome": "selected", "optionId": opt }),
                None => json!({ "outcome": "cancelled" }),
            };
            let resp = json!({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "result": { "outcome": outcome }
            });
            let _ = send_json(writer, &resp).await;
        }
        AcpCommand::AnswerElicitation {
            rpc_id,
            action,
            content,
        } => {
            let mut result = serde_json::Map::new();
            result.insert("action".into(), Value::String(action));
            if let Some(c) = content {
                result.insert("content".into(), c);
            }
            let resp = json!({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "result": Value::Object(result)
            });
            let _ = send_json(writer, &resp).await;
        }
    }
}
