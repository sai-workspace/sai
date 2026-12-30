//! 【本机 Bot 服务】【本机控制面路由】仅监听回环控制端口并校验本机控制令牌。

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::protocol::auth::DeviceIdActionRequest;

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
        Some(json_error(StatusCode::FORBIDDEN, "需要本机控制凭据"))
    }
}

/// 获取服务运行状态（GET /api/v1/control/status）。
pub async fn status(State(state): State<Arc<ServerAppState>>, headers: HeaderMap) -> Response {
    if let Some(err) = require_local_control(&state, &headers) {
        return err;
    }
    Json(state.status_snapshot()).into_response()
}

/// 撤销指定已配对设备并断开其会话流（POST /api/v1/control/revoke）。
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
    Json(state.status_snapshot()).into_response()
}

/// 占用控制面占位接口。
pub async fn noop_ok(State(state): State<Arc<ServerAppState>>, headers: HeaderMap) -> Response {
    if let Some(err) = require_local_control(&state, &headers) {
        return err;
    }
    Json(serde_json::json!({ "ok": true })).into_response()
}
