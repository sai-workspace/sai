//! 【远程网关】【可续传 WebSocket 会话流路由】处理 `/ws/v1/sessions/{id}` 升级、
//! `stream / ack / epoch` 握手、漏帧补发、`cseq` 幂等命令执行与设备撤销实时强断。

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;

use crate::auth::now_ms;
use crate::protocol::stream::{
    ClientSessionCommand, ClientWireEnvelope, CommandAckFrame, ServerSessionEvent,
};
use crate::stream::resumable::CommandDedup;
use crate::stream::{
    AttachDecision, ResumeParams, STREAM_NOT_RESUMABLE_CLOSE_CODE, STREAM_SUPERSEDED_CLOSE_CODE,
};

use super::bot_chat_events::BotChatEvents;
use super::{ServerAppState, authenticate_business_request, json_error};

#[derive(Deserialize)]
pub struct WsQuery {
    chat: Option<bool>,
    stream: Option<String>,
    ack: Option<u64>,
    epoch: Option<String>,
}

/// 处理 WebSocket 会话流升级请求（`GET /ws/v1/sessions/{id}`）。
/// 原生客户端必须通过 `Authorization: Bearer ...` 鉴权，不接受 URL query 传 Token。
pub async fn ws_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    Query(query): Query<WsQuery>,
) -> Response {
    let caller = match authenticate_business_request(&state, &headers) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if !sai_core::paths::is_safe_session_id(&session_id) {
        return json_error(StatusCode::BAD_REQUEST, "会话标识格式无效");
    }

    // 目标会话必须已在 SessionHub 注册，HTTP/WebSocket 绝不创建或冷加载独立后端
    let chat = query.chat.unwrap_or(false);
    if state.hub.session_overview(&session_id).is_none() {
        let msg = if chat {
            "Bot 未启动"
        } else {
            "会话未在服务中登记"
        };
        return json_error(StatusCode::NOT_FOUND, msg);
    }

    let resume = ResumeParams::parse(query.stream.as_deref(), query.ack, query.epoch.as_deref());
    let device_id = caller.device_id;

    // 2. 【远程网关】【图片上传】仅本机控制连接接受大图，配对设备保持原有上限
    let limit = if caller.is_local_control {
        crate::protocol::stream::LOCAL_PROMPT_BYTES
    } else {
        1024 * 1024
    };
    ws.max_frame_size(limit)
        .max_message_size(limit)
        .on_upgrade(move |socket| {
            handle_session_socket(socket, state, device_id, session_id, resume, chat)
        })
}

