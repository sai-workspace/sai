//! 【远程网关】【工作区、后端与会话 REST 路由】提供已配对移动端的会话列表、新建会话、冷同步历史与文件 Diff 清单。

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use super::{ServerAppState, authenticate_business_request, json_error};

#[derive(Deserialize)]
pub struct WorkspaceBrowseQuery {
    browse: Option<String>,
}

/// 获取已登记工作区与可选子目录浏览（`GET /api/v1/workspaces`）。
pub async fn list_workspaces(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Query(query): Query<WorkspaceBrowseQuery>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    match state.hub.list_workspaces(query.browse.as_deref()) {
        Ok(res) => Json(res).into_response(),
        Err(err) => json_error(StatusCode::FORBIDDEN, &err.to_string()),
    }
}

/// 获取本机可用 Agent 后端清单（`GET /api/v1/backends`）。
pub async fn list_backends(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    Json(serde_json::json!({ "backends": state.hub.list_backends() })).into_response()
}

/// 获取当前已登记的在线会话清单（`GET /api/v1/sessions`），不发布磁盘历史记录。
pub async fn list_sessions(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    Json(serde_json::json!({ "sessions": state.hub.list_sessions() })).into_response()
}

/// 获取已注册会话的完整时间线与待审批快照（GET /api/v1/sessions/{id}/history）。
pub async fn session_history(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    match state.hub.session_snapshot(&session_id) {
        Some(snap) => Json(snap).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "会话未在服务中登记"),
    }
}

/// 获取指定会话的文件改动统一 Diff 列表（`GET /api/v1/sessions/{id}/changes`）。
pub async fn session_changes(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    match state.hub.session_changes(&session_id) {
        Some(changes) => Json(changes).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "会话未加载或无改动记录"),
    }
}
