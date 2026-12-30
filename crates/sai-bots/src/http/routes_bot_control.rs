//! 【Personal Agent】【常驻 Bot 运行态控制路由】提供统一网关接口与本机附着客户端所需的
//! Bot 启停、在线状态查询、下属 Worker 列表/权限审批以及 `Session <--> Worker` 互转控制。

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use sai_core::worker::bridge::WorkerHostBridge;
use sai_core::worker::{
    WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse, WorkerSummary,
};

use crate::hub::bot_hooks::bot_session_key;
use crate::hub::bridge::{convert_permission, project_transcript_timeline, stable_request_id};
use crate::protocol::dto::{BotWorkerSnapshotsResponse, WorkerDetailDto};

use super::{ServerAppState, authenticate_business_request, json_error};

#[derive(Debug, Deserialize)]
pub struct AttachWorkerRequest {
    pub session_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub readonly: bool,
}

#[derive(Debug, Deserialize)]
pub struct DetachWorkerRequest {
    #[serde(default)]
    pub target: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WorkerSnapshotsQuery {
    #[serde(default)]
    pub since_version: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct WorkerActionRequest {
    pub action: String,
    pub config: Option<(String, String, String)>,
    #[serde(default)]
    pub squash: bool,
    #[serde(default)]
    pub keep: bool,
    #[serde(flatten)]
    pub send: WorkerSendRequest,
}

#[derive(Debug, Deserialize)]
pub struct WorkerSendRequest {
    pub prompt: Option<String>,
    #[serde(default)]
    pub wait: bool,
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct AnswerWorkerPermissionRequest {
    #[serde(default)]
    pub request_id: Option<String>,
    pub rpc_id: Option<serde_json::Value>,
    pub allow: bool,
    #[serde(default)]
    pub option_id: Option<String>,
}

/// 外部 ACP（如 `agy`/`codex`/`claude`）或纳管会话在轮次中经 `sai bot report` 上报的载荷。
#[derive(Debug, Deserialize)]
pub struct WorkerReportRequest {
    pub worker_id: String,
    #[serde(default)]
    pub worker_name: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    pub message: String,
    #[serde(default)]
    pub changed_files: Vec<String>,
    #[serde(default)]
    pub artifact_path: Option<String>,
}

/// 查询全部 Bot 的实时在线状态、会话键、活跃 Worker 与挂起审批数（`GET /api/v1/bots/runtime`）。
pub async fn list_bot_runtimes(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    let bots = state.bot_supervisor.list_runtime_statuses().await;
    Json(json!({ "bots": bots })).into_response()
}

/// 启动单个常驻 Bot Actor 并接入 `SessionHub` 与 IM 事件总线（`POST /api/v1/bots/{id}/start`）。
pub async fn start_bot(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    // 【网页对话】【启动联系人】旧历史的读取与迁移放到阻塞线程池，避免阻塞其他 Bot 的消息
    let target = id.clone();
    let started =
        tokio::task::spawn_blocking(move || state.bot_supervisor.start_bot(&target)).await;
    let Ok(result) = started else {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "无法启动 Bot");
    };
    match result {
        Ok(session_id) => Json(json!({
            "bot_id": id,
            "session_id": session_id,
            "online": true,
        }))
        .into_response(),
        Err(err) => json_error(StatusCode::BAD_REQUEST, &err.to_string()),
    }
}

/// 停止单个常驻 Bot Actor（保留磁盘会话与记忆，`POST /api/v1/bots/{id}/stop`）。
pub async fn stop_bot(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    let stopped = match state.bot_supervisor.stop_bot(&id).await {
        Ok(stopped) => stopped,
        Err(error) => return json_error(StatusCode::CONFLICT, &error.to_string()),
    };
    Json(json!({
        "bot_id": id,
        "stopped": stopped,
        "online": false,
    }))
    .into_response()
}

/// 查询指定 Bot 下属全部 Worker 摘要及当前可纳管的活跃会话列表（`GET /api/v1/bots/{id}/workers`）。
pub async fn list_bot_workers(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    let parent = bot_session_key(&id);
    let bridge = state.bot_supervisor.worker_bridge();
    let workers = bridge.list_worker_summaries(Some(&parent));
    let live_sessions: Vec<_> = bridge
        .list_live_sessions()
        .into_iter()
        .filter(|s| s.session_id != parent)
        .collect();
    Json(json!({
        "bot_id": id,
        "session_id": parent,
        "workers": workers,
        "live_sessions": live_sessions,
    }))
    .into_response()
}

/// 查询指定 Bot 下属全部托管 Worker 的完整详情快照（含实时对话流与挂起审批，支持 `?since_version=` 增量跳过）。
pub async fn list_bot_worker_snapshots(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<WorkerSnapshotsQuery>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    let parent = bot_session_key(&id);
    let bridge = state.bot_supervisor.worker_bridge();
    let version = bridge.snapshot_version();
    if query.since_version == Some(version) {
        return Json(BotWorkerSnapshotsResponse {
            bot_id: id,
            session_id: parent,
            version,
            unchanged: true,
            workers: Vec::new(),
        })
        .into_response();
    }
    let workers: Vec<WorkerDetailDto> = bridge
        .detail_snapshots(Some(&parent))
        .into_iter()
        .map(|s| {
            let timeline = project_transcript_timeline(&s.transcript);
            let pending_permission = s.pending_permission.as_ref().map(|req| {
                let req_id = stable_request_id(&req.rpc_id, "perm");
                convert_permission(req_id, req)
            });
            WorkerDetailDto {
                config_options: crate::hub::bridge::convert_config_options(&s.config_options),
                summary: s.summary,
                busy: s.busy,
                pending_permission,
                timeline,
            }
        })
        .collect();
    Json(BotWorkerSnapshotsResponse {
        bot_id: id,
        session_id: parent,
        version,
        unchanged: false,
        workers,
    })
    .into_response()
}

/// 【常驻 Bot】【追加指令】用 state 和 headers 鉴权，按路径中的 Bot 与 Worker 标识投递请求 req，返回控制结果
pub async fn bot_worker_send(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(ids): Path<(String, String)>,
    Json(req): Json<WorkerSendRequest>,
) -> Response {
    bot_worker_action(
        State(state),
        headers,
        Path(ids),
        Json(WorkerActionRequest {
            action: "send".into(),
            config: None,
            squash: false,
            keep: false,
            send: req,
        }),
    )
    .await
}

/// 对指定 Bot 下属 Worker 执行发送、停止、关闭或 Worktree 合并操作（`POST /api/v1/bots/{id}/workers/{worker_id}/action`）。
pub async fn bot_worker_action(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path((id, worker_id)): Path<(String, String)>,
    Json(req): Json<WorkerActionRequest>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    let bridge = state.bot_supervisor.worker_bridge();
    // 1. 【常驻 Bot】【核对目标】所有写操作均按当前机器人和精确编号核对，禁止通过同名任务跨会话路由
    let parent = bot_session_key(&id);
    let worker = bridge
        .list_worker_summaries(Some(&parent))
        .into_iter()
        .find(|w| w.worker_id == worker_id);
    let action = req.action.trim().to_ascii_lowercase();
    if action != "send" && worker.is_none() {
        return json_error(StatusCode::NOT_FOUND, "该机器人下没有此任务");
    }
    let rpc = match action.as_str() {
        "configure" => {
            let Some((sid, key, value)) = req.config else {
                return json_error(StatusCode::BAD_REQUEST, "缺少子会话配置");
            };
            return if bridge
                .set_worker_option(&bot_session_key(&id), &worker_id, &sid, key, value)
                .await
            {
                Json(json!({"ok":true})).into_response()
            } else {
                json_error(StatusCode::CONFLICT, "子会话已关闭或不支持该选项")
            };
        }
        "send" => {
            let Some(worker) = worker.filter(WorkerSummary::is_interactive) else {
                return Json(json!({
                    "ok": false, "worker_id": worker_id, "code": "WORKER_CLOSED",
                    "message": "该 Bot 下的 Worker 已关闭或不存在"
                }))
                .into_response();
            };
            // 2. 【常驻 Bot】【发送消息】保留多行指令原文，拒绝空内容和超出计时器范围的等待时间
            let Some(prompt) = req.send.prompt.filter(|s| !s.trim().is_empty()) else {
                return json_error(StatusCode::BAD_REQUEST, "Worker 消息不能为空");
            };
            if req.send.timeout_secs.is_some_and(|s| {
                s == 0
                    || std::time::Instant::now()
                        .checked_add(std::time::Duration::from_secs(s))
                        .is_none()
            }) {
                return json_error(StatusCode::BAD_REQUEST, "Worker 超时时间无效");
            }
            WorkerRpcRequest::Send {
                target: worker.worker_id,
                prompt,
                wait: req.send.wait,
                timeout_secs: req.send.timeout_secs,
            }
        }
        "cancel" | "stop" => WorkerRpcRequest::Cancel {
            target: worker_id.clone(),
        },
        "close" => WorkerRpcRequest::Close {
            target: Some(worker_id.clone()),
            all: false,
        },
        "merge" => WorkerRpcRequest::Merge {
            target: worker_id.clone(),
            squash: req.squash,
            keep: req.keep,
        },
        other => {
            return json_error(
                StatusCode::BAD_REQUEST,
                &format!("不支持的 Worker 动作: {other}"),
            );
        }
    };
    match bridge.dispatch(rpc).await {
        WorkerRpcResponse::Ok { message, reply, .. } => {
            Json(json!({ "ok": true, "worker_id": worker_id, "message": message, "reply": reply }))
                .into_response()
        }
        WorkerRpcResponse::Sessions { message, .. } => {
            Json(json!({ "ok": true, "worker_id": worker_id, "message": message })).into_response()
        }
        WorkerRpcResponse::Err { message } => {
            let code = message
                .starts_with("WORKER_CLOSED")
                .then_some("WORKER_CLOSED");
            Json(json!({ "ok": false, "worker_id": worker_id, "message": message, "code": code }))
                .into_response()
        }
    }
}

/// 将指定活跃会话纳管为该 Bot 的 Worker（`POST /api/v1/bots/{id}/workers/attach`）。
pub async fn attach_session_to_bot(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<AttachWorkerRequest>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    let parent = bot_session_key(&id);
    if !state.hub.inspect_live_session(&parent).is_some_and(|s| s.4) {
        return json_error(StatusCode::CONFLICT, "请先启动目标机器人");
    }
    let rpc = WorkerRpcRequest::Attach {
        session_id: req.session_id,
        parent_session_id: Some(parent),
        name: req.name,
        role: req.role,
        group: None,
        prompt: req.prompt,
        permission: if req.readonly {
            Some(WorkerPermissionPolicy::Readonly)
        } else {
            Some(WorkerPermissionPolicy::Ask)
        },
        readonly: req.readonly,
        scope: None,
        timeout_secs: None,
        oneshot: false,
        wait: false,
        depth: 0,
    };
    match state.bot_supervisor.worker_bridge().dispatch(rpc).await {
        WorkerRpcResponse::Ok {
            message, worker, ..
        } => Json(json!({ "ok": true, "message": message, "worker": worker })).into_response(),
        WorkerRpcResponse::Err { message } => json_error(StatusCode::BAD_REQUEST, &message),
        WorkerRpcResponse::Sessions { .. } => {
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "意外响应类型")
        }
    }
}

/// 将该 Bot 下属指定 Worker 脱离编排并转为独立交互会话（`POST /api/v1/bots/{id}/workers/detach`）。
pub async fn detach_bot_worker(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<DetachWorkerRequest>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    let bridge = state.bot_supervisor.worker_bridge();
    let Some(target) = req.target.filter(|target| {
        bridge
            .list_worker_summaries(Some(&bot_session_key(&id)))
            .iter()
            .any(|w| w.worker_id == *target)
    }) else {
        return json_error(StatusCode::NOT_FOUND, "请指定该机器人下的任务编号");
    };
    let rpc = WorkerRpcRequest::Detach {
        target: Some(target),
    };
    match bridge.dispatch(rpc).await {
        WorkerRpcResponse::Ok {
            message, worker, ..
        } => Json(json!({ "ok": true, "message": message, "worker": worker })).into_response(),
        WorkerRpcResponse::Err { message } => json_error(StatusCode::BAD_REQUEST, &message),
        WorkerRpcResponse::Sessions { .. } => {
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "意外响应类型")
        }
    }
}

