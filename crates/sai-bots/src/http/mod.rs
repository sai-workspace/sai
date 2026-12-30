//! 【本机 Bot 服务】【HTTP 路由装配与安全中间件】仅绑定回环地址，分离业务端口与本机控制端口，
//! 统一施加安全响应头、同源防护与静态 Web 托管。

mod bot_chat_events;
mod routes_auth;
mod routes_bot_chat;
pub mod routes_bot_control;
pub mod routes_control;
pub mod routes_host_bridge;
mod routes_items;
pub mod routes_pair;
pub mod routes_personal;
pub mod routes_sessions;
mod routes_web;
pub mod routes_ws;

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use serde_json::json;

use crate::auth::{AuthManager, AuthenticatedCaller};
use crate::hub::SessionHub;
use crate::personal::PersonalDaemonService;
use crate::personal::supervisor::BotSupervisor;
use crate::protocol::dto::{GatewayStatusSnapshot, TunnelMode};
use crate::stream::ResumableStreamManager;
use crate::web_login::WebLoginManager;

/// HTTP/WS 路由共享上下文。
pub struct ServerAppState {
    pub auth: Arc<AuthManager>,
    pub hub: Arc<SessionHub>,
    pub streams: Arc<ResumableStreamManager>,
    pub personal: Arc<PersonalDaemonService>,
    pub bot_supervisor: Arc<BotSupervisor>,
    pub web_login: Arc<WebLoginManager>,
    pub static_root: Option<PathBuf>,
    pub gateway_ip: IpAddr,
    pub ports: Mutex<BoundPorts>,
}

/// 运行期实际绑定的监听端口记录。
#[derive(Debug, Clone, Default)]
pub struct BoundPorts {
    pub gateway_port: Option<u16>,
    pub control_port: Option<u16>,
}

impl ServerAppState {
    /// 生成当前服务、会话与已配对设备的完整状态快照。
    pub fn status_snapshot(&self) -> GatewayStatusSnapshot {
        let ports = self.ports.lock().expect("BoundPorts 锁中毒").clone();
        let (pending, devices, active_pair_expires_at, active_pair_url) =
            self.auth.snapshot_views();
        let (active_sessions, pending_decisions) = self.hub.stats();
        GatewayStatusSnapshot {
            enabled: ports.gateway_port.is_some(),
            gateway_port: ports.gateway_port,
            control_port: ports.control_port,
            lan_locate_port: None,
            lan_urls: Vec::new(),
            tunnel_mode: TunnelMode::LocalOnly,
            tunnel_state: "stopped".to_owned(),
            public_url: None,
            public_url_verified: false,
            tunnel_error: None,
            pending,
            devices,
            active_pair_expires_at,
            active_pair_url,
            active_sessions,
            pending_decisions,
        }
    }
}

/// 构建仅监听回环业务端口的路由。
///
/// 参数:
/// - `state`: 共享服务上下文
///
/// 返回:
/// - 已装配安全中间件的 axum::Router
pub fn build_gateway_router(state: Arc<ServerAppState>) -> Router {
    Router::new()
        .route("/", get(routes_web::home))
        .route("/health", get(routes_pair::health))
        .route(
            "/api/v1/public-access/session",
            get(routes_pair::session_status),
        )
        .route(
            "/api/v1/auth/local-exchange",
            post(routes_auth::local_exchange),
        )
        .route("/auth/web", get(routes_auth::login_page))
        .route("/m/pair", get(routes_auth::login_page))
        .route("/api/v1/workspaces", get(routes_sessions::list_workspaces))
        .route("/api/v1/backends", get(routes_sessions::list_backends))
        .route("/api/v1/sessions", get(routes_sessions::list_sessions))
        .route(
            "/api/v1/sessions/{id}/history",
            get(routes_sessions::session_history),
        )
        .route(
            "/api/v1/sessions/{id}/changes",
            get(routes_sessions::session_changes),
        )
        .route(
            "/api/v1/bots",
            get(routes_personal::list_bots).post(routes_personal::create_bot),
        )
        .route("/api/v1/bots/chats", get(routes_bot_chat::contacts))
        .route("/api/v1/bots/{id}/messages", get(routes_bot_chat::messages))
        .route(
            "/api/v1/bots/runtime",
            get(routes_bot_control::list_bot_runtimes),
        )
        .route(
            "/api/v1/bots/{id}/start",
            post(routes_bot_control::start_bot),
        )
        .route("/api/v1/bots/{id}/stop", post(routes_bot_control::stop_bot))
        .route(
            "/api/v1/bots/{id}/workers",
            get(routes_bot_control::list_bot_workers),
        )
        .route(
            "/api/v1/bots/{id}/workers/snapshots",
            get(routes_bot_control::list_bot_worker_snapshots),
        )
        .route(
            "/api/v1/bots/{id}/workers/{worker_id}/action",
            post(routes_bot_control::bot_worker_action),
        )
        .route(
            "/api/v1/bots/{id}/workers/{worker_id}/send",
            post(routes_bot_control::bot_worker_send),
        )
        .route(
            "/api/v1/bots/{id}/workers/attach",
            post(routes_bot_control::attach_session_to_bot),
        )
        .route(
            "/api/v1/bots/{id}/workers/detach",
            post(routes_bot_control::detach_bot_worker),
        )
        .route(
            "/api/v1/bots/{id}/workers/report",
            post(routes_bot_control::report_bot_worker_event),
        )
        .route(
            "/api/v1/bots/{id}/workers/{worker_id}/permission",
            post(routes_bot_control::answer_bot_worker_permission),
        )
        .route(
            "/api/v1/bots/{id}/undo-memory",
            post(routes_personal::undo_bot_memory),
        )
        .route("/api/v1/items", get(routes_items::list))
        .route("/api/v1/items/{bot}", post(routes_items::save))
        .route("/api/v1/inbox", get(routes_personal::list_inbox))
        .route(
            "/api/v1/inbox/{id}/resolve",
            post(routes_personal::resolve_inbox),
        )
        .route("/api/v1/up-next", get(routes_personal::list_up_next))
        .route("/ws/v1/sessions/{id}", get(routes_ws::ws_upgrade))
        .route("/favicon.ico", get(routes_web::site_icon))
        .route("/m", get(routes_web::home))
        .route("/web", get(routes_web::home))
        .route("/web/", get(routes_web::serve_web))
        .route("/web/{*path}", get(routes_web::serve_web))
        .layer(middleware::from_fn(apply_security_headers))
        .with_state(state)
}

