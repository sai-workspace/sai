//! 【远程网关】【局域网地址枚举与重定位监听】探测本机私网/Tailnet IPv4 地址，
//! 并在系统分配的 `0.0.0.0` 端口上启动轻量级重定位监听器（仅响应 `/api/v1/public-access/locate`）。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use crate::auth::AuthManager;

/// 枚举本机私网 IPv4（含 RFC1918 与 CGNAT/Tailscale `100.64.0.0/10`），最多返回 6 个去重地址。
///
/// 返回:
/// - 适合局域网扫码或重定位访问的本机私网 IPv4 字符串列表
pub fn enumerate_private_ipv4() -> Vec<String> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for iface in ifaces {
        if iface.is_loopback() {
            continue;
        }
        if let IpAddr::V4(v4) = iface.ip()
            && is_private_or_tailnet_v4(v4)
        {
            let text = v4.to_string();
            if !found.contains(&text) {
                found.push(text);
                if found.len() >= 6 {
                    break;
                }
            }
        }
    }
    found
}

/// 判断 IPv4 地址是否属于 RFC1918 私网或 CGNAT/Tailnet 网段。
pub fn is_private_or_tailnet_v4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 10
        || (a == 192 && b == 168)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 100 && (64..=127).contains(&b))
}

#[derive(Deserialize)]
struct LocateQuery {
    id: Option<String>,
    nonce: Option<String>,
}

/// 局域网重定位监听服务句柄（随主网关销毁自动停止）。
pub struct LanRelocateHandle {
    pub port: u16,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl LanRelocateHandle {
    /// 尝试在 `0.0.0.0:port` 启动仅响应 `/api/v1/public-access/locate` 的局域网重定位服务。
    /// 若端口被占用返回 `None`，不影响主网关运行。
    ///
    /// 参数:
    /// - `port`: 目标监听端口，传 `0` 表示由系统分配空闲端口
    /// - `auth`: 共享认证管理器
    ///
    /// 返回:
    /// - 绑定成功时返回 `Some(LanRelocateHandle)`
    pub async fn try_start(port: u16, auth: Arc<AuthManager>) -> Option<Self> {
        let addr = SocketAddr::from(([0, 0, 0, 0], port));
        let listener = TcpListener::bind(addr).await.ok()?;
        let bound_port = listener.local_addr().ok()?.port();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

        let app = Router::new()
            .route("/api/v1/public-access/locate", get(handle_locate))
            .with_state(auth);

        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await;
        });

        Some(Self {
            port: bound_port,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    /// 优雅停止局域网重定位监听。
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for LanRelocateHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn handle_locate(
    State(auth): State<Arc<AuthManager>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<LocateQuery>,
) -> Response {
    let ip_key = format!("locate:{}", peer.ip());
    if !auth.allow_rate(&ip_key, 30) || !auth.allow_rate("locate-global", 300) {
        return json_secure(
            StatusCode::TOO_MANY_REQUESTS,
            serde_json::json!({ "error": "请求过于频繁" }),
        );
    }
    let id = query.id.as_deref().unwrap_or("");
    let nonce = query.nonce.as_deref().unwrap_or("");
    if id.len() != 64 || !(16..=128).contains(&nonce.len()) {
        return json_secure(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "重定位查询参数无效" }),
        );
    }
    match auth.answer_lan_locate(id, nonce) {
        Some(resp) => json_secure(
            StatusCode::OK,
            serde_json::to_value(resp).unwrap_or_default(),
        ),
        None => json_secure(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "未找到匹配的已配对设备或公网地址" }),
        ),
    }
}

fn json_secure(status: StatusCode, body: serde_json::Value) -> Response {
    let mut resp = (status, Json(body)).into_response();
    let headers = resp.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}
