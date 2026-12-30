//! 【本机 Bot 服务】【Web 静态托管】复用仓库已构建的 apps/web/dist 静态文件。

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};

use super::{ServerAppState, serve_static_file};

/// 站点图标使用内联 SVG，不携带二进制资源。
pub(super) async fn site_icon() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "image/svg+xml")],
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="32" height="32" rx="8" fill="#0f172a"/><circle cx="16" cy="16" r="6" fill="#e2e8f0"/></svg>"##,
    )
}

/// 首页重定向到 Web 工作台入口。
pub(super) async fn home() -> Redirect {
    Redirect::temporary("/web/")
}

/// 托管 Web 入口及前端路由回退。
pub(super) async fn serve_web(
    State(state): State<Arc<ServerAppState>>,
    path: Option<Path<String>>,
) -> Response {
    let relative = path.map(|Path(value)| value).unwrap_or_default();
    // 1. 定位 apps/web/dist/web 静态根目录
    let Some(root) = state
        .static_root
        .as_ref()
        .and_then(|dir| crate::usable_web_root(dir))
    else {
        return super::json_error(StatusCode::NOT_FOUND, crate::WEB_BUILD_HINT);
    };
    let Ok(web) = root.join("web").canonicalize() else {
        return super::json_error(StatusCode::NOT_FOUND, crate::WEB_BUILD_HINT);
    };
    if !web.starts_with(&root) || web == root || !web.join("index.html").is_file() {
        return super::json_error(StatusCode::NOT_FOUND, crate::WEB_BUILD_HINT);
    }
    // 2. 交给统一的文件边界检查和 MIME 处理
    serve_static_file(web, &relative).await
}
