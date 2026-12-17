//! 【远程网关】【统一多会话 Daemon 后端适配】将本机常驻 `sai daemon`（`AttachClient` + WebSocket）
//! 封装为标准 `sai_core::acp::BackendHandle`，供 `sai` TUI 与 Winc GUI 共同复用：
//! 1. 单一后端实例支持多会话复用（任意 `bot_<id>` 常驻 Bot 会话、脱离 Worker 与托管会话）；
//! 2. 附着 `bot_<id>` 时自动幂等上线对应 `BotActor` 并通过 `Snapshot` 完整回放历史上下文；
//! 3. 对本地已提交的用户消息自动做回声去重，同时实时呈现来自微信、TUI、Winc 或手机端的跨端输入；
//! 4. 客户端断开或关闭前台仅回收本地 WebSocket 协程，绝不终止后台 `sai daemon` 与常驻 Bot。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use sai_core::acp::{
    AcpCommand, AcpEvent, BackendHandle, PlanItem, SessionSummary, SessionUpdate, ToolImage,
    TurnMetrics,
};

use crate::protocol::dto::{CreateSessionRequest, TimelineItemDto};
use crate::protocol::stream::{
    ClientImagePayload, ClientSessionCommand, ServerSessionEvent, SessionSnapshotDto,
};

use super::attach::AttachClient;
use super::bot_chat::{self, BotChat};
use super::daemon_convert::{
    convert_config_options_from_dto, convert_diffs_from_dto, convert_elicitation_from_dto,
    convert_permission_from_dto, convert_usage_from_dto, default_daemon_modes, rpc_id_key,
};

/// 单条已附着 WebSocket 会话的客户端控制句柄与本地回声/在途 ID 协调表。
struct AttachedSession {
    ws_cmd_tx: mpsc::UnboundedSender<ClientSessionCommand>,
    local_echoes: Arc<Mutex<VecDeque<String>>>,
    local_prompt_ids: Arc<Mutex<VecDeque<u64>>>,
    pump_task: JoinHandle<()>,
}

/// 跨会话共享的 `rpc_id -> (session_id, request_id)` 审批映射表（支持并发权限/提问回复）。
type RequestIndex = Arc<Mutex<HashMap<String, (String, String)>>>;

/// 启动连接到本机 `sai daemon` 的多会话 `BackendHandle`（非阻塞立即返回并推送 `Initialized`）。
///
/// 参数:
/// - `client`: 已通过健康校验的本机 [`AttachClient`]
/// - `event_tx`: 向前端（`sai` TUI 或 Winc `AgentHost`）推送 `AcpEvent` 的发送端
///
/// 返回:
/// - 统一封装后的 [`BackendHandle::Channel`]
pub fn spawn_daemon_backend(
    client: AttachClient,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
) -> BackendHandle {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<AcpCommand>();
    tokio::spawn(run_daemon_backend_loop(client, cmd_rx, event_tx));
    BackendHandle::from_channel(cmd_tx)
}

