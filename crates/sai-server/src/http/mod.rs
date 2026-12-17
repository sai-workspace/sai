//! 【远程网关】【HTTP 路由装配与安全中间件】分离公网/局域网受限业务路由与本机控制面路由，
//! 统一施加安全响应头、Origin/CSRF 防护与 `/m/`、`/web/` 静态产物安全托管。

mod bot_chat_events;
mod embedded;
mod routes_bot_chat;
pub mod routes_bot_control;
pub mod routes_control;
pub mod routes_files;
pub mod routes_host_bridge;
mod routes_items;
pub mod routes_pair;
pub mod routes_personal;
pub mod routes_push;
pub mod routes_sessions;
mod routes_web;
pub mod routes_wechat;
pub mod routes_ws;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post, put};
use serde_json::json;

use crate::auth::{AuthManager, AuthenticatedCaller};
use crate::hub::SessionHub;
use crate::personal::PersonalDaemonService;
use crate::personal::supervisor::BotSupervisor;
use crate::protocol::dto::GatewayStatusSnapshot;
use crate::push::PushQueueManager;
use crate::stream::ResumableStreamManager;
use crate::tunnel::TunnelManager;
use crate::tunnel::lan::enumerate_private_ipv4;

/// HTTP/WS 路由共享上下文。
pub struct ServerAppState {
    pub wechat: std::sync::OnceLock<Arc<routes_wechat::Controller>>,
    pub auth: Arc<AuthManager>,
    pub hub: Arc<SessionHub>,
    pub streams: Arc<ResumableStreamManager>,
    pub push: Arc<PushQueueManager>,
    pub tunnel: Arc<TunnelManager>,
    pub personal: Arc<PersonalDaemonService>,
    pub bot_supervisor: Arc<BotSupervisor>,
    pub h5_dir: Option<PathBuf>,
    pub gateway_ip: IpAddr,
    pub ports: Mutex<BoundPorts>,
}

/// 运行期实际绑定的三类监听端口记录。
#[derive(Debug, Clone, Default)]
pub struct BoundPorts {
    pub gateway_port: Option<u16>,
    pub control_port: Option<u16>,
    pub lan_locate_port: Option<u16>,
}

impl ServerAppState {
    /// 生成当前网关、隧道、待审批项与已配对设备的完整状态快照。
    pub fn status_snapshot(&self) -> GatewayStatusSnapshot {
        let ports = self.ports.lock().expect("BoundPorts 锁中毒").clone();
        let tun = self.tunnel.snapshot();
        let (pending, devices, active_pair_expires_at, active_pair_url) =
            self.auth.snapshot_views();
        let (active_sessions, pending_decisions) = self.hub.stats();
        let lan_urls = ports
            .gateway_port
            .map(|port| self.lan_urls(port))
            .unwrap_or_default();
        GatewayStatusSnapshot {
            enabled: ports.gateway_port.is_some(),
            gateway_port: ports.gateway_port,
            control_port: ports.control_port,
            lan_locate_port: ports.lan_locate_port,
            lan_urls,
            tunnel_mode: tun.mode,
            tunnel_state: tun.state,
            public_url: tun.public_url,
            public_url_verified: tun.public_url_verified,
            tunnel_error: tun.error,
            pending,
            devices,
            active_pair_expires_at,
            active_pair_url,
            active_sessions,
            pending_decisions,
        }
    }

    /// 【远程网关】【局域网地址】接收业务端口 port，仅返回当前监听地址覆盖的局域网入口。
    fn lan_urls(&self, port: u16) -> Vec<String> {
        match self.gateway_ip {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED) => enumerate_private_ipv4()
                .into_iter()
                .map(|ip| format!("http://{ip}:{port}"))
                .collect(),
            ip if ip.is_loopback() || ip.is_unspecified() => Vec::new(),
            ip => vec![format!("http://{}", SocketAddr::new(ip, port))],
        }
    }

    /// 【远程网关】【签发配对】无参数，返回首选地址和可选的局域网备用地址。
    pub fn preferred_pair_origins(&self) -> (String, Option<String>) {
        let port = self
            .ports
            .lock()
            .expect("BoundPorts 锁中毒")
            .gateway_port
            .unwrap_or(0);
        let lan = self.lan_urls(port).into_iter().next();
        // 1. 【远程网关】【隧道入口】优先保留公网入口，回环监听时不附带局域网链接
        if let Some(public) = self.tunnel.snapshot().public_url {
            return (public, lan);
        }
        // 2. 【远程网关】【本机入口】无局域网地址时按监听地址族回退到本机
        let primary = lan.unwrap_or_else(|| {
            let ip = match self.gateway_ip {
                IpAddr::V4(Ipv4Addr::UNSPECIFIED) => IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(Ipv6Addr::UNSPECIFIED) => IpAddr::V6(Ipv6Addr::LOCALHOST),
                ip => ip,
            };
            format!("http://{}", SocketAddr::new(ip, port))
        });
        (primary, None)
    }
}

