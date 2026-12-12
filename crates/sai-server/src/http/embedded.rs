//! 【远程网关】【资源托管】按站点隔离内嵌资源，首次请求时解压到内存。

use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Component, Path};

use axum::body::Bytes;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use flate2::read::GzDecoder;
use tokio::sync::OnceCell;

type Assets = HashMap<String, Bytes>;
static FILES: OnceCell<Assets> = OnceCell::const_new();

/// 【远程网关】【资源加载】无参数，返回按站点路径索引的静态文件或读取错误。
fn load() -> io::Result<Assets> {
    let archive = include_bytes!("../../assets/sites.tar.gz");
    let mut files = Assets::new();
    for entry in tar::Archive::new(GzDecoder::new(&archive[..])).entries()? {
        let mut entry = entry?;
        if entry.header().entry_type().is_file() {
            let mut data = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut data)?;
            files.insert(entry.path()?.to_string_lossy().into_owned(), data.into());
        }
    }
    Ok(files)
}

/// 【远程网关】【静态响应】接收站点名和相对路径，返回资源、前端路由入口或错误状态。
pub(super) async fn serve(site: &str, relative: &str) -> Response {
    // 1. 【远程网关】【路径校验】拒绝跨目录访问，缺失的脚本和样式不回退到 HTML
    let path = Path::new(relative);
    if path
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    // 2. 【远程网关】【资源缓存】解压工作移至阻塞线程，后续响应共享文件内容
    let Ok(files) = FILES
        .get_or_try_init(|| async { tokio::task::spawn_blocking(load).await? })
        .await
    else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let name = if files.contains_key(&format!("{site}/{relative}")) {
        relative
    } else if path.starts_with("assets") || path.starts_with("_expo") {
        return StatusCode::NOT_FOUND.into_response();
    } else {
        "index.html"
    };
    let Some(bytes) = files.get(&format!("{site}/{name}")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = mime_guess::from_path(name).first_or_octet_stream();
    ([(header::CONTENT_TYPE, mime.as_ref())], bytes.clone()).into_response()
}
