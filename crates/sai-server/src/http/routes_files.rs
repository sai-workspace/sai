//! 【远程网关】【受限工作区只读文件路由】提供 `GET /api/v1/files/read`，严格校验路径不越出已登记工作区根目录。

use std::sync::Arc;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use super::{ServerAppState, authenticate_business_request, json_error};

#[derive(Deserialize)]
pub struct ReadFileQuery {
    workspace: String,
    path: String,
}

/// 在工作区边界内只读读取指定文本文件（`GET /api/v1/files/read`）。
pub async fn read_file(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Query(query): Query<ReadFileQuery>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    match state
        .hub
        .read_workspace_file(&query.workspace, &query.path)
    {
        Ok(resp) => Json(resp).into_response(),
        Err(err) => json_error(StatusCode::FORBIDDEN, &err.to_string()),
    }
}