/// 驱动多会话 Daemon 后端的异步主循环。
async fn run_daemon_backend_loop(
    client: AttachClient,
    mut cmd_rx: mpsc::UnboundedReceiver<AcpCommand>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
) {
    // 1. 立即完成协议握手通知，触发前端派发 ListSessions / LoadSession / NewSession
    let _ = event_tx.send(AcpEvent::Initialized {
        agent_name: "sai daemon".into(),
        agent_version: env!("CARGO_PKG_VERSION").into(),
    });

    let mut sessions: HashMap<String, AttachedSession> = HashMap::new();
    let request_index: RequestIndex = Arc::new(Mutex::new(HashMap::new()));

    // 2. 持续消费前端 ACP 命令，复用单连接池路由至对应会话 WebSocket
    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            AcpCommand::Shutdown => break,
            AcpCommand::ListSessions { .. } => {
                let c = client.clone();
                let tx = event_tx.clone();
                tokio::spawn(async move {
                    if let Ok(list) = c.list_sessions().await {
                        let summaries: Vec<SessionSummary> = list
                            .into_iter()
                            .map(|s| SessionSummary {
                                session_id: s.session_id,
                                cwd: s.cwd,
                                title: s.title,
                                updated_at: s.updated_at,
                                backend: "daemon".into(),
                                parent_session_id: s.parent_session_id,
                            })
                            .collect();
                        let _ = tx.send(AcpEvent::SessionsListed(summaries));
                    }
                });
            }
            AcpCommand::LoadSession { session_id, .. } => {
                let target_sid = session_id.trim().to_owned();
                if target_sid.is_empty() {
                    continue;
                }
                // 若为常驻 Bot 会话鍵，先幂等上线守护进程中的 BotActor（确保 IM 与持久化会话就绪）
                if let Some(bot_id) = target_sid.strip_prefix("bot_")
                    && !bot_id.trim().is_empty()
                    && let Err(err) = client.start_bot(bot_id).await
                {
                    let _ = event_tx.send(AcpEvent::Error(format!(
                        "启动常驻 Bot `{bot_id}` 失败：{err}"
                    )));
                    continue;
                }
                attach_ws_session(
                    &client,
                    &target_sid,
                    true,
                    &mut sessions,
                    &request_index,
                    &event_tx,
                )
                .await;
            }
            AcpCommand::NewSession { cwd } => {
                let req = CreateSessionRequest {
                    cwd: (!cwd.trim().is_empty()).then_some(cwd),
                    backend: Some("builtin".into()),
                    initial_prompt: None,
                    model: None,
                };
                match client.create_session(req).await {
                    Ok(ov) => {
                        attach_ws_session(
                            &client,
                            &ov.session_id,
                            false,
                            &mut sessions,
                            &request_index,
                            &event_tx,
                        )
                        .await;
                    }
                    Err(err) => {
                        let _ = event_tx.send(AcpEvent::Error(format!(
                            "在 sai daemon 创建新会话失败：{err}"
                        )));
                    }
                }
            }
            AcpCommand::Prompt {
                prompt_id,
                session_id,
                text,
                images,
            } => {
                let Some(sess) = sessions.get(&session_id) else {
                    let _ = event_tx.send(AcpEvent::PromptRejected {
                        prompt_id,
                        message: format!("常驻会话 `{session_id}` 尚未连接，请重试"),
                    });
                    continue;
                };
                let wire_images = images
                    .into_iter()
                    .map(|img| ClientImagePayload {
                        mime_type: img.mime_type,
                        base64_data: img.base64_data,
                    })
                    .collect();
                let command = ClientSessionCommand::Prompt {
                    text,
                    images: wire_images,
                    steer: false,
                };
                if let Err(message) = sess.send_prompt(prompt_id, command) {
                    let _ = event_tx.send(AcpEvent::PromptRejected { prompt_id, message });
                }
            }
            AcpCommand::Cancel { session_id } => {
                if let Some(sess) = sessions.get(&session_id) {
                    let _ = sess.ws_cmd_tx.send(ClientSessionCommand::Cancel);
                }
            }
            AcpCommand::SetConfigOption {
                session_id,
                config_id,
                value,
            } => {
                if let Some(sess) = sessions.get(&session_id) {
                    let _ = sess
                        .ws_cmd_tx
                        .send(ClientSessionCommand::SetConfigOption { config_id, value });
                }
            }
            AcpCommand::SetMode {
                session_id,
                mode_id,
            } => {
                if let Some(sess) = sessions.get(&session_id) {
                    let _ = sess
                        .ws_cmd_tx
                        .send(ClientSessionCommand::SetMode { mode_id });
                }
            }
            AcpCommand::AnswerPermission { rpc_id, option_id } => {
                let key = rpc_id_key(&rpc_id);
                if let Some((sid, req_id)) =
                    request_index.lock().ok().and_then(|mut m| m.remove(&key))
                    && let Some(sess) = sessions.get(&sid)
                {
                    let _ = sess
                        .ws_cmd_tx
                        .send(bot_chat::answer(&sid, req_id, option_id));
                }
            }
            AcpCommand::AnswerElicitation {
                rpc_id,
                action,
                content,
            } => {
                let key = rpc_id_key(&rpc_id);
                if let Some((sid, req_id)) =
                    request_index.lock().ok().and_then(|mut m| m.remove(&key))
                    && let Some(sess) = sessions.get(&sid)
                {
                    let _ = sess
                        .ws_cmd_tx
                        .send(ClientSessionCommand::AnswerElicitation {
                            request_id: req_id,
                            action,
                            content,
                        });
                }
            }
            _ => {}
        }
    }

    // 3. 仅终止客户端侧 WebSocket 转发任务，后台 sai daemon 与所有常驻 Bot 保持在线
    for (_, sess) in sessions.drain() {
        sess.pump_task.abort();
    }
}