/// 放行或拒绝指定 Bot 下属 Worker 挂起的权限审批（`POST /api/v1/bots/{id}/workers/{worker_id}/permission`）。
pub async fn answer_bot_worker_permission(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path((id, worker_id)): Path<(String, String)>,
    Json(req): Json<AnswerWorkerPermissionRequest>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    // 【网页对话】【任务审批】只接受当前客户端展示的申请，短任务编号不能单独授权
    if let Some(request_id) = req.request_id {
        let parent = bot_session_key(&id);
        let permission = state
            .bot_supervisor
            .worker_bridge()
            .detail_snapshots(Some(&parent))
            .into_iter()
            .find(|s| s.summary.worker_id == worker_id)
            .and_then(|s| s.pending_permission)
            .filter(|r| {
                stable_request_id(&r.rpc_id, "perm") == request_id
                    && req.rpc_id.as_ref().is_none_or(|rpc| rpc == &r.rpc_id)
            });
        let Some(permission) = permission else {
            return json_error(StatusCode::CONFLICT, "任务审批已经失效");
        };
        let option = if let Some(id) = req.option_id {
            if !permission.options.iter().any(|o| {
                o.option_id == id
                    && if req.allow {
                        o.kind == "allow_once"
                    } else {
                        o.kind.starts_with("reject") || o.kind.starts_with("deny")
                    }
            }) {
                return json_error(StatusCode::CONFLICT, "审批选项不匹配");
            }
            Some(id)
        } else if req.allow {
            let Some(choice) = permission.options.iter().find(|o| o.kind == "allow_once") else {
                return json_error(StatusCode::CONFLICT, "此任务没有单次授权选项");
            };
            Some(choice.option_id.clone())
        } else {
            None
        };
        let ok = state
            .bot_supervisor
            .answer_current_approval(&id, worker_id, request_id, option)
            .await;
        return if ok {
            Json(json!({"ok":true})).into_response()
        } else {
            json_error(StatusCode::CONFLICT, "任务审批已处理或已失效")
        };
    }
    json_error(StatusCode::BAD_REQUEST, "必须提供当前任务审批编号")
}

/// 接收外部 ACP/纳管 Worker 在轮次未结束时发来的实时汇报（`POST /api/v1/bots/{id}/workers/report`）。
pub async fn report_bot_worker_event(
    State(state): State<Arc<ServerAppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<WorkerReportRequest>,
) -> Response {
    if let Err(resp) = authenticate_business_request(&state, &headers) {
        return resp;
    }
    let kind = req.kind.unwrap_or_else(|| "progress".to_owned());
    match state.bot_supervisor.deliver_worker_report(
        &id,
        req.worker_id.clone(),
        req.worker_name,
        kind.clone(),
        req.message,
        req.changed_files,
        req.artifact_path,
    ) {
        Ok(message) => Json(json!({
            "ok": true,
            "bot_id": id,
            "worker_id": req.worker_id,
            "kind": kind,
            "message": message,
        }))
        .into_response(),
        Err(err) => json_error(StatusCode::BAD_REQUEST, &err.to_string()),
    }
}
