//! 【远程网关】【网页托管】提供内嵌网页或外部站点，独立处理前端路由回退。

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;

use super::{ServerAppState, embedded, serve_static_file};

/// 【远程网关】【网页托管】无参数，返回复用业务网关安全响应头的静态路由。
pub(super) fn router() -> Router<Arc<ServerAppState>> {
    Router::new()
        .route("/favicon.ico", get(site_icon))
        .route("/web", get(|| async { Redirect::temporary("/web/") }))
        .route("/web/", get(serve_web))
        .route("/web/{*path}", get(serve_web))
}

/// 【远程网关】【站点图标】无参数，为网页和配对页返回内嵌的站点标识。
async fn site_icon() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "image/svg+xml")],
        include_str!("../../assets/brand.svg"),
    )
}

/// 【远程网关】【首页】无参数，返回工作台入口。
pub(super) async fn home() -> Redirect {
    Redirect::temporary("/web/")
}

/// 【远程网关】【网页托管】接收网关状态及可选资源路径，返回网页入口、资源或错误状态。
async fn serve_web(
    State(state): State<Arc<ServerAppState>>,
    path: Option<Path<String>>,
) -> Response {
    let relative = path.map(|Path(value)| value).unwrap_or_default();
    // 1. 限制网页目录在配置的静态根目录内，保持移动端入口独立
    let Some(root) = state
        .h5_dir
        .as_ref()
        .and_then(|dir| dir.canonicalize().ok())
    else {
        return embedded::serve("web", &relative).await;
    };
    let Ok(web) = root.join("web").canonicalize() else {
        return embedded::serve("web", &relative).await;
    };
    if !web.join("index.html").is_file() {
        return embedded::serve("web", &relative).await;
    }
    if !web.starts_with(&root) || web == root {
        return StatusCode::NOT_FOUND.into_response();
    }
    // 2. 使用与移动端相同的文件边界检查和 MIME 处理
    if std::path::Path::new(&relative)
        .components()
        .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if relative.starts_with("assets/") && !web.join(&relative).is_file() {
        return StatusCode::NOT_FOUND.into_response();
    }
    serve_static_file(web, &relative).await
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use crate::auth::mac::random_secret;
    use crate::{SaiServerConfig, SaiServerHandle};

    /// 【远程网关】【网页托管】无参数，验证双入口、历史路由回退、资源类型与配对边界，无返回值。
    #[tokio::test]
    async fn serves_web_and_mobile_independently() {
        // 1. 使用隔离目录和随机回环端口，不读写本机配对信息
        let tmp = std::env::temp_dir().join(format!("sai_web_{}", random_secret(6)));
        let site = tmp.join("site");
        std::fs::create_dir_all(site.join("web/assets")).unwrap();
        std::fs::write(site.join("index.html"), "mobile").unwrap();
        std::fs::write(site.join("web/index.html"), "web").unwrap();
        std::fs::write(site.join("web/assets/app.css"), "body{}").unwrap();
        let server = SaiServerHandle::start(SaiServerConfig {
            bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
            enable_lan_relocate: false,
            write_lock_file: false,
            device_store_path: Some(tmp.join("devices.json")),
            personal_root: Some(tmp.join("personal")),
            h5_dir: Some(site),
            default_cwd: tmp.clone(),
            ..SaiServerConfig::default()
        })
        .await
        .unwrap();
        // 2. 验证两个站点深链接互不影响，静态资源附带网关统一安全头
        let base = format!("http://127.0.0.1:{}", server.gateway_port());
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (path, text) in [
            ("/", "web"),
            ("/web", "web"),
            ("/web/bots/demo", "web"),
            ("/web/sessions", "web"),
            ("/m/", "mobile"),
            ("/m/other", "mobile"),
        ] {
            let response = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(response.text().await.unwrap(), text);
        }
        let icon = client
            .get(format!("{base}/favicon.ico"))
            .send()
            .await
            .unwrap();
        assert_eq!(icon.status(), 200);
        assert_eq!(icon.headers()["content-type"], "image/svg+xml");
        assert!(icon.text().await.unwrap().starts_with("<svg"));
        let css = client
            .get(format!("{base}/web/assets/app.css"))
            .send()
            .await
            .unwrap();
        assert_eq!(css.headers()["content-type"], "text/css");
        assert_eq!(css.headers()["x-content-type-options"], "nosniff");
        assert_eq!(css.text().await.unwrap(), "body{}");
        // 3. 缺失资源不返回页面，静态站点不授予业务访问权
        for (path, code) in [
            ("/web/assets/missing.js", 404),
            ("/web/assets/..%2F..%2Findex.html", 403),
            ("/api/v1/bots", 401),
            ("/api/v1/control/status", 404),
        ] {
            let response = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(response.status().as_u16(), code);
        }
        server.shutdown().await;
        std::fs::remove_dir_all(tmp).unwrap();
    }

    /// 【远程网关】【内嵌站点】无参数，验证默认启动时两个站点及其脚本均可访问，无返回值。
    #[tokio::test]
    async fn serves_bundled_sites_without_static_directory() {
        let tmp = std::env::temp_dir().join(format!("sai_embedded_{}", random_secret(6)));
        std::fs::create_dir_all(&tmp).unwrap();
        let server = SaiServerHandle::start(SaiServerConfig {
            bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
            enable_lan_relocate: false,
            write_lock_file: false,
            device_store_path: Some(tmp.join("devices.json")),
            personal_root: Some(tmp.join("personal")),
            default_cwd: tmp.clone(),
            ..SaiServerConfig::default()
        })
        .await
        .unwrap();
        let base = format!("http://127.0.0.1:{}", server.gateway_port());
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        // 【远程网关】【本机配对】直接访问签发的链接，不改写主机名或端口
        let issued = server.issue_pairing();
        assert!(server.status().lan_urls.is_empty());
        assert!(issued.lan_pair_url.is_none());
        assert!(issued.pair_url.starts_with(&format!("{base}/m/#pair=")));
        let page = client.get(&issued.pair_url).send().await.unwrap();
        assert_eq!(page.status(), 200);
        assert!(page.text().await.unwrap().contains("/m/_expo/"));
        for (path, prefix) in [
            ("/", "/web/assets/"),
            ("/web/bots/a.b", "/web/assets/"),
            ("/m/pair", "/m/_expo/"),
        ] {
            let page = client.get(format!("{base}{path}")).send().await.unwrap();
            let html = page.text().await.unwrap();
            let script = html
                .split('"')
                .find(|part| part.starts_with(prefix) && part.ends_with(".js"))
                .unwrap();
            let asset = client.get(format!("{base}{script}")).send().await.unwrap();
            assert_eq!(asset.status(), 200);
            assert!(
                asset.headers()["content-type"]
                    .to_str()
                    .unwrap()
                    .contains("javascript")
            );
            assert!(!asset.bytes().await.unwrap().is_empty());
        }
        for path in ["/web/assets/missing.js", "/m/_expo/missing.js"] {
            let response = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(response.status(), 404);
        }
        server.shutdown().await;
        std::fs::remove_dir_all(tmp).unwrap();
    }
}