/// 建立单个会话的 WebSocket 附着流并启动事件投影协程。
async fn attach_ws_session(
    client: &AttachClient,
    session_id: &str,
    is_load: bool,
    sessions: &mut HashMap<String, AttachedSession>,
    request_index: &RequestIndex,
    event_tx: &mpsc::UnboundedSender<AcpEvent>,
) {
    // 1. 若此前已存在同会话旧流，先安静摘除本地连接再重建（触发服务端下发最新完整 Snapshot）
    if let Some(prev) = sessions.remove(session_id) {
        prev.pump_task.abort();
    }

    let (ws_cmd_tx, mut ws_ev_rx) = match client.connect_session_ws(session_id).await {
        Ok(pair) => pair,
        Err(err) => {
            let _ = event_tx.send(AcpEvent::Error(format!(
                "附着常驻会话 `{session_id}` 失败：{err}"
            )));
            return;
        }
    };

    let local_echoes = Arc::new(Mutex::new(VecDeque::new()));
    let local_prompt_ids = Arc::new(Mutex::new(VecDeque::new()));
    let sid_owned = session_id.to_owned();
    let tx_pump = event_tx.clone();
    let echoes_pump = Arc::clone(&local_echoes);
    let pids_pump = Arc::clone(&local_prompt_ids);
    let req_idx = Arc::clone(request_index);

    // 2. 启动单会话下行事件泵：将 ServerSessionEvent 无损投影为 AcpEvent
    let pump_task = tokio::spawn(async move {
        let mut ready_emitted = false;
        let mut bot = sid_owned.starts_with("bot_").then(BotChat::default);
        while let Some(mut ev) = ws_ev_rx.recv().await {
            // 【个人助手】【聊天视图】仅将 Bot 审批转换为权限卡，完整保留原生时间线
            if let Some(chat) = bot.as_mut() {
                if let ServerSessionEvent::ElicitationResolved { request_id } = &ev
                    && let Some(key) =
                        request_id.strip_prefix(crate::hub::bot_hooks::BOT_REVIEW_PREFIX)
                {
                    if let Ok(mut idx) = req_idx.lock() {
                        idx.retain(|_, (sid, rid)| sid != &sid_owned || rid != request_id);
                    }
                    let _ = tx_pump.send(AcpEvent::PermissionResolved {
                        session_id: sid_owned.clone(),
                        rpc_id: serde_json::json!(format!("bot_review_{key}")),
                    });
                    if let Some(next) = chat.resolve(request_id) {
                        ev = next;
                    }
                }
                let Some(visible) = chat.project(ev) else {
                    continue;
                };
                ev = visible;
            }
            match ev {
                ServerSessionEvent::Snapshot { snapshot } => {
                    emit_snapshot_as_acp(&sid_owned, snapshot, is_load, &req_idx, &tx_pump);
                    ready_emitted = true;
                }
                ServerSessionEvent::UserMessage { text, image_labels } => {
                    let is_local_echo = echoes_pump.lock().ok().is_some_and(|mut q| {
                        if q.front().is_some_and(|head| head == text.trim()) {
                            q.pop_front();
                            true
                        } else {
                            false
                        }
                    });
                    if !is_local_echo {
                        let images = image_labels
                            .into_iter()
                            .map(|label| ToolImage {
                                path: Some(label),
                                mime_type: None,
                                base64_data: None,
                            })
                            .collect();
                        let _ = tx_pump.send(AcpEvent::Update {
                            session_id: sid_owned.clone(),
                            update: SessionUpdate::UserMessageChunk {
                                text,
                                images,
                                sent_at_ms: Some(chrono::Utc::now().timestamp_millis()),
                            },
                        });
                    }
                }
                ServerSessionEvent::AgentMessageChunk { text } => {
                    let _ = tx_pump.send(AcpEvent::Update {
                        session_id: sid_owned.clone(),
                        update: SessionUpdate::AgentMessageChunk(text),
                    });
                }
                ServerSessionEvent::AgentThoughtChunk { text } => {
                    let _ = tx_pump.send(AcpEvent::Update {
                        session_id: sid_owned.clone(),
                        update: SessionUpdate::AgentThoughtChunk(text),
                    });
                }
                ServerSessionEvent::ToolCall {
                    call_id,
                    name,
                    title,
                    kind,
                    status,
                    raw_input,
                    output,
                    diffs,
                } => {
                    let _ = tx_pump.send(AcpEvent::Update {
                        session_id: sid_owned.clone(),
                        update: SessionUpdate::ToolCall {
                            call_id,
                            name,
                            title,
                            kind,
                            status,
                            raw_input,
                            output,
                            diffs: convert_diffs_from_dto(diffs),
                            images: Vec::new(),
                        },
                    });
                }
                ServerSessionEvent::ToolCallUpdate {
                    call_id,
                    name,
                    title,
                    kind,
                    status,
                    raw_input,
                    output,
                    diffs,
                } => {
                    let _ = tx_pump.send(AcpEvent::Update {
                        session_id: sid_owned.clone(),
                        update: SessionUpdate::ToolCallUpdate {
                            call_id,
                            name,
                            title,
                            kind,
                            status,
                            raw_input,
                            output,
                            diffs: convert_diffs_from_dto(diffs),
                            images: Vec::new(),
                        },
                    });
                }
                ServerSessionEvent::ToolCallOutputDelta { call_id, chunk } => {
                    let _ = tx_pump.send(AcpEvent::Update {
                        session_id: sid_owned.clone(),
                        update: SessionUpdate::ToolCallOutputDelta { call_id, chunk },
                    });
                }
                ServerSessionEvent::ToolCallArgumentDelta { call_id, chunk } => {
                    let _ = tx_pump.send(AcpEvent::Update {
                        session_id: sid_owned.clone(),
                        update: SessionUpdate::ToolCallArgumentDelta { call_id, chunk },
                    });
                }
                ServerSessionEvent::TurnMetrics { metrics } => {
                    let _ = tx_pump.send(AcpEvent::Update {
                        session_id: sid_owned.clone(),
                        update: SessionUpdate::TurnMetrics(TurnMetrics {
                            finished_at_ms: metrics.finished_at_ms,
                            elapsed_ms: metrics.elapsed_ms,
                            ttft_ms: metrics.ttft_ms,
                            tokens_per_second: metrics.tokens_per_second,
                            output_tokens: metrics.output_tokens,
                            context_tokens: metrics.context_tokens,
                            cache_hit_percent: metrics.cache_hit_percent,
                            model_label: metrics.model_label,
                            stop_reason: metrics.stop_reason,
                        }),
                    });
                }
                ServerSessionEvent::Plan { items } => {
                    let plan = items
                        .into_iter()
                        .map(|i| PlanItem {
                            content: i.content,
                            status: i.status,
                        })
                        .collect();
                    let _ = tx_pump.send(AcpEvent::Update {
                        session_id: sid_owned.clone(),
                        update: SessionUpdate::Plan(plan),
                    });
                }
                ServerSessionEvent::SessionTitle { title } => {
                    let _ = tx_pump.send(AcpEvent::Update {
                        session_id: sid_owned.clone(),
                        update: SessionUpdate::SessionTitle(title),
                    });
                }
                ServerSessionEvent::Usage { used, size } => {
                    let _ = tx_pump.send(AcpEvent::Update {
                        session_id: sid_owned.clone(),
                        update: SessionUpdate::Usage { used, size },
                    });
                }
                ServerSessionEvent::ConfigOptions { options } => {
                    let opts = convert_config_options_from_dto(options);
                    let _ = tx_pump.send(AcpEvent::ConfigUpdated(opts));
                }
                ServerSessionEvent::CurrentMode { mode } => {
                    let _ = tx_pump.send(AcpEvent::Update {
                        session_id: sid_owned.clone(),
                        update: SessionUpdate::CurrentMode(mode),
                    });
                }
                ServerSessionEvent::PermissionRequested { request } => {
                    let key = rpc_id_key(&request.rpc_id);
                    if let Ok(mut idx) = req_idx.lock() {
                        idx.insert(key, (sid_owned.clone(), request.request_id.clone()));
                    }
                    let _ = tx_pump.send(AcpEvent::PermissionRequested(
                        convert_permission_from_dto(request),
                    ));
                }
                ServerSessionEvent::ElicitationRequested { request } => {
                    let key = rpc_id_key(&request.rpc_id);
                    if let Ok(mut idx) = req_idx.lock() {
                        idx.insert(key, (sid_owned.clone(), request.request_id.clone()));
                    }
                    let _ = tx_pump.send(AcpEvent::ElicitationRequested(
                        convert_elicitation_from_dto(request),
                    ));
                }
                ServerSessionEvent::PromptFinished {
                    prompt_id,
                    stop_reason,
                    usage,
                } => {
                    let eff_pid = pids_pump
                        .lock()
                        .ok()
                        .and_then(|mut q| q.pop_front())
                        .unwrap_or(prompt_id);
                    let _ = tx_pump.send(AcpEvent::PromptFinished {
                        prompt_id: eff_pid,
                        stop_reason,
                        usage: usage.map(convert_usage_from_dto),
                    });
                }
                ServerSessionEvent::PromptRejected { prompt_id, message } => {
                    let eff_pid = pids_pump
                        .lock()
                        .ok()
                        .and_then(|mut q| q.pop_front())
                        .unwrap_or(prompt_id);
                    let _ = tx_pump.send(AcpEvent::PromptRejected {
                        prompt_id: eff_pid,
                        message,
                    });
                }
                ServerSessionEvent::Error { message } => {
                    let _ = tx_pump.send(AcpEvent::Error(message));
                }
                ServerSessionEvent::PermissionResolved { request_id }
                | ServerSessionEvent::ElicitationResolved { request_id } => {
                    if let Ok(mut idx) = req_idx.lock() {
                        idx.retain(|_, (_, rid)| rid != &request_id);
                    }
                }
                ServerSessionEvent::Pong { .. } => {}
            }
        }
        // 3. 【原生客户端】【断线收尾】旧守护进程超限断开时结算本机在途请求，避免一直等待
        if let Ok(mut ids) = pids_pump.lock() {
            for prompt_id in ids.drain(..) {
                let _ = tx_pump.send(AcpEvent::PromptRejected {
                    prompt_id,
                    message:
                        "与守护进程的连接已断开，未收到执行结果。请检查守护进程版本并重新连接。"
                            .into(),
                });
            }
        }
        if !ready_emitted {
            let _ = tx_pump.send(AcpEvent::Error(format!(
                "常驻会话 `{sid_owned}` 流提前断开"
            )));
        }
    });

    sessions.insert(
        session_id.to_owned(),
        AttachedSession {
            ws_cmd_tx,
            local_echoes,
            local_prompt_ids,
            pump_task,
        },
    );
}

