//! 【终端附着】【常驻 Bot 同屏交互视图】支持 `sai --bot <id>` 与 `sai bot chat <id>`：
//! 1. 自动 `ensure` 本机 `sai daemon` 并上线指定 Bot（共享唯一持久化 `bot_<id>` 会话）；
//! 2. 实时同步微信、Winc 与手机端的全部消息、工具调用与 Worker 完工汇总；
//! 3. 支持内置指令 `/workers`、`/attach <sid> [name]`、`/detach [wid]`、`/allow`、`/deny`、`/cancel`。

use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::Result;
use tokio::io::{AsyncBufReadExt, BufReader};

use sai_server::protocol::stream::{ClientSessionCommand, ServerSessionEvent};

use crate::personal::daemon_ensure::ensure_daemon_running;

/// 附着到本机常驻 `sai daemon` 中指定 Bot 的唯一持久会话，并进入实时同屏交互循环。
///
/// 参数:
/// - `bot_id`: 目标 Bot 标识
/// - `cwd`: 若需自动拉起守护进程时的默认工作区路径
///
/// 返回:
/// - 正常断开返回 `Ok(())`
pub async fn run_bot_attach(bot_id: &str, cwd: Option<PathBuf>) -> Result<()> {
    // 1. 自动确保 sai daemon 在线并激活指定常驻 Bot
    let client = ensure_daemon_running(cwd.as_deref()).await?;
    let session_id = client.start_bot(bot_id).await?;
    println!(
        "【常驻 Bot】【同屏已连接】Bot: {}  会话: {}  （与微信 / Winc / 手机共享同一长期上下文）",
        bot_id, session_id
    );
    println!(
        "快捷指令: /workers | /attach <session_id> [name] | /detach [worker_id] | /allow | /deny | /cancel | /quit"
    );

    // 2. 建立 WebSocket 实时流双向订阅
    let (cmd_tx, mut ev_rx) = client.connect_session_ws(&session_id).await?;
    let mut stdin_lines = BufReader::new(tokio::io::stdin()).lines();
    let mut last_permission: Option<(String, Option<String>)> = None;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("\n已退出同屏视图（常驻 Bot `{bot_id}` 与其 IM 连接继续在后台在线工作）。");
                break;
            }
            maybe_ev = ev_rx.recv() => {
                let Some(ev) = maybe_ev else {
                    println!("\n与守护进程的 Bot 会话流已断开。");
                    break;
                };
                render_bot_event(&ev, &mut last_permission);
            }
            line_res = stdin_lines.next_line() => {
                match line_res {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if trimmed == "/quit" || trimmed == "/exit" {
                            println!("已断开同屏视图（常驻 Bot `{bot_id}` 继续在后台在线）。");
                            break;
                        }
                        if trimmed == "/cancel" {
                            let _ = cmd_tx.send(ClientSessionCommand::Cancel);
                            println!("[已发送中断指令]");
                            continue;
                        }
                        if trimmed == "/workers" {
                            match client.list_bot_workers(bot_id).await {
                                Ok(snap) => {
                                    println!("--- Bot `{}` 下属 Worker ({}) ---", bot_id, snap.workers.len());
                                    for w in &snap.workers {
                                        let wt = w
                                            .worktree_branch
                                            .as_deref()
                                            .map(|b| format!(" branch={b}"))
                                            .unwrap_or_default();
                                        println!(
                                            "  - {} ({}) [{}] acp={} cwd={}{}",
                                            w.worker_id, w.name, w.status, w.acp, w.cwd, wt
                                        );
                                    }
                                    if !snap.live_sessions.is_empty() {
                                        println!("--- 可纳管在线会话 ({}) ---", snap.live_sessions.len());
                                        for s in &snap.live_sessions {
                                            println!(
                                                "  - {} [{}|{}] {} ({})",
                                                s.session_id, s.backend, s.source, s.title, s.cwd
                                            );
                                        }
                                    }
                                }
                                Err(err) => println!("[查询 Worker 失败] {err}"),
                            }
                            continue;
                        }
                        if let Some(rest) = trimmed.strip_prefix("/attach ") {
                            let mut parts = rest.split_whitespace();
                            if let Some(sid) = parts.next() {
                                let name = parts.next();
                                match client.attach_session_to_bot(bot_id, sid, name).await {
                                    Ok(msg) => println!("[已纳管] {msg}"),
                                    Err(err) => println!("[纳管失败] {err}"),
                                }
                            } else {
                                println!("用法: /attach <session_id> [name]");
                            }
                            continue;
                        }
                        if trimmed == "/detach" || trimmed.starts_with("/detach ") {
                            let target = trimmed
                                .strip_prefix("/detach")
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            match client.detach_bot_worker(bot_id, target).await {
                                Ok(msg) => println!("[已脱离] {msg}"),
                                Err(err) => println!("[脱离失败] {err}"),
                            }
                            continue;
                        }
                        if let Some(rest) = trimmed.strip_prefix("/allow") {
                            let mut parts = rest.split_whitespace();
                            let req_id = parts
                                .next()
                                .map(str::to_owned)
                                .or_else(|| last_permission.as_ref().map(|p| p.0.clone()));
                            let opt_id = parts
                                .next()
                                .map(str::to_owned)
                                .or_else(|| last_permission.as_ref().and_then(|p| p.1.clone()));
                            if let Some(rid) = req_id {
                                let _ = cmd_tx.send(ClientSessionCommand::AnswerPermission {
                                    request_id: rid,
                                    option_id: opt_id,
                                });
                            } else {
                                println!("[当前无待审批请求]");
                            }
                            continue;
                        }
                        if let Some(rest) = trimmed.strip_prefix("/deny") {
                            let req_id = rest
                                .split_whitespace()
                                .next()
                                .map(str::to_owned)
                                .or_else(|| last_permission.as_ref().map(|p| p.0.clone()));
                            if let Some(rid) = req_id {
                                let _ = cmd_tx.send(ClientSessionCommand::AnswerPermission {
                                    request_id: rid,
                                    option_id: None,
                                });
                            } else {
                                println!("[当前无待审批请求]");
                            }
                            continue;
                        }
                        let _ = cmd_tx.send(ClientSessionCommand::Prompt {
                            text: trimmed.to_owned(),
                            images: Vec::new(),
                            steer: true,
                        });
                    }
                    Ok(None) | Err(_) => break,
                }
            }
        }
    }

    Ok(())
}

