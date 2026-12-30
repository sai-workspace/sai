//! 【本机 Bot 服务】【健康探针与浏览器会话状态】仅暴露最小公开探针与会话检查。

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};

use crate::protocol::PROTOCOL_VERSION;
use crate::protocol::auth::SessionAuthStatus;
use crate::protocol::dto::HealthResponse;

use super::{ServerAppState, check_cross_site_guard};

/// 公开健康探针（GET /health），用于 AttachClient 校验锁文件实例归属。
pub async fn health(State(state): State<Arc<ServerAppState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_owned(),
        gateway_id: state.auth.gateway_id().to_owned(),
        protocol_version: PROTOCOL_VERSION,
    })
}

/// 查询当前浏览器 Cookie 或本机凭据是否有效（GET /api/v1/public-access/session）。
pub async fn session_status(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
) -> Response {
    if let Some(err) = check_cross_site_guard(&state, &headers) {
        return err;
    }
    let auth_hdr = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let cookie_hdr = headers.get(header::COOKIE).and_then(|v| v.to_str().ok());
    let status = match state.auth.authenticate(auth_hdr, cookie_hdr, false) {
        Some(caller) => SessionAuthStatus {
            authenticated: true,
            device_id: Some(caller.device_id),
            device_name: Some(caller.device_name),
            expires_at: Some(caller.expires_at),
        },
        None => SessionAuthStatus {
            authenticated: false,
            device_id: None,
            device_name: None,
            expires_at: None,
        },
    };
    Json(status).into_response()
}
