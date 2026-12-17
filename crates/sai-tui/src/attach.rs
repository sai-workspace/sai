//! 【终端附着】【本地守护进程附着会话】通过 `~/.config/sai-agent/remote/server.lock` 自动发现
//! 运行中的 `sai serve` 守护进程或 Winc 内嵌网关，实时同步流式输出并支持终端协同发消息与审批。

use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::Result;
use tokio::io::{AsyncBufReadExt, BufReader};

use sai_server::ipc::attach::AttachClient;
use sai_server::protocol::dto::CreateSessionRequest;
use sai_server::protocol::stream::{ClientSessionCommand, ServerSessionEvent};

/// 附着到本机运行中的 `sai-server`（或 Winc 内嵌网关）并进入实时会话协同模式。
///
/// 参数:
/// - `target_session`: 可选指定会话 ID；为空时自动附着首个活跃会话，无活跃会话时创建新会话
/// - `cwd`: 创建新会话时的工作区目录覆盖
/// - `backend`: 创建新会话时的后端标识覆盖
///
/// 返回:
/// - 正常退出返回 `Ok(())`
pub async fn run_attach(
    target_session: Option<String>,
    cwd: Option<PathBuf>,
    backend: Option<String>,
) -> Result<()> {
    // 1. 发现并校验本机运行中的 sai-server / Winc 网关
    let client = AttachClient::discover(None).await?;
    let status = client.status().await?;
    println!(
        "【终端附着】【连接成功】网关端口: {:?}  公网地址: {}  活跃会话: {}",
        status.gateway_port,
        status.public_url.as_deref().unwrap_or("仅局域网/本机"),
        status.active_sessions
    );

    // 2. 选择目标会话或新建会话
    let session_id = match target_session.filter(|s| !s.trim().is_empty()) {
        Some(sid) => sid,
        None => {
            let sessions = client.list_sessions().await?;
            if let Some(live) = sessions.iter().find(|s| s.live) {
                println!(
                    "已自动附着在线会话: {} [{}] ({})",
                    live.title, live.backend_badge, live.session_id
                );
                live.session_id.clone()
            } else {
                let created = client
                    .create_session(CreateSessionRequest {
                        cwd: cwd.map(|p| p.to_string_lossy().into_owned()),
                        backend,
                        initial_prompt: None,
                        model: None,
                    })
                    .await?;
                println!(
                    "未检测到活跃会话，已在网关新建会话: {} ({})",
                    created.backend_badge, created.session_id
                );
                created.session_id
            }
        }
    };

    // 3. 建立实时 WebSocket 双向通道并监听键盘输入
    let (cmd_tx, mut ev_rx) = client.connect_session_ws(&session_id).await?;
    println!(
        "输入消息回车发送；快捷命令: /allow <req_id> [opt_id] | /deny <req_id> | /cancel | /quit"
    );

    let mut stdin_lines = BufReader::new(tokio::io::stdin()).lines();
    let mut last_permission: Option<(String, Option<String>)> = None;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("\n已断开终端附着（远端会话继续在后台运行）。");
                break;
            }
            maybe_ev = ev_rx.recv() => {
                let Some(ev) = maybe_ev else {
                    println!("\n网关会话流已关闭。");
                    break;
                };
                render_event(&ev, &mut last_permission);
            }
            line_res = stdin_lines.next_line() => {
                match line_res {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if trimmed == "/quit" || trimmed == "/exit" {
                            break;
                        }
                        if trimmed == "/cancel" {
                            let _ = cmd_tx.send(ClientSessionCommand::Cancel);
                            println!("[已发送中断指令]");
                            continue;
                        }
                        if let Some(rest) = trimmed.strip_prefix("/allow") {
                            let mut parts = rest.split_whitespace();
                            let req_id = parts.next().map(str::to_owned).or_else(|| last_permission.as_ref().map(|p| p.0.clone()));
                            let opt_id = parts.next().map(str::to_owned).or_else(|| last_permission.as_ref().and_then(|p| p.1.clone()));
                            if let Some(rid) = req_id {
                                let _ = cmd_tx.send(ClientSessionCommand::AnswerPermission {
                                    request_id: rid,
                                    option_id: opt_id,
                                });
                            } else {
                                println!("[当前无待审批权限请求]");
                            }
                            continue;
                        }
                        if let Some(rest) = trimmed.strip_prefix("/deny") {
                            let req_id = rest.split_whitespace().next().map(str::to_owned).or_else(|| last_permission.as_ref().map(|p| p.0.clone()));
                            if let Some(rid) = req_id {
                                let _ = cmd_tx.send(ClientSessionCommand::AnswerPermission {
                                    request_id: rid,
                                    option_id: None,
                                });
                            } else {
                                println!("[当前无待审批权限请求]");
                            }
                            continue;
                        }
                        let _ = cmd_tx.send(ClientSessionCommand::Prompt {
                            text: trimmed.to_owned(),
                            images: Vec::new(),
                            steer: false,
                        });
                    }
                    Ok(None) | Err(_) => break,
                }
            }
        }
    }

    Ok(())
}

fn render_event(
    event: &ServerSessionEvent,
    last_permission: &mut Option<(String, Option<String>)>,
) {
    match event {
        ServerSessionEvent::Snapshot { snapshot } => {
            println!(
                "--- 会话快照: {} ({}) 条目数: {} ---",
                snapshot.title,
                snapshot.backend,
                snapshot.timeline.len()
            );
            for p in &snapshot.pending_permissions {
                let default_opt = p.options.first().map(|o| o.option_id.clone());
                *last_permission = Some((p.request_id.clone(), default_opt));
                println!("[待审批] {} (id: {})", p.title, p.request_id);
            }
        }
        ServerSessionEvent::AgentMessageChunk { text } => {
            print!("{text}");
            let _ = io::stdout().flush();
        }
        ServerSessionEvent::ToolCall { title, status, .. } => {
            println!("\n[工具] {title} ({status})");
        }
        ServerSessionEvent::PermissionRequested { request } => {
            let default_opt = request.options.first().map(|o| o.option_id.clone());
            *last_permission = Some((request.request_id.clone(), default_opt));
            println!(
                "\n[需审批] {} (id: {}) — 输入 /allow 放行或 /deny 拒绝",
                request.title, request.request_id
            );
        }
        ServerSessionEvent::ElicitationRequested { request } => {
            println!(
                "\n[Agent 提问] {} (id: {})",
                request.message, request.request_id
            );
        }
        ServerSessionEvent::PromptFinished { stop_reason, .. } => {
            println!("\n--- 回合结束 ({stop_reason}) ---");
        }
        ServerSessionEvent::Error { message }
        | ServerSessionEvent::PromptRejected { message, .. } => {
            println!("\n[错误] {message}");
        }
        _ => {}
    }
}