/// 将服务端首次下发的完整 `SessionSnapshotDto` 还原为标准 `AcpEvent` 回放序列。
fn emit_snapshot_as_acp(
    session_id: &str,
    snapshot: SessionSnapshotDto,
    is_load: bool,
    request_index: &RequestIndex,
    tx: &mpsc::UnboundedSender<AcpEvent>,
) {
    // 1. 回放历史时间线条目（用户、思考、工具卡片、助手正文、待办）
    for item in snapshot.timeline {
        let update = match item {
            TimelineItemDto::User {
                text,
                image_labels,
                sent_at_ms,
                ..
            } => SessionUpdate::UserMessageChunk {
                sent_at_ms,
                text,
                images: image_labels
                    .into_iter()
                    .map(|label| ToolImage {
                        path: Some(label),
                        mime_type: None,
                        base64_data: None,
                    })
                    .collect(),
            },
            TimelineItemDto::Thought { text, .. } => SessionUpdate::AgentThoughtChunk(text),
            TimelineItemDto::Tool {
                call_id,
                name,
                title,
                tool_kind,
                status,
                raw_input,
                output,
                diffs,
                ..
            } => SessionUpdate::ToolCall {
                call_id,
                name,
                title,
                kind: tool_kind,
                status,
                raw_input,
                output: (!output.is_empty()).then_some(output),
                diffs: convert_diffs_from_dto(diffs),
                images: Vec::new(),
            },
            TimelineItemDto::Assistant { text, metrics, .. } => {
                let _ = tx.send(AcpEvent::Update {
                    session_id: session_id.to_owned(),
                    update: SessionUpdate::AgentMessageChunk(text),
                });
                if let Some(metrics) = metrics {
                    let _ = tx.send(AcpEvent::Update {
                        session_id: session_id.to_owned(),
                        update: SessionUpdate::TurnMetrics(TurnMetrics {
                            finished_at_ms: metrics.finished_at_ms,
                            elapsed_ms: metrics.elapsed_ms,
                            ttft_ms: metrics.ttft_ms,
                            tokens_per_second: metrics.tokens_per_second,
                            output_tokens: metrics.output_tokens,
                            context_tokens: metrics.context_tokens,
                            cache_hit_percent: metrics.cache_hit_percent,
                            model_label: metrics.model_label,
                            stop_reason: metrics.stop_reason,
                        }),
                    });
                }
                continue;
            }
            TimelineItemDto::Plan { items, .. } => SessionUpdate::Plan(
                items
                    .into_iter()
                    .map(|i| PlanItem {
                        content: i.content,
                        status: i.status,
                    })
                    .collect(),
            ),
            TimelineItemDto::Notice { text, .. } => {
                if text.trim().is_empty() {
                    continue;
                }
                SessionUpdate::AgentMessageChunk(format!("\n> {text}\n"))
            }
        };
        let _ = tx.send(AcpEvent::Update {
            session_id: session_id.to_owned(),
            update,
        });
    }

    // 2. 同步标题与上下文窗口占用
    if !snapshot.title.trim().is_empty() {
        let _ = tx.send(AcpEvent::Update {
            session_id: session_id.to_owned(),
            update: SessionUpdate::SessionTitle(snapshot.title),
        });
    }
    if snapshot.context_window > 0 {
        let _ = tx.send(AcpEvent::Update {
            session_id: session_id.to_owned(),
            update: SessionUpdate::Usage {
                used: snapshot.context_used,
                size: snapshot.context_window,
            },
        });
    }

    // 3. 推送 SessionReady 完成历史收口，并重放挂起的人工审批/提问卡片
    let _ = tx.send(AcpEvent::SessionReady {
        session_id: session_id.to_owned(),
        config_options: convert_config_options_from_dto(snapshot.config_options),
        modes: default_daemon_modes(),
        current_mode: snapshot.current_mode,
        current_model_name: snapshot.current_model,
        tier: None,
        is_load,
    });

    for req in snapshot.pending_permissions {
        let key = rpc_id_key(&req.rpc_id);
        if let Ok(mut idx) = request_index.lock() {
            idx.insert(key, (session_id.to_owned(), req.request_id.clone()));
        }
        let _ = tx.send(AcpEvent::PermissionRequested(convert_permission_from_dto(
            req,
        )));
    }
    for req in snapshot.pending_elicitations {
        let key = rpc_id_key(&req.rpc_id);
        if let Ok(mut idx) = request_index.lock() {
            idx.insert(key, (session_id.to_owned(), req.request_id.clone()));
        }
        let _ = tx.send(AcpEvent::ElicitationRequested(
            convert_elicitation_from_dto(req),
        ));
    }
}

