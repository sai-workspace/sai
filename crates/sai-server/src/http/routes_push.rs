//! 【远程网关】【免 FCM 长轮询推送路由】供 Android `DutyService` 前台保活服务登记通道、注销与 25 秒挂起拉取。

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::protocol::dto::{PullPushRequest, RegisterPushRequest};

use super::{ServerAppState, authenticate_business_request, json_error};

/// 登记当前已认证设备的免 FCM 桌面长轮询推送通道（`PUT /api/v1/mobile-push`）。
pub async fn register_push(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Json(body): Json<RegisterPushRequest>,
) -> Response {
    let caller = match authenticate_business_request(&state, &headers) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if body.provider.trim() != "desktop_pull" {
        return json_error(StatusCode::BAD_REQUEST, "仅支持 desktop_pull 推送通道");
    }
    let name = body
        .device_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(caller.device_name);
    state.push.register(&caller.device_id, name);
    Json(json!({ "ok": true, "provider": "desktop_pull" })).into_response()
}

/// 注销当前设备的免 FCM 推送订阅（`DELETE /api/v1/mobile-push`）。
pub async fn unregister_push(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
) -> Response {
    let caller = match authenticate_business_request(&state, &headers) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    state.push.unregister(&caller.device_id);
    Json(json!({ "ok": true })).into_response()
}

/// 挂起拉取未确认通知（最多 25 秒，支持 `ack` 去重，`POST /api/v1/mobile-push/pull`）。
pub async fn pull_push(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Json(body): Json<PullPushRequest>,
) -> Response {
    let caller = match authenticate_business_request(&state, &headers) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    // 自动补登防服务端重启后手机首次拉取返回 404
    if !state.push.is_registered(&caller.device_id) {
        state
            .push
            .register(&caller.device_id, caller.device_name.clone());
    }
    match state
        .push
        .pull(&caller.device_id, body.ack, body.wait_secs)
        .await
    {
        Some(res) => Json(res).into_response(),
        None => json_error(StatusCode::GONE, "推送通道已注销"),
    }
}