async fn handle_session_socket(
    mut socket: WebSocket,
    state: Arc<ServerAppState>,
    device_id: String,
    session_id: String,
    resume: Option<ResumeParams>,
    chat: bool,
) {
    // 1. 订阅会话实时广播并同步快照
    let subscribe = || {
        if chat {
            state.hub.subscribe_bot_chat(&session_id)
        } else {
            state.hub.subscribe_session(&session_id)
        }
    };
    let Some((snapshot, mut event_rx)) = subscribe() else {
        let _ = socket.close().await;
        return;
    };

    // 2. 若客户端启用可续传流，执行附着/续传握手并发送 stream_attached
    let stream_binding: Option<(String, u64)> = if let Some(params) = &resume {
        // 【网页对话】【断线续传】聊天和工作视图使用独立的回放缓冲，避免重连时回放执行详情
        let stream_scope = if chat {
            format!("chat/{session_id}")
        } else {
            session_id.clone()
        };
        match state.streams.attach(&device_id, &stream_scope, params) {
            AttachDecision::Rejected { attached_frame } => {
                if let Ok(text) = serde_json::to_string(&attached_frame) {
                    let _ = socket.send(Message::Text(text.into())).await;
                }
                let _ = socket
                    .send(Message::Close(Some(CloseFrame {
                        code: STREAM_NOT_RESUMABLE_CLOSE_CODE,
                        reason: "Stream not resumable".into(),
                    })))
                    .await;
                return;
            }
            AttachDecision::Attached {
                stream_key,
                conn_id,
                attached_frame,
                replay_frames,
                is_resumed,
            } => {
                if let Ok(text) = serde_json::to_string(&attached_frame)
                    && socket.send(Message::Text(text.into())).await.is_err()
                {
                    state.streams.detach(&stream_key, conn_id);
                    return;
                }
                if is_resumed {
                    for frame in replay_frames {
                        if socket.send(Message::Text(frame.into())).await.is_err() {
                            state.streams.detach(&stream_key, conn_id);
                            return;
                        }
                    }
                }
                // 1. 【共享服务】【重连校正】无物理订阅时广播不会写入重放缓冲，必须使用刚订阅的快照补齐缺口
                {
                    if let Ok(raw) =
                        serde_json::to_string(&ServerSessionEvent::Snapshot { snapshot })
                        && let Some(numbered) =
                            state.streams.record_outbound(&stream_key, conn_id, &raw)
                        && socket.send(Message::Text(numbered.into())).await.is_err()
                    {
                        state.streams.detach(&stream_key, conn_id);
                        return;
                    }
                }
                Some((stream_key, conn_id))
            }
        }
    } else {
        // 非续传直连客户端：直接发送初始快照
        if let Ok(raw) = serde_json::to_string(&ServerSessionEvent::Snapshot { snapshot })
            && socket.send(Message::Text(raw.into())).await.is_err()
        {
            return;
        }
        None
    };

    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut chat_events = BotChatEvents::default();
    let mut revoke_tick = tokio::time::interval(Duration::from_secs(5));
    revoke_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // 3. 双向事件泵：向下转发广播事件（带 seq），向上接收客户端指令（带 cseq 幂等去重）
    loop {
        tokio::select! {
            _ = revoke_tick.tick() => {
                if !state.auth.is_device_active(&device_id) {
                    if let Some((key, _)) = &stream_binding {
                        state.streams.terminate_device(&device_id);
                        let _ = key;
                    }
                    let _ = ws_tx
                        .send(Message::Close(Some(CloseFrame {
                            code: 1008,
                            reason: "Remote access revoked".into(),
                        })))
                        .await;
                    return;
                }
                if let Some((key, cid)) = &stream_binding
                    && !state.streams.is_current_connection(key, *cid)
                {
                    let _ = ws_tx
                        .send(Message::Close(Some(CloseFrame {
                            code: STREAM_SUPERSEDED_CLOSE_CODE,
                            reason: "Stream superseded".into(),
                        })))
                        .await;
                    return;
                }
            }
            ev_res = event_rx.recv() => {
                match ev_res {
                    Ok(event) => {
                        let raw = if chat {
                            chat_events.encode(&event)
                        } else {
                            serde_json::to_string(&event).ok()
                        };
                        let Some(raw) = raw else { continue; };
                        let outbound = match &stream_binding {
                            Some((key, cid)) => match state.streams.record_outbound(key, *cid, &raw) {
                                Some(numbered) => numbered,
                                None => break,
                            },
                            None => raw,
                        };
                        if ws_tx.send(Message::Text(outbound.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // 广播过载时主动补发一次完整快照，保证前端视图不缺状态
                        if let Some((snap, latest)) = subscribe()
                            && let Ok(raw) = serde_json::to_string(&ServerSessionEvent::Snapshot { snapshot: snap })
                        {
                            event_rx = latest;
                            chat_events = BotChatEvents::default();
                            let outbound = match &stream_binding {
                                Some((key, cid)) => match state.streams.record_outbound(key, *cid, &raw) {
                                    Some(numbered) => numbered,
                                    None => break,
                                },
                                None => raw,
                            };
                            if ws_tx.send(Message::Text(outbound.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            inbound = ws_rx.next() => {
                match inbound {
                    Some(Ok(Message::Text(text))) => {
                        if !state.auth.is_device_active(&device_id) {
                            break;
                        }
                        if !state.auth.allow_rate(&format!("ws:{device_id}"), 600) {
                            let _ = ws_tx.send(Message::Close(Some(CloseFrame {
                                code: 1008,
                                reason: "Remote rate limit".into(),
                            }))).await;
                            break;
                        }
                        if !handle_client_text(
                            &text,
                            &state,
                            &session_id,
                            chat.then_some(device_id.as_str()),
                            stream_binding.as_ref(),
                            &mut ws_tx,
                        ).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = ws_tx.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }

    // 4. 物理连接断开时将逻辑流切入 3 分钟分离缓冲态，等待手机切网后无缝续传
    if let Some((key, cid)) = stream_binding {
        state.streams.detach(&key, cid);
    }
}

#[derive(Deserialize)]
struct IncomingFrame {
    client_message_id: Option<String>,
    #[serde(flatten)]
    envelope: ClientWireEnvelope,
}

/// 【远程网关】【处理指令】接收消息文本、设备和流绑定信息，返回是否保持连接。
async fn handle_client_text(
    text: &str,
    state: &ServerAppState,
    session_id: &str,
    chat_device: Option<&str>,
    stream_binding: Option<&(String, u64)>,
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
) -> bool {
    let Ok(IncomingFrame {
        client_message_id,
        envelope,
    }) = serde_json::from_str(text)
    else {
        return true;
    };

    // 1. 心跳与帧确认帧直接处理，不计入业务命令序列
    match &envelope.command {
        ClientSessionCommand::Ping { ack } => {
            if let (Some(ack_seq), Some((key, _))) = (*ack, stream_binding) {
                state.streams.acknowledge_frames(key, ack_seq);
            }
            if let Ok(pong) = serde_json::to_string(&ServerSessionEvent::Pong {
                server_time: now_ms(),
            }) {
                return ws_tx.send(Message::Text(pong.into())).await.is_ok();
            }
            return true;
        }
        ClientSessionCommand::Ack { ack } => {
            if let Some((key, _)) = stream_binding {
                state.streams.acknowledge_frames(key, *ack);
            }
            return true;
        }
        _ => {}
    }

    // 2. 业务命令按 (stream, cseq) 幂等去重
    if let Some((key, cid)) = stream_binding {
        let Some(cseq) = envelope.cseq else {
            return false;
        };
        match state.streams.check_and_mark_command(key, *cid, cseq) {
            CommandDedup::Duplicate => {
                let ack = CommandAckFrame {
                    frame_type: "command_ack".to_owned(),
                    cseq,
                    ok: false,
                    error: Some("指令已去重，原受理结果未知，请核对会话状态".into()),
                };
                if let Ok(s) = serde_json::to_string(&ack) {
                    return ws_tx.send(Message::Text(s.into())).await.is_ok();
                }
                return true;
            }
            CommandDedup::MissingStream => return false,
            CommandDedup::Execute => {}
        }
    }

    let exec_res = if let Some(device) = chat_device {
        // 【网页对话】【发送确认】同设备重连后允许人工重试，临时离线的 Bot 不回落至普通后端
        state
            .hub
            .dispatch_chat(session_id, device, client_message_id, envelope.command)
    } else {
        state.hub.dispatch_command(session_id, envelope.command)
    };
    if let Some(cseq) = envelope.cseq {
        let ack = CommandAckFrame {
            frame_type: "command_ack".to_owned(),
            cseq,
            ok: exec_res.is_ok(),
            error: exec_res.err().map(|e| e.to_string()),
        };
        if let Ok(s) = serde_json::to_string(&ack) {
            return ws_tx.send(Message::Text(s.into())).await.is_ok();
        }
    }
    true
}
