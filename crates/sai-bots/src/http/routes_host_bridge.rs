//! 【远程网关】【多宿主控制面 WebSocket 桥】仅绑定本机回环控制端口（`/api/v1/control/host-bridge`），
//! 鉴权通过后接纳来自 `Winc` 与 `sai-tui` 的实时会话镜像（含 `builtin` / `agy` / `codex` / `claude`），
//! 并将 Bot 协调器或移动端发出的控制指令实时回传对应宿主。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;

use sai_core::acp::{
    AcpEvent, ElicitationField, ElicitationFieldKind, ElicitationRequest, PermissionOption,
    PermissionRequest, SessionUpdate,
};

use crate::hub::bridge::HostBridgeCommand;
use crate::protocol::host_bridge::{HostBridgeDownstream, HostBridgeUpstream};
use crate::protocol::stream::{
    ClientImagePayload, ElicitationFieldDto, ElicitationFieldKindDto, ElicitationRequestDto,
    PermissionRequestDto,
};

use super::{ServerAppState, json_error};

static NEXT_HOST_SEQ: AtomicU64 = AtomicU64::new(1);

/// 处理外部宿主建立本机控制面 WebSocket 双向桥接的升级请求（`GET /api/v1/control/host-bridge`）。
///
/// 参数:
/// - `state`: 共享服务上下文
/// - `headers`: HTTP 请求头（校验 `X-SAI-Control-Token` 或 `Authorization: Bearer`）
/// - `ws`: Axum WebSocket 升级器
///
/// 返回:
/// - 鉴权通过返回 101 升级响应，否则返回 403
pub async fn host_bridge_ws(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let ctl = headers
        .get("x-sai-control-token")
        .and_then(|v| v.to_str().ok());
    if !state.auth.verify_local_control(auth, ctl) {
        return json_error(StatusCode::FORBIDDEN, "需要本机桌面控制凭据");
    }

    ws.on_upgrade(move |socket| drive_host_bridge_socket(state, socket))
}

