//! 【个人助手】【事项网关】向已配对的用户提供跨 Bot 查询和单项修改，按需通知对应常驻 Bot。

use super::{ServerAppState, authenticate_business_request, json_error};
use crate::personal::bot_actor::BotInboundMessage;
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use sai_core::kernel::personal::items::{self, Edit};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Deserialize)]
pub(super) struct Request {
    edit: Edit,
    #[serde(default)]
    notify: bool,
}

/// 【个人助手】【查询事项】传入网关与请求头，按最后更新时间返回所有 Bot 的事项。
pub(super) async fn list(State(state): State<Arc<ServerAppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let scheduler = &state.personal.scheduler;
        let mut rows = vec![];
        for profile in scheduler.bots.list_bots()? {
            let id = profile.config.id;
            for row in items::list(&scheduler.bots, &id)? {
                rows.push((row.updated_at, json!({"bot_id":id,"item":row})));
            }
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.0));
        Ok(rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>())
    })
    .await;
    match result {
        Ok(Ok(rows)) => Json(json!({"items":rows})).into_response(),
        _ => json_error(StatusCode::INTERNAL_SERVER_ERROR, "无法读取事项"),
    }
}

/// 【个人助手】【保存事项】传入网关、设备、目标 Bot 和变更，返回新版本及可选的投递结果。
pub(super) async fn save(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Request>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let scheduler = &state.personal.scheduler;
        let item = items::save(&scheduler.bots, &id, req.edit, None, &scheduler.secrets)?;
        // 1. 【个人助手】【投递事项】仅向已上线 Bot 投递，不在网页路径隐式启动内核，失败时保留已保存内容
        let mut sent = false;
        if req.notify
            && scheduler
                .bots
                .load_bot(&id)
                .ok()
                .flatten()
                .is_some_and(|p| p.config.enabled)
        {
            let text = format!("请跟进事项 #{}，查看最新留言并更新进度。", item.id);
            let message = BotInboundMessage {
                channel: "attach".into(),
                sender_id: "web".into(),
                is_local_owner: true,
                text,
                context_token: None,
                dedup_key: None,
            };
            sent = state.bot_supervisor.deliver_inbound(&id, message).is_ok();
        }
        Ok(json!({"item": item, "sent": sent}))
    })
    .await;
    match result {
        Ok(Ok(row)) => Json(row).into_response(),
        Ok(Err(err))
            if err.downcast_ref::<std::io::Error>().is_none()
                && err.downcast_ref::<serde_json::Error>().is_none() =>
        {
            json_error(StatusCode::CONFLICT, &err.to_string())
        }
        _ => json_error(StatusCode::INTERNAL_SERVER_ERROR, "无法保存事项"),
    }
}
