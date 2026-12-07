//! 【远程网关】【认证与配对协议】定义 5 分钟一次性 `#pair` 配对、桌面端人工审批、
//! 30 天逐设备 Token 签发与局域网 HMAC 重定位的数据传输结构。

use serde::{Deserialize, Serialize};

/// 配对客户端类型（决定凭据以 Bearer Token 还是 HttpOnly Cookie 下发）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PairClientType {
    /// 浏览器 H5 页面（`/m/`）
    Browser,
    /// 原生移动 App（Android / iOS）
    #[default]
    Native,
}

/// 单个待审批配对请求的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PendingPairStatus {
    /// 等待桌面端人工确认
    Pending,
    /// 桌面端已批准，允许手机换取设备 Token
    Approved,
    /// 桌面端已拒绝
    Rejected,
}

/// 移动端提交 `#pair` 秘密串发起配对申请的请求体。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairSubmitRequest {
    /// 二维码 `#pair=` 中包含的一次性秘密串
    pub secret: String,
    /// 移动端上报的设备名称（如 `Pixel 9`）
    #[serde(default)]
    pub name: Option<String>,
    /// 客户端形态（原生 App 或浏览器 H5）
    #[serde(default)]
    pub client_type: Option<PairClientType>,
}

/// 配对提交成功后返回给移动端的待认领凭证。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairSubmitResponse {
    /// 待审批记录 ID
    pub id: String,
    /// 仅当前客户端持有的换票秘密串（用于轮询 `/claim`）
    pub claim_secret: String,
    /// 过期时间戳（Unix 毫秒）
    pub expires_at: i64,
}

/// 移动端轮询桌面审批结果并换取长期凭据的请求体。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairClaimRequest {
    /// 待审批记录 ID
    pub id: String,
    /// 发起配对时返回的换票秘密串
    pub claim_secret: String,
}

/// 配对认领接口响应体。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairClaimResponse {
    /// 当前审批状态（`pending` / `approved` / `rejected`）
    pub status: PendingPairStatus,
    /// 原生客户端获批时签发的 30 天 Bearer Token（浏览器模式通过 Cookie 下发，此字段为空）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// 令牌类型（原生客户端固定为 `"Bearer"`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    /// 已签发设备唯一 ID
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// 凭据过期时间戳（Unix 毫秒）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

/// 凭据有效性探测响应体（`GET /api/v1/public-access/session`）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionAuthStatus {
    /// 当前请求携带的凭据是否有效
    pub authenticated: bool,
    /// 已认证设备的 ID
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// 已认证设备的展示名称
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    /// 凭据过期时间戳（Unix 毫秒）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

/// 面向桌面控制面展示的待审批配对项摘要。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPairView {
    /// 待审批记录 ID
    pub id: String,
    /// 申请配对的设备展示名称
    pub name: String,
    /// 客户端类型
    pub client_type: PairClientType,
    /// 过期时间戳（Unix 毫秒）
    pub expires_at: i64,
}

/// 面向桌面控制面展示的已配对设备摘要（不含令牌哈希或原文）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedDeviceView {
    /// 设备唯一 ID
    pub id: String,
    /// 设备名称
    pub name: String,
    /// 客户端类型
    pub client_type: PairClientType,
    /// 配对创建时间戳（Unix 毫秒）
    pub created_at: i64,
    /// 凭据过期时间戳（Unix 毫秒）
    pub expires_at: i64,
}

/// 桌面控制面请求生成一次性配对二维码后的响应体。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCodeIssued {
    /// 一次性配对秘密串
    pub secret: String,
    /// 完整配对链接（如 `https://xxx.trycloudflare.com/m/#pair=<secret>` 或局域网地址）
    pub pair_url: String,
    /// 局域网备用配对链接（若本机存在私网 IPv4）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_pair_url: Option<String>,
    /// 过期时间戳（Unix 毫秒）
    pub expires_at: i64,
}

/// 局域网重定位信息（已认证设备从 `/locator` 获取，供 Quick Tunnel 域名变更后自动找回）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanLocatorInfo {
    /// 局域网重定位监听端口（通常为网关端口 + 1）
    pub port: Option<u16>,
    /// 本机私网 IPv4 候选列表
    pub addresses: Vec<String>,
}

/// 局域网 `+1` 端口重定位接口响应体（含 HMAC-SHA256 证明）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanLocateResponse {
    /// 当前已验证可达的公网 HTTPS Origin
    pub url: String,
    /// 使用设备令牌哈希派生的 HMAC-SHA256 防伪签名
    pub mac: String,
}

/// 桌面控制面审批/拒绝/撤销操作的请求体。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceIdActionRequest {
    /// 目标待审批记录或已配对设备 ID
    pub id: String,
}
