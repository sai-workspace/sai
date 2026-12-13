//! 【微信接入】【网关面板】只传递扫码展示数据与连接偏好，账号凭证始终由本机微信宿主管理。

use super::{ServerAppState, authenticate_business_request, json_error};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Login {},
    Cancel {},
    Verify {
        code: String,
    },
    Configure {
        enabled: bool,
        bot_id: Option<String>,
    },
}

#[derive(Serialize, Default)]
pub struct Status {
    pub available: bool,
    pub enabled: bool,
    pub bot_id: Option<String>,
    pub account: Option<String>,
    pub connection: &'static str,
    pub login: Option<&'static str>,
    pub qr: Option<Vec<bool>>,
}

/// 【微信接入】【宿主接口】接收配对设备标识与可选操作，返回脱敏快照或可展示的失败原因。
pub type Controller = dyn Fn(&str, Option<Command>) -> Result<Status, &'static str> + Send + Sync;

/// 【微信接入】【查询状态】传入网关和配对请求头，返回本设备可见的登录进度。
pub async fn status(State(state): State<Arc<ServerAppState>>, headers: HeaderMap) -> Response {
    handle(state, headers, None).await
}

/// 【微信接入】【提交设置】传入网关、请求头和命令，返回操作后的最新快照。
pub async fn update(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Json(cmd): Json<Command>,
) -> Response {
    handle(state, headers, Some(cmd)).await
}

/// 【微信接入】【处理请求】接收服务上下文、请求头和动作，验证设备后通过宿主操作本机微信。
async fn handle(state: Arc<ServerAppState>, headers: HeaderMap, cmd: Option<Command>) -> Response {
    let device = match authenticate_business_request(&state, &headers) {
        Ok(caller) => caller.device_id,
        Err(resp) => return resp,
    };
    let Some(controller) = state.wechat.get().cloned() else {
        return if cmd.is_none() {
            Json(Status::default()).into_response()
        } else {
            json_error(StatusCode::SERVICE_UNAVAILABLE, "当前网关未启用微信接入")
        };
    };
    let mut response = match tokio::task::spawn_blocking(move || controller(&device, cmd)).await {
        Ok(Ok(status)) => Json(status).into_response(),
        Ok(Err(reason)) => json_error(StatusCode::BAD_REQUEST, reason),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "微信服务暂时不可用"),
    };
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    response
}