fn render_bot_event(
    event: &ServerSessionEvent,
    last_permission: &mut Option<(String, Option<String>)>,
) {
    match event {
        ServerSessionEvent::Snapshot { snapshot } => {
            println!(
                "--- 历史投影: {} ({} 条记录，状态 {:?}) ---",
                snapshot.title,
                snapshot.timeline.len(),
                snapshot.state
            );
            let skip = snapshot.timeline.len().saturating_sub(6);
            for item in snapshot.timeline.iter().skip(skip) {
                match item {
                    sai_server::protocol::dto::TimelineItemDto::User { text, .. } => {
                        let preview: String = text.chars().take(160).collect();
                        if !preview.trim().is_empty() {
                            println!("  [用户] {}", preview.replace('\n', " "));
                        }
                    }
                    sai_server::protocol::dto::TimelineItemDto::Assistant { text, .. } => {
                        let preview: String = text.chars().take(160).collect();
                        if !preview.trim().is_empty() {
                            println!("  [Bot] {}", preview.replace('\n', " "));
                        }
                    }
                    sai_server::protocol::dto::TimelineItemDto::Tool { title, status, .. } => {
                        println!("  [工具] {title} ({status})");
                    }
                    sai_server::protocol::dto::TimelineItemDto::Notice { text, .. } => {
                        let preview: String = text.chars().take(120).collect();
                        if !preview.trim().is_empty() {
                            println!("  [提示] {}", preview.replace('\n', " "));
                        }
                    }
                    _ => {}
                }
            }
            for p in &snapshot.pending_permissions {
                let default_opt = p.options.first().map(|o| o.option_id.clone());
                *last_permission = Some((p.request_id.clone(), default_opt));
                println!("[待审批] {} (id: {})", p.title, p.request_id);
            }
        }
        ServerSessionEvent::UserMessage { text, .. } => {
            println!("\n> {text}");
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
        ServerSessionEvent::PromptFinished { stop_reason, .. } => {
            println!("\n--- [完成: {stop_reason}] ---");
        }
        ServerSessionEvent::PromptRejected { message, .. }
        | ServerSessionEvent::Error { message } => {
            println!("\n[错误] {message}");
        }
        _ => {}
    }
}
