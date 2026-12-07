//! 【远程网关】【配对与公开探针路由】实现 `/health`、`/api/v1/public-access/{session,pair,claim,locator}`。

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::auth::pairing::PairingError;
use crate::protocol::auth::{
    LanLocatorInfo, PairClaimRequest, PairSubmitRequest, SessionAuthStatus,
};
use crate::protocol::dto::HealthResponse;
use crate::protocol::{BROWSER_SESSION_COOKIE, DEVICE_SESSION_TTL_MS, PROTOCOL_VERSION};
use crate::tunnel::lan::enumerate_private_ipv4;

use super::{ServerAppState, authenticate_business_request, check_cross_site_guard, json_error};

/// 公开健康探针（`GET /health`），用于验证公网隧道指向当前网关实例。
pub async fn health(State(state): State<Arc<ServerAppState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_owned(),
        gateway_id: state.auth.gateway_id().to_owned(),
        protocol_version: PROTOCOL_VERSION,
    })
}

/// 查询当前凭据是否有效（`GET /api/v1/public-access/session`）。
pub async fn session_status(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
) -> Response {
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

/// 移动端提交 5 分钟一次性 `#pair` 配对秘密串（`POST /api/v1/public-access/pair`）。
pub async fn submit_pair(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Json(payload): Json<PairSubmitRequest>,
) -> Response {
    if let Some(err) = check_cross_site_guard(&state, &headers) {
        return err;
    }
    if !state.auth.allow_rate("pairing-global", 180) || !state.auth.allow_rate("pair-attempts", 20)
    {
        return json_error(StatusCode::TOO_MANY_REQUESTS, "配对尝试过于频繁");
    }
    match state.auth.submit_pair(&payload) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_pairing_error(err),
    }
}

/// 移动端轮询桌面审批结果并换取 30 天设备凭据（`POST /api/v1/public-access/claim`）。
pub async fn claim_pair(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Json(payload): Json<PairClaimRequest>,
) -> Response {
    if let Some(err) = check_cross_site_guard(&state, &headers) {
        return err;
    }
    if !state.auth.allow_rate("pairing-global", 180) {
        return json_error(StatusCode::TOO_MANY_REQUESTS, "请求过于频繁");
    }
    match state.auth.claim_pair(&payload) {
        Ok(outcome) => {
            let mut resp = (StatusCode::OK, Json(outcome.response)).into_response();
            if let Some(cookie_token) = outcome.browser_cookie_token {
                let max_age = DEVICE_SESSION_TTL_MS / 1000;
                let cookie_val = format!(
                    "{BROWSER_SESSION_COOKIE}={cookie_token}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={max_age}"
                );
                if let Ok(hdr) = HeaderValue::from_str(&cookie_val) {
                    resp.headers_mut().insert(header::SET_COOKIE, hdr);
                }
            }
            resp
        }
        Err(err) => map_pairing_error(err),
    }
}

/// 返回本机局域网重定位端口与私网 IPv4 候选列表（需已认证设备，`GET /api/v1/public-access/locator`）。
pub async fn locator(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
) -> Response {
    let caller = match authenticate_business_request(&state, &headers) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if !state
        .auth
        .allow_rate(&format!("locator:{}", caller.device_id), 30)
    {
        return json_error(StatusCode::TOO_MANY_REQUESTS, "请求过于频繁");
    }
    let port = state
        .ports
        .lock()
        .expect("BoundPorts 锁中毒")
        .lan_locate_port;
    let addresses = if port.is_some() {
        enumerate_private_ipv4()
    } else {
        Vec::new()
    };
    Json(LanLocatorInfo { port, addresses }).into_response()
}

fn map_pairing_error(err: PairingError) -> Response {
    match err {
        PairingError::Unauthorized(msg) => json_error(StatusCode::UNAUTHORIZED, msg),
        PairingError::NotFound(msg) => json_error(StatusCode::NOT_FOUND, msg),
        PairingError::LimitReached(msg) => json_error(StatusCode::TOO_MANY_REQUESTS, msg),
    }
}