impl AttachedSession {
    /// 【原生客户端】【图片上传】校验指令 command 并登记 prompt_id，超限或断连时返回原因
    fn send_prompt(&self, prompt_id: u64, command: ClientSessionCommand) -> Result<(), String> {
        let ClientSessionCommand::Prompt { text, images, .. } = &command else {
            return Err("无效的消息类型".into());
        };
        // 1. 给序号与封套预留空间，大消息按实际 JSON 字节数检查
        let limit = crate::protocol::stream::LOCAL_PROMPT_BYTES - 64;
        let bytes = images.iter().fold(text.len(), |n, image| {
            n.saturating_add(image.base64_data.len())
                .saturating_add(image.mime_type.len())
                .saturating_add(64)
        });
        if bytes > limit
            || (bytes > limit / 6
                && serde_json::to_vec(&command)
                    .map_err(|e| e.to_string())?
                    .len()
                    > limit)
        {
            return Err("图文消息编码后超过 32 MiB，请压缩图片或分次发送。".into());
        }
        // 2. 持锁登记回显和回合标识，发送失败时同时回退
        let mut ids = self.local_prompt_ids.lock().map_err(|_| "会话状态不可用")?;
        let mut echoes = self.local_echoes.lock().map_err(|_| "会话状态不可用")?;
        echoes.push_back(text.trim().to_owned());
        ids.push_back(prompt_id);
        if self.ws_cmd_tx.send(command).is_err() {
            echoes.pop_back();
            ids.pop_back();
            return Err("守护进程已断开，请重新连接。".into());
        }
        Ok(())
    }
}