async fn drive_host_bridge_socket(state: Arc<ServerAppState>, socket: WebSocket) {
    let seq = NEXT_HOST_SEQ.fetch_add(1, Ordering::Relaxed);
    let host_id = format!("host-{seq}");
    let mut host_kind = "desktop".to_owned();

    // 1. 注册本宿主下行指令通道至 SessionHub
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<HostBridgeCommand>();
    state.hub.register_host_sink(host_id.clone(), cmd_tx);

    let (mut ws_tx, mut ws_rx) = socket.split();

    // 2. 并发驱动上行会话事件写入与下行 Bot/移动端控制指令转发
    loop {
        tokio::select! {
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };
                let frame = host_command_to_downstream(cmd);
                let Ok(text) = serde_json::to_string(&frame) else {
                    continue;
                };
                if ws_tx.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            maybe_msg = ws_rx.next() => {
                match maybe_msg {
                    Some(Ok(Message::Text(raw))) => {
                        if let Ok(upstream) = serde_json::from_str::<HostBridgeUpstream>(&raw) {
                            apply_upstream_frame(&state, &host_id, &mut host_kind, upstream);
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = ws_tx.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }

    // 3. 宿主断连后自动清理其镜像会话并释放可能残留的已纳管 Worker
    let removed = state.hub.unregister_host_sink(&host_id);
    if !removed.is_empty() {
        state
            .bot_supervisor
            .worker_bridge()
            .release_disconnected_sessions(&removed);
    }
}

fn apply_upstream_frame(
    state: &ServerAppState,
    host_id: &str,
    host_kind: &mut String,
    frame: HostBridgeUpstream,
) {
    match frame {
        HostBridgeUpstream::Hello { host_kind: kind } => {
            let trimmed = kind.trim();
            if !trimmed.is_empty() {
                *host_kind = trimmed.to_owned();
            }
        }
        HostBridgeUpstream::SessionSync {
            session_id,
            backend,
            cwd,
            title,
            running,
            model,
            mode,
        } => {
            state.hub.upsert_host_session(
                host_id,
                host_kind,
                &session_id,
                &backend,
                &cwd,
                &title,
                running,
                model,
                mode,
            );
        }
        HostBridgeUpstream::UserPrompt {
            session_id,
            backend,
            cwd,
            text,
            image_labels,
        } => {
            state.hub.ingest_host_user_prompt(
                host_id,
                host_kind,
                &session_id,
                &backend,
                &cwd,
                text,
                image_labels,
            );
        }
        HostBridgeUpstream::AgentChunk { session_id, text } => {
            state.hub.ingest_host_event(
                host_id,
                host_kind,
                &session_id,
                "",
                "",
                &AcpEvent::Update {
                    session_id: session_id.clone(),
                    update: SessionUpdate::AgentMessageChunk(text),
                },
            );
        }
        HostBridgeUpstream::ThoughtChunk { session_id, text } => {
            state.hub.ingest_host_event(
                host_id,
                host_kind,
                &session_id,
                "",
                "",
                &AcpEvent::Update {
                    session_id: session_id.clone(),
                    update: SessionUpdate::AgentThoughtChunk(text),
                },
            );
        }
        HostBridgeUpstream::ContextCompacted { session_id } => {
            state.hub.ingest_host_event(
                host_id,
                host_kind,
                &session_id,
                "",
                "",
                &AcpEvent::Update {
                    session_id: session_id.clone(),
                    update: SessionUpdate::ContextCompacted,
                },
            );
        }
        HostBridgeUpstream::TitleUpdated { session_id, title } => {
            state.hub.ingest_host_event(
                host_id,
                host_kind,
                &session_id,
                "",
                "",
                &AcpEvent::Update {
                    session_id: session_id.clone(),
                    update: SessionUpdate::SessionTitle(title),
                },
            );
        }
        HostBridgeUpstream::PermissionRequested {
            session_id,
            backend,
            cwd,
            request,
        } => {
            let perm = dto_to_permission(request);
            state.hub.ingest_host_event(
                host_id,
                host_kind,
                &session_id,
                &backend,
                &cwd,
                &AcpEvent::PermissionRequested(perm),
            );
        }
        HostBridgeUpstream::ElicitationRequested {
            session_id,
            backend,
            cwd,
            request,
        } => {
            let elic = dto_to_elicitation(request);
            state.hub.ingest_host_event(
                host_id,
                host_kind,
                &session_id,
                &backend,
                &cwd,
                &AcpEvent::ElicitationRequested(elic),
            );
        }
        HostBridgeUpstream::PromptFinished {
            session_id,
            stop_reason,
        } => {
            state.hub.ingest_host_event(
                host_id,
                host_kind,
                &session_id,
                "",
                "",
                &AcpEvent::PromptFinished {
                    prompt_id: 0,
                    stop_reason,
                    usage: None,
                },
            );
        }
        HostBridgeUpstream::Error {
            session_id,
            message,
        } => {
            state.hub.ingest_host_event(
                host_id,
                host_kind,
                &session_id,
                "",
                "",
                &AcpEvent::Error(message),
            );
        }
        HostBridgeUpstream::SessionClosed { session_id } => {
            if state.hub.unregister_host_session(host_id, &session_id) {
                state
                    .bot_supervisor
                    .worker_bridge()
                    .release_disconnected_sessions(&[session_id]);
            }
        }
    }
}

fn host_command_to_downstream(cmd: HostBridgeCommand) -> HostBridgeDownstream {
    match cmd {
        HostBridgeCommand::Prompt {
            session_id,
            backend,
            text,
            images,
            steer,
        } => HostBridgeDownstream::Prompt {
            session_id,
            backend,
            text,
            images: images
                .into_iter()
                .map(|img| ClientImagePayload {
                    mime_type: img.mime_type,
                    base64_data: img.base64_data,
                })
                .collect(),
            steer,
        },
        HostBridgeCommand::Cancel {
            session_id,
            backend,
        } => HostBridgeDownstream::Cancel {
            session_id,
            backend,
        },
        HostBridgeCommand::AnswerPermission {
            session_id,
            backend,
            rpc_id,
            option_id,
        } => HostBridgeDownstream::AnswerPermission {
            session_id,
            backend,
            rpc_id,
            option_id,
        },
        HostBridgeCommand::AnswerElicitation {
            session_id,
            backend,
            rpc_id,
            action,
            content,
        } => HostBridgeDownstream::AnswerElicitation {
            session_id,
            backend,
            rpc_id,
            action,
            content,
        },
        HostBridgeCommand::SetConfigOption {
            session_id,
            backend,
            config_id,
            value,
        } => HostBridgeDownstream::SetConfigOption {
            session_id,
            backend,
            config_id,
            value,
        },
        HostBridgeCommand::SetMode {
            session_id,
            backend,
            mode_id,
        } => HostBridgeDownstream::SetMode {
            session_id,
            backend,
            mode_id,
        },
    }
}

fn dto_to_permission(dto: PermissionRequestDto) -> PermissionRequest {
    PermissionRequest {
        rpc_id: dto.rpc_id,
        session_id: dto.session_id,
        tool_call_id: dto.tool_call_id,
        title: dto.title,
        kind: dto.kind,
        raw_input: dto.raw_input,
        options: dto
            .options
            .into_iter()
            .map(|o| PermissionOption {
                option_id: o.option_id,
                name: o.name,
                kind: o.kind,
            })
            .collect(),
        audit_escalation: None,
    }
}

fn dto_to_elicitation(dto: ElicitationRequestDto) -> ElicitationRequest {
    ElicitationRequest {
        rpc_id: dto.rpc_id,
        session_id: dto.session_id,
        elicitation_id: dto.elicitation_id,
        mode: dto.mode,
        message: dto.message,
        url: dto.url,
        fields: dto
            .fields
            .into_iter()
            .map(dto_to_elicitation_field)
            .collect(),
    }
}

fn dto_to_elicitation_field(f: ElicitationFieldDto) -> ElicitationField {
    let kind = match f.kind {
        ElicitationFieldKindDto::SingleSelect { options } => ElicitationFieldKind::SingleSelect(
            options
                .into_iter()
                .map(|o| sai_core::acp::ElicitationOption {
                    value: o.value,
                    label: o.label,
                    description: o.description,
                })
                .collect(),
        ),
        ElicitationFieldKindDto::MultiSelect {
            options,
            min_items,
            max_items,
        } => ElicitationFieldKind::MultiSelect {
            options: options
                .into_iter()
                .map(|o| sai_core::acp::ElicitationOption {
                    value: o.value,
                    label: o.label,
                    description: o.description,
                })
                .collect(),
            min_items,
            max_items,
        },
        ElicitationFieldKindDto::Boolean { default } => ElicitationFieldKind::Boolean { default },
        ElicitationFieldKindDto::Number { integer, default } => {
            ElicitationFieldKind::Number { integer, default }
        }
        ElicitationFieldKindDto::Text { default } => ElicitationFieldKind::Text { default },
    };
    ElicitationField {
        key: f.key,
        title: f.title,
        description: f.description,
        required: f.required,
        kind,
        other_key: f.other_key,
        other_title: f.other_title,
    }
}
