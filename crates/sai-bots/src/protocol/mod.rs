//! 【远程网关】【线协议定义】统一导出 REST DTO、认证配对载荷与可续传 WebSocket 帧模型。

pub mod auth;
pub mod dto;
pub mod host_bridge;
pub mod stream;

/// 远程协议版本号。
pub const PROTOCOL_VERSION: u32 = 1;

/// 原生移动端 Bearer Token 固定前缀，避免与浏览器 Cookie 凭据混用。
pub const NATIVE_TOKEN_PREFIX: &str = "native_";

/// 浏览器 H5 配对会话 Cookie 名称（严格绑定 HTTPS Host 前缀）。
pub const BROWSER_SESSION_COOKIE: &str = "__Host-sai-remote";

/// 本机回环网页 API 会话 Cookie 名称（路径限定 /api/v1，仅同源 HttpOnly）。
pub const LOCAL_SESSION_COOKIE_API: &str = "sai_bots_local_api";

/// 本机回环网页 WebSocket 会话 Cookie 名称（路径限定 /ws/v1，仅同源 HttpOnly）。
pub const LOCAL_SESSION_COOKIE_WS: &str = "sai_bots_local_ws";

/// 一次性配对码有效期（5 分钟，单位毫秒）。
pub const PAIR_TTL_MS: i64 = 5 * 60 * 1000;

/// 已配对设备凭据有效期（30 天，单位毫秒）。
pub const DEVICE_SESSION_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