/// 构建面向移动端（公网 `cloudflared` + 局域网 + 本地附着）的业务与静态 H5 路由器。
///
/// 参数:
/// - `state`: 共享服务上下文
///
/// 返回:
/// - 已装配安全中间件的 `axum::Router`
pub fn build_gateway_router(state: Arc<ServerAppState>) -> Router {
    Router::new()
        .route("/", get(routes_web::home))
        .route("/health", get(routes_pair::health))
        .route(
            "/api/v1/public-access/session",
            get(routes_pair::session_status),
        )
        .route("/api/v1/public-access/pair", post(routes_pair::submit_pair))
        .route("/api/v1/public-access/claim", post(routes_pair::claim_pair))
        .route("/api/v1/public-access/locator", get(routes_pair::locator))
        .route("/api/v1/workspaces", get(routes_sessions::list_workspaces))
        .route("/api/v1/backends", get(routes_sessions::list_backends))
        .route(
            "/api/v1/sessions",
            get(routes_sessions::list_sessions).post(routes_sessions::create_session),
        )
        .route(
            "/api/v1/sessions/{id}/history",
            get(routes_sessions::session_history),
        )
        .route(
            "/api/v1/sessions/{id}/changes",
            get(routes_sessions::session_changes),
        )
        .route("/api/v1/files/read", get(routes_files::read_file))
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
        .route(
            "/api/v1/wechat",
            get(routes_wechat::status).post(routes_wechat::update),
        )
        .route("/api/v1/items", get(routes_items::list))
        .route("/api/v1/items/{bot}", post(routes_items::save))
        .route("/api/v1/inbox", get(routes_personal::list_inbox))
        .route(
            "/api/v1/inbox/{id}/resolve",
            post(routes_personal::resolve_inbox),
        )
        .route("/api/v1/up-next", get(routes_personal::list_up_next))
        .route(
            "/api/v1/webhooks/{bot_id}",
            post(routes_personal::ingest_webhook),
        )
        .route(
            "/api/v1/mobile-push",
            put(routes_push::register_push).delete(routes_push::unregister_push),
        )
        .route("/api/v1/mobile-push/pull", post(routes_push::pull_push))
        .route("/ws/v1/sessions/{id}", get(routes_ws::ws_upgrade))
        .route("/m", get(|| async { Redirect::temporary("/m/") }))
        .route("/m/", get(serve_h5_index))
        .route("/m/{*path}", get(serve_h5_asset))
        .merge(routes_web::router())
        .layer(middleware::from_fn(apply_security_headers))
        .with_state(state)
}

/// 构建仅绑定 `127.0.0.1` 的桌面/终端本机控制面路由器（绝不经 `cloudflared` 暴露）。
///
/// 参数:
/// - `state`: 共享服务上下文
///
/// 返回:
/// - 仅响应本机控制令牌的 `axum::Router`
pub fn build_control_router(state: Arc<ServerAppState>) -> Router {
    Router::new()
        .route("/api/v1/control/status", get(routes_control::status))
        .route(
            "/api/v1/control/pairing",
            post(routes_control::issue_pairing),
        )
        .route("/api/v1/control/approve", post(routes_control::approve))
        .route("/api/v1/control/reject", post(routes_control::reject))
        .route("/api/v1/control/revoke", post(routes_control::revoke))
        .route(
            "/api/v1/control/tunnel/start",
            post(routes_control::start_tunnel),
        )
        .route(
            "/api/v1/control/tunnel/stop",
            post(routes_control::stop_tunnel),
        )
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
        return Err(json_error(StatusCode::UNAUTHORIZED, "需要配对设备凭据"));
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

/// 检查浏览器跨站请求（拒绝 `Sec-Fetch-Site: cross-site` 或与当前公网/局域网不匹配的 `Origin`）。
pub fn check_cross_site_guard(state: &ServerAppState, headers: &HeaderMap) -> Option<Response> {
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
        let allowed_public = state.tunnel.snapshot().public_url;
        let host_hdr = headers.get(header::HOST).and_then(|v| v.to_str().ok());
        let matches_public = allowed_public
            .as_deref()
            .is_some_and(|pub_origin| pub_origin == trimmed);
        let matches_host = host_hdr
            .is_some_and(|h| trimmed == format!("http://{h}") || trimmed == format!("https://{h}"));
        if !matches_public && !matches_host {
            return Some(json_error(StatusCode::FORBIDDEN, "Origin 校验未通过"));
        }
    }
    None
}

/// 构造标准 JSON 错误响应。
pub fn json_error(status: StatusCode, message: &str) -> Response {
    (status, axum::Json(json!({ "error": message }))).into_response()
}

async fn serve_h5_index(State(state): State<Arc<ServerAppState>>) -> Response {
    serve_h5_file(&state, "index.html").await
}

async fn serve_h5_asset(
    State(state): State<Arc<ServerAppState>>,
    Path(rel_path): Path<String>,
) -> Response {
    serve_h5_file(&state, &rel_path).await
}

async fn serve_h5_file(state: &ServerAppState, rel_path: &str) -> Response {
    let Some(root) = &state.h5_dir else {
        return embedded::serve("m", rel_path).await;
    };
    let Ok(canon_root) = std::fs::canonicalize(root) else {
        return embedded::serve("m", rel_path).await;
    };
    if !canon_root.join("index.html").is_file() {
        return embedded::serve("m", rel_path).await;
    }
    serve_static_file(canon_root, rel_path).await
}

/// 【远程网关】【静态托管】接收规范化的站点根目录和相对路径，返回站内文件或前端路由入口。
async fn serve_static_file(canon_root: PathBuf, rel_path: &str) -> Response {
    let clean_rel = rel_path.trim_start_matches('/');
    let mut candidate = canon_root.join(if clean_rel.is_empty() {
        "index.html"
    } else {
        clean_rel
    });
    // 若客户端访问前端路由（无扩展名或不存在），回退到 index.html
    if !candidate.is_file() {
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