/// 构建仅绑定 127.0.0.1 的本机控制面路由。
///
/// 参数:
/// - `state`: 共享服务上下文
///
/// 返回:
/// - 仅响应本机控制令牌的 axum::Router
pub fn build_control_router(state: Arc<ServerAppState>) -> Router {
    Router::new()
        .route("/api/v1/control/status", get(routes_control::status))
        .route("/api/v1/control/revoke", post(routes_control::revoke))
        .route(
            "/api/v1/control/host-bridge",
            get(routes_host_bridge::host_bridge_ws),
        )
        .route("/api/v1/control/shutdown", delete(routes_control::noop_ok))
        .layer(middleware::from_fn(apply_security_headers))
        .with_state(state)
}

/// 为所有出站响应追加安全头（禁缓存、禁 MIME 嗅探、禁 iframe 嵌入）。
async fn apply_security_headers(req: axum::extract::Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    resp
}

/// 统一校验 API/WS 请求的认证凭据、Origin/CSRF 防护与逐设备限流。
pub fn authenticate_business_request(
    state: &ServerAppState,
    headers: &HeaderMap,
) -> Result<AuthenticatedCaller, Response> {
    if let Some(err_resp) = check_cross_site_guard(state, headers) {
        return Err(err_resp);
    }
    let auth_hdr = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let cookie_hdr = headers.get(header::COOKIE).and_then(|v| v.to_str().ok());
    let Some(caller) = state.auth.authenticate(auth_hdr, cookie_hdr, true) else {
        return Err(json_error(StatusCode::UNAUTHORIZED, "需要已认证的本机凭据"));
    };
    if !caller.is_local_control
        && !state
            .auth
            .allow_rate(&format!("api:{}", caller.device_id), 1200)
    {
        return Err(json_error(StatusCode::TOO_MANY_REQUESTS, "请求过于频繁"));
    }
    Ok(caller)
}

/// 检查浏览器跨站请求（拒绝 Sec-Fetch-Site 跨站或与当前 Host 不匹配的 Origin）。
pub fn check_cross_site_guard(_state: &ServerAppState, headers: &HeaderMap) -> Option<Response> {
    if let Some(site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok())
        && matches!(site, "cross-site" | "same-site")
    {
        return Some(json_error(StatusCode::FORBIDDEN, "拒绝跨站请求"));
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let trimmed = origin.trim();
        if trimmed.is_empty() {
            return None;
        }
        let host_hdr = headers.get(header::HOST).and_then(|v| v.to_str().ok());
        let matches_host = host_hdr
            .is_some_and(|h| trimmed == format!("http://{h}") || trimmed == format!("https://{h}"));
        if !matches_host {
            return Some(json_error(StatusCode::FORBIDDEN, "Origin 校验未通过"));
        }
    }
    None
}

/// 构造标准 JSON 错误响应。
pub fn json_error(status: StatusCode, message: &str) -> Response {
    (status, axum::Json(json!({ "error": message }))).into_response()
}

/// 在给定规范化根目录内安全读取静态文件，缺失资源回退到前端入口。
pub(super) async fn serve_static_file(canon_root: PathBuf, rel_path: &str) -> Response {
    let clean_rel = rel_path.trim_start_matches('/');
    if std::path::Path::new(clean_rel)
        .components()
        .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut candidate = canon_root.join(if clean_rel.is_empty() {
        "index.html"
    } else {
        clean_rel
    });
    // 1. 前端路由回退到 index.html，但缺失静态资源必须返回 404
    if !candidate.is_file() {
        if clean_rel.starts_with("assets/") || clean_rel.contains('.') {
            return StatusCode::NOT_FOUND.into_response();
        }
        candidate = canon_root.join("index.html");
    }
    let Ok(canon_target) = std::fs::canonicalize(&candidate) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !canon_target.starts_with(&canon_root) || !canon_target.is_file() {
        return json_error(StatusCode::FORBIDDEN, "非法静态资源路径");
    }
    let Ok(bytes) = tokio::fs::read(&canon_target).await else {
        return json_error(StatusCode::NOT_FOUND, "静态资源读取失败");
    };
    let mime = mime_guess::from_path(&canon_target)
        .first_or_octet_stream()
        .to_string();
    let mut resp = (StatusCode::OK, bytes).into_response();
    if let Ok(val) = HeaderValue::from_str(&mime) {
        resp.headers_mut().insert(header::CONTENT_TYPE, val);
    }
    resp
}
