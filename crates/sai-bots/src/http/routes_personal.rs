//! 【Personal Agent】【HTTP REST 与 Webhook 路由】暴露已配对移动端与桌面端共享的
//! Bot 管理、全局 `Needs You` 收件箱裁决、`Up Next` 计划查询，以及 HMAC-SHA256 Webhook 入站接口。

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;

use sai_core::kernel::personal::{BotConfig, GrantScope, InboxResolutionKind};

use super::{ServerAppState, authenticate_business_request, json_error};

#[derive(Debug, Deserialize)]
pub struct CreateBotRequest {
    pub id: String,
    pub name: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub soul: String,
    #[serde(default)]
    pub memory: String,
}

#[derive(Debug, Deserialize)]
pub struct InboxListQuery {
    pub bot_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ResolveInboxRequest {
    /// 裁决动作：`approve_once` / `approve_session` / `approve_routine` / `deny` / `answer` / `accept` / `dismiss`
    pub action: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub option_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub routine_id: Option<String>,
}

/// 列出全部已配置 Bot（`GET /api/v1/bots`）。
pub async fn list_bots(State(state): State<Arc<ServerAppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    match state.personal.scheduler.bots.list_bots() {
        Ok(bots) => Json(json!({ "bots": bots })).into_response(),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

/// 创建新 Bot（默认允许工作区内编辑）（`POST /api/v1/bots`）。
pub async fn create_bot(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateBotRequest>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    let display = req.name.unwrap_or_else(|| req.id.clone());
    let cfg = match BotConfig::new_workspace(&req.id, &display, &req.description) {
        Ok(c) => c,
        Err(err) => return json_error(StatusCode::BAD_REQUEST, &err.to_string()),
    };
    match state
        .personal
        .scheduler
        .bots
        .create_bot(cfg, &req.soul, &req.memory)
    {
        Ok(profile) => (StatusCode::CREATED, Json(profile)).into_response(),
        Err(err) => json_error(StatusCode::CONFLICT, &err.to_string()),
    }
}

/// 一键回滚指定 Bot 的最近一次 `MEMORY.md` 改动（`POST /api/v1/bots/{id}/undo-memory`）。
pub async fn undo_bot_memory(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    match state.personal.scheduler.bots.undo_memory(&id) {
        Ok(Some(restored)) => Json(json!({
            "restored": true,
            "bot_id": id,
            "memory": restored,
        }))
        .into_response(),
        Ok(None) => Json(json!({
            "restored": false,
            "bot_id": id,
        }))
        .into_response(),
        Err(err) => json_error(StatusCode::BAD_REQUEST, &err.to_string()),
    }
}

/// 查询全局 `Needs You` 待处理收件箱（`GET /api/v1/inbox`）。
pub async fn list_inbox(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Query(query): Query<InboxListQuery>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    match state
        .personal
        .scheduler
        .inbox
        .list_pending(query.bot_id.as_deref(), Utc::now())
    {
        Ok(items) => {
            let Ok(scopes) = state.personal.scheduler.inbox.review_options() else {
                return json_error(StatusCode::INTERNAL_SERVER_ERROR, "无法读取待办授权范围");
            };
            let rows: Vec<_> = items
                .into_iter()
                .map(|item| {
                    let mut row = json!(item);
                    if let Some(options) = scopes.get(&item.id) {
                        row["approval_scopes"] = json!(options);
                    }
                    row
                })
                .collect();
            Json(json!({ "items": rows })).into_response()
        }
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

/// 裁决一条待处理的 `Needs You` 条目（`POST /api/v1/inbox/{id}/resolve`）。
pub async fn resolve_inbox(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<ResolveInboxRequest>,
) -> Response {
    let caller = match authenticate_business_request(&state, &headers) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let store = &state.personal.scheduler.inbox;
    let Ok(options) = store.review_options() else {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "无法读取待办授权范围");
    };
    let pending = options.contains_key(&id);
    let kind = match req.action.trim().to_ascii_lowercase().as_str() {
        "approve_once" | "approve" => InboxResolutionKind::ApproveOnce,
        "approve_task" | "approve_session" if pending => {
            let Ok(scope) = store.task_scope(&id) else {
                return json_error(StatusCode::BAD_REQUEST, "该申请不支持任务授权");
            };
            InboxResolutionKind::ApproveScoped { scope }
        }
        "approve_15min" if pending => InboxResolutionKind::ApproveScoped {
            scope: GrantScope::TimeBounded {
                expires_at: Utc::now() + chrono::Duration::minutes(15),
            },
        },
        "approve_session" => InboxResolutionKind::ApproveScoped {
            scope: GrantScope::Session {
                session_id: req.session_id.unwrap_or_default(),
            },
        },
        "approve_routine" => InboxResolutionKind::ApproveScoped {
            scope: GrantScope::Routine {
                routine_id: req.routine_id.unwrap_or_default(),
            },
        },
        "deny" | "reject" => InboxResolutionKind::Deny { reason: req.text },
        "answer" => {
            let Some(text) = req.text.filter(|t| !t.trim().is_empty()) else {
                return json_error(StatusCode::BAD_REQUEST, "answer 动作必须提供非空 text");
            };
            InboxResolutionKind::Answer {
                option_id: req.option_id,
                text,
            }
        }
        "accept" | "accept_suggestion" => InboxResolutionKind::AcceptSuggestion,
        "dismiss" => InboxResolutionKind::Dismiss,
        other => {
            return json_error(
                StatusCode::BAD_REQUEST,
                &format!("不支持的裁决动作: {other}"),
            );
        }
    };
    let actor = format!("remote:{}", caller.device_id);
    // 【个人助手】【禁止自动执行】仅记录用户裁决结果，不自动启动 Bot 或重放已批准操作
    match store.resolve(&id, kind, &actor) {
        Ok(updated) => Json(updated).into_response(),
        Err(err) => json_error(StatusCode::BAD_REQUEST, &err.to_string()),
    }
}

/// 查询全机 `Up Next` 计划任务队列（`GET /api/v1/up-next`）。
pub async fn list_up_next(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    match state.personal.scheduler.list_up_next(Utc::now()) {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}
