//! 【本机登录】【一次性登录码兑换】用一次性 fragment 登录码换取同源 HttpOnly 浏览器会话 Cookie。

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use serde::Deserialize;

use crate::protocol::{DEVICE_SESSION_TTL_MS, LOCAL_SESSION_COOKIE_API, LOCAL_SESSION_COOKIE_WS};

use super::{ServerAppState, check_cross_site_guard, json_error};

#[derive(Deserialize)]
pub struct LocalExchangeRequest {
    #[serde(default, alias = "login", alias = "secret")]
    pub code: String,
}

/// 返回内置本机登录页，页面从 URL fragment 读取一次性登录码并兑换 Cookie。
pub async fn login_page() -> Html<&'static str> {
    Html(include_str!("login_page.html"))
}

/// 兑换一次性本机登录码，成功后设置 HttpOnly 仅同源 Cookie。
///
/// 参数:
/// - `state`: 共享服务上下文
/// - `headers`: HTTP 请求头，用于跨站防护
/// - `payload`: 含一次性登录码的请求体
///
/// 返回:
/// - 成功返回 JSON 并附带 Set-Cookie，失败返回 401/429
pub async fn local_exchange(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Json(payload): Json<LocalExchangeRequest>,
) -> Response {
    if let Some(err) = check_cross_site_guard(&state, &headers) {
        return err;
    }
    if !state.auth.allow_rate("local-login", 30) {
        return json_error(StatusCode::TOO_MANY_REQUESTS, "登录尝试过于频繁");
    }
    if !state.web_login.consume(&payload.code) {
        return json_error(StatusCode::UNAUTHORIZED, "登录码无效或已过期");
    }
    let (token, device_id) = match state.auth.issue_local_browser_session("Local Web") {
        Ok(pair) => pair,
        Err(err) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("签发本机会话失败: {err}"),
            );
        }
    };
    let max_age = DEVICE_SESSION_TTL_MS / 1000;
    // 1. 分别按 API 与 WS 路径签发同源 HttpOnly Cookie，避免 Path=/ 向本机其他端口宽泛泄露
    let api_cookie = format!(
        "{LOCAL_SESSION_COOKIE_API}={token}; Path=/api/v1; HttpOnly; SameSite=Strict; Max-Age={max_age}"
    );
    let ws_cookie = format!(
        "{LOCAL_SESSION_COOKIE_WS}={token}; Path=/ws/v1; HttpOnly; SameSite=Strict; Max-Age={max_age}"
    );
    let mut resp = Json(serde_json::json!({
        "authenticated": true,
        "deviceId": device_id,
        "deviceName": "Local Web",
    }))
    .into_response();
    for cookie in [api_cookie, ws_cookie] {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            resp.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    resp
}
