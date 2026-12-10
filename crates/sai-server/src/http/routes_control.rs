//! 【远程网关】【本机控制面路由】仅在回环监听端口暴露并校验本机随机控制令牌，
//! 负责配对码签发、设备批准/拒绝/撤销以及 `cloudflared` 隧道启停。

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::auth::pairing::PairingError;
use crate::protocol::auth::DeviceIdActionRequest;
use crate::protocol::dto::TunnelStartRequest;

use super::{ServerAppState, json_error};

fn require_local_control(state: &ServerAppState, headers: &HeaderMap) -> Option<Response> {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let ctl = headers
        .get("x-sai-control-token")
        .and_then(|v| v.to_str().ok());
    if state.auth.verify_local_control(auth, ctl) {
        None
    } else {
        Some(json_error(StatusCode::FORBIDDEN, "需要本机桌面控制凭据"))
    }
}

/// 获取网关与隧道完整运行状态（`GET /api/v1/control/status`）。
pub async fn status(State(state): State<Arc<ServerAppState>>, headers: HeaderMap) -> Response {
    if let Some(err) = require_local_control(&state, &headers) {
        return err;
    }
    Json(state.status_snapshot()).into_response()
}

/// 签发 5 分钟一次性 `#pair` 配对码与扫码链接（`POST /api/v1/control/pairing`）。
pub async fn issue_pairing(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
) -> Response {
    if let Some(err) = require_local_control(&state, &headers) {
        return err;
    }
    let (primary, lan) = state.preferred_pair_origins();
    let issued = state.auth.issue_pairing_code(&primary, lan.as_deref());
    Json(issued).into_response()
}

/// 批准待审批配对设备（`POST /api/v1/control/approve`）。
pub async fn approve(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Json(body): Json<DeviceIdActionRequest>,
) -> Response {
    if let Some(err) = require_local_control(&state, &headers) {
        return err;
    }
    match state.auth.decide_pair(body.id.trim(), true) {
        Ok(()) => Json(state.status_snapshot()).into_response(),
        Err(PairingError::NotFound(msg)) => json_error(StatusCode::NOT_FOUND, msg),
        Err(_) => json_error(StatusCode::BAD_REQUEST, "批准操作失败"),
    }
}

/// 拒绝待审批配对设备（`POST /api/v1/control/reject`）。
pub async fn reject(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Json(body): Json<DeviceIdActionRequest>,
) -> Response {
    if let Some(err) = require_local_control(&state, &headers) {
        return err;
    }
    match state.auth.decide_pair(body.id.trim(), false) {
        Ok(()) => Json(state.status_snapshot()).into_response(),
        Err(PairingError::NotFound(msg)) => json_error(StatusCode::NOT_FOUND, msg),
        Err(_) => json_error(StatusCode::BAD_REQUEST, "拒绝操作失败"),
    }
}

/// 撤销指定已配对设备并立即断开其所有可续传流与推送队列（`POST /api/v1/control/revoke`）。
pub async fn revoke(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Json(body): Json<DeviceIdActionRequest>,
) -> Response {
    if let Some(err) = require_local_control(&state, &headers) {
        return err;
    }
    let target = body.id.trim();
    if let Err(err) = state.auth.revoke_device(target) {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("撤销设备失败: {err}"),
        );
    }
    state.streams.terminate_device(target);
    state.push.unregister(target);
    Json(state.status_snapshot()).into_response()
}

/// 启动 `cloudflared` Quick Tunnel 或固定命名隧道（`POST /api/v1/control/tunnel/start`）。
pub async fn start_tunnel(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Json(body): Json<TunnelStartRequest>,
) -> Response {
    if let Some(err) = require_local_control(&state, &headers) {
        return err;
    }
    let Some(port) = state.ports.lock().expect("BoundPorts 锁中毒").gateway_port else {
        return json_error(StatusCode::CONFLICT, "网关尚未启动监听");
    };
    match state
        .tunnel
        .start(port, body.mode, body.token, body.public_url)
        .await
    {
        Ok(()) => Json(state.status_snapshot()).into_response(),
        Err(err) => json_error(StatusCode::BAD_REQUEST, &err.to_string()),
    }
}

/// 停止 `cloudflared` 公网隧道（保留已配对设备，`POST /api/v1/control/tunnel/stop`）。
pub async fn stop_tunnel(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
) -> Response {
    if let Some(err) = require_local_control(&state, &headers) {
        return err;
    }
    state.tunnel.stop();
    state.auth.reset_pending_pairings();
    Json(state.status_snapshot()).into_response()
}

/// 占位控制接口。
pub async fn noop_ok(State(state): State<Arc<ServerAppState>>, headers: HeaderMap) -> Response {
    if let Some(err) = require_local_control(&state, &headers) {
        return err;
    }
    Json(serde_json::json!({ "ok": true })).into_response()
}
