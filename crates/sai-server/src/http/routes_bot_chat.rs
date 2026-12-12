//! 【网页对话】【联系人】仅查询已配置的 Bot，离线读取历史不启动模型。

use super::{ServerAppState, authenticate_business_request, json_error};
use crate::hub::bot_hooks::bot_session_key;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Deserialize, Default)]
pub(super) struct ChatQuery {
    q: Option<String>,
    before: Option<usize>,
}

/// 【网页对话】【联系人】按已配对请求和可选搜索词返回 Bot 摘要，不扫描普通会话。
pub(super) async fn contacts(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Query(query): Query<ChatQuery>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    let term = query.q.unwrap_or_default().trim().to_lowercase();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let store = &state.personal.scheduler.bots;
        let mut items = Vec::new();
        for profile in store.list_bots()? {
            let id = profile.config.id;
            let sid = bot_session_key(&id);
            if let Err(err) = state.hub.load_bot_history(&sid, &store.bot_dir(&id)?, None) {
                eprintln!("【网页对话】【联系人】无法读取 {id} 的聊天记录 {err}");
                continue;
            }
            if let Some(summary) = state.hub.bot_summary(id, &term) {
                items.push(summary);
            }
        }
        Ok(items)
    })
    .await;
    match result {
        Ok(Ok(items)) => Json(json!({"contacts":items})).into_response(),
        _ => json_error(StatusCode::INTERNAL_SERVER_ERROR, "无法读取联系人"),
    }
}

/// 【网页对话】【历史消息】按已配对请求、Bot 编号和可选游标返回至多 50 条历史消息。
pub(super) async fn messages(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<ChatQuery>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let store = &state.personal.scheduler.bots;
        let Some(bot) = store.load_bot(&id)? else {
            return Ok(None);
        };
        let sid = bot_session_key(&bot.config.id);
        state
            .hub
            .load_bot_history(&sid, &store.bot_dir(&bot.config.id)?, None)?;
        Ok(state.hub.bot_page(&sid, query.before))
    })
    .await;
    match result {
        Ok(Ok(Some(items))) => Json(json!({"messages":items})).into_response(),
        Ok(Ok(None)) => json_error(StatusCode::NOT_FOUND, "联系人不存在"),
        _ => json_error(StatusCode::INTERNAL_SERVER_ERROR, "无法读取聊天记录"),
    }
}
