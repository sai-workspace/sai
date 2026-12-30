//! 【远程网关】【鉴权管理器】整合本机会话设备哈希存储、滑动窗口速率限制、
//! Bearer/Cookie 认证校验与本机控制令牌。

pub mod mac;
pub mod store;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::Result;
use chrono::Utc;

use crate::protocol::auth::{PairClientType, PairedDeviceView, PendingPairView};
use crate::protocol::{
    DEVICE_SESSION_TTL_MS, LOCAL_SESSION_COOKIE_API, LOCAL_SESSION_COOKIE_WS, NATIVE_TOKEN_PREFIX,
};

use self::mac::{ct_eq, random_secret, sha256_hex};
use self::store::{DeviceStore, StoredDevice};

/// 单分钟滑动窗口限流计数器。
#[derive(Debug, Clone)]
struct RateBucket {
    window_start_ms: i64,
    count: u32,
}

/// 认证通过后的请求调用方身份。
#[derive(Debug, Clone)]
pub struct AuthenticatedCaller {
    /// 设备 ID（本机控制令牌调用时为 `"local-control"`）
    pub device_id: String,
    /// 设备展示名
    pub device_name: String,
    /// 客户端形态
    pub client_type: PairClientType,
    /// 过期时间戳（Unix 毫秒）
    pub expires_at: i64,
    /// 是否为本机控制令牌（用于 `sai --attach` / 桌面端控制面）
    pub is_local_control: bool,
}

/// 认证内部可变状态（由单一短临界区 `Mutex` 保护）。
struct AuthInner {
    store: DeviceStore,
    rates: HashMap<String, RateBucket>,
}

/// 线程安全的远程认证、配对与限流管理器。
pub struct AuthManager {
    /// 每次启动生成的本机控制令牌（仅保存在进程内存与 0600 `server.lock`）
    local_control_token: String,
    /// 本次网关运行的随机实例 ID（用于 `/health` 验证公网隧道指向本机）
    gateway_id: String,
    inner: Mutex<AuthInner>,
}

impl AuthManager {
    /// 初始化认证管理器并加载持久化设备存储。
    ///
    /// 参数:
    /// - `store_path`: `devices.json` 存储路径
    ///
    /// 返回:
    /// - 初始化完成的 `AuthManager`
    pub fn load(store_path: PathBuf) -> Result<Self> {
        let store = DeviceStore::load(store_path)?;
        Ok(Self {
            local_control_token: random_secret(32),
            gateway_id: random_secret(24),
            inner: Mutex::new(AuthInner {
                store,
                rates: HashMap::new(),
            }),
        })
    }

    /// 返回当前本机控制令牌（仅供本机回环控制面与 `sai --attach` 使用）。
    pub fn local_control_token(&self) -> &str {
        &self.local_control_token
    }

    /// 返回当前网关运行实例唯一标识。
    pub fn gateway_id(&self) -> &str {
        &self.gateway_id
    }

    /// 校验调用方是否提供了有效的本机控制令牌（支持 `Authorization: Bearer <token>` 或 `X-Sai-Control-Token`）。
    ///
    /// 参数:
    /// - `auth_header`: 可选 `Authorization` 请求头
    /// - `control_header`: 可选 `X-Sai-Control-Token` 请求头
    ///
    /// 返回:
    /// - 校验通过返回 `true`
    pub fn verify_local_control(
        &self,
        auth_header: Option<&str>,
        control_header: Option<&str>,
    ) -> bool {
        if let Some(tok) = control_header
            && ct_eq(tok.trim(), &self.local_control_token)
        {
            return true;
        }
        if let Some(auth) = auth_header
            && let Some(bearer) = auth.strip_prefix("Bearer ")
            && ct_eq(bearer.trim(), &self.local_control_token)
        {
            return true;
        }
        false
    }

    /// 检查给定限流键在 60 秒窗口内是否仍允许放行。
    ///
    /// 参数:
    /// - `key`: 限流维度键（如 `pair-attempts`、`api:<device_id>`、`locate:<ip>`）
    /// - `limit`: 60 秒内最大请求次数
    ///
    /// 返回:
    /// - 未超限返回 `true`，触发限流返回 `false`
    pub fn allow_rate(&self, key: &str, limit: u32) -> bool {
        let now = now_ms();
        let mut guard = self.inner.lock().expect("AuthManager 锁中毒");
        let bucket = guard.rates.entry(key.to_owned()).or_insert(RateBucket {
            window_start_ms: now,
            count: 0,
        });
        if now - bucket.window_start_ms >= 60_000 {
            bucket.window_start_ms = now;
            bucket.count = 1;
            true
        } else {
            bucket.count = bucket.count.saturating_add(1);
            bucket.count <= limit
        }
    }

    /// 按设备 ID 撤销已配对设备。
    ///
    /// 参数:
    /// - `device_id`: 目标设备 ID
    ///
    /// 返回:
    /// - 是否确实移除了该设备
    pub fn revoke_device(&self, device_id: &str) -> Result<bool> {
        let mut guard = self.inner.lock().expect("AuthManager 锁中毒");
        guard.store.revoke_device(device_id)
    }

    /// 为本机网页登录签发浏览器设备会话，返回明文 Cookie Token 与设备 ID。
    ///
    /// 参数:
    /// - `name`: 设备展示名称
    ///
    /// 返回:
    /// - `(Cookie Token, 设备 ID)`；磁盘仅保存 Token 哈希
    pub fn issue_local_browser_session(&self, name: &str) -> Result<(String, String)> {
        let now = now_ms();
        let token = random_secret(32);
        let pending = random_secret(6);
        let device = StoredDevice {
            id: format!("web-{pending}"),
            name: name.to_owned(),
            client_type: PairClientType::Browser,
            created_at: now,
            expires_at: now + DEVICE_SESSION_TTL_MS,
            token_hash: sha256_hex(&token),
        };
        let device_id = device.id.clone();
        let mut guard = self.inner.lock().expect("AuthManager 锁中毒");
        guard.store.prune_expired(now);
        guard.store.insert_device(device)?;
        Ok((token, device_id))
    }

    /// 清理过期设备与限流桶，返回本次过期的设备 ID 列表（供上层强断其可续传流）。
    pub fn prune_and_collect_expired(&self) -> Vec<String> {
        let now = now_ms();
        let mut guard = self.inner.lock().expect("AuthManager 锁中毒");
        guard.rates.retain(|_, b| now - b.window_start_ms < 60_000);
        guard.store.prune_expired(now)
    }

    /// 从 HTTP/WS 请求头解析并校验调用方身份（支持本机控制令牌、原生 Bearer 与浏览器 Cookie）。
    /// 原生端若携带 `Authorization` 头但无效，绝不静默回退到 Cookie。
    ///
    /// 参数:
    /// - `auth_header`: `Authorization` 请求头
    /// - `cookie_header`: `Cookie` 请求头
    /// - `allow_local_control`: 是否放行本机控制令牌（用于 `sai --attach` 复用业务流）
    ///
    /// 返回:
    /// - 认证成功返回 `Some(AuthenticatedCaller)`
    pub fn authenticate(
        &self,
        auth_header: Option<&str>,
        cookie_header: Option<&str>,
        allow_local_control: bool,
    ) -> Option<AuthenticatedCaller> {
        // 1. 优先识别显式 Authorization Header
        if let Some(raw_auth) = auth_header {
            let token = raw_auth.strip_prefix("Bearer ")?.trim();
            if token.is_empty() || token.len() > 256 {
                return None;
            }
            if allow_local_control && ct_eq(token, &self.local_control_token) {
                return Some(AuthenticatedCaller {
                    device_id: "local-control".to_owned(),
                    device_name: "Local Attach".to_owned(),
                    client_type: PairClientType::Native,
                    expires_at: i64::MAX,
                    is_local_control: true,
                });
            }
            if !token.starts_with(NATIVE_TOKEN_PREFIX) {
                return None;
            }
            return self.match_device_token(token, PairClientType::Native);
        }

        // 2. 无 Authorization 头时，仅接受本机登录专用 HttpOnly Cookie，拒绝旧远程 Cookie 与原生前缀
        let raw_cookie = cookie_header?;
        let token = extract_cookie(raw_cookie, LOCAL_SESSION_COOKIE_API)
            .or_else(|| extract_cookie(raw_cookie, LOCAL_SESSION_COOKIE_WS))?;
        if token.starts_with(NATIVE_TOKEN_PREFIX) || token.len() > 256 {
            return None;
        }
        self.match_device_token(token, PairClientType::Browser)
    }

    /// 校验给定设备 ID 当前是否仍然有效（未被撤销且未过期）。
    pub fn is_device_active(&self, device_id: &str) -> bool {
        if device_id == "local-control" {
            return true;
        }
        let now = now_ms();
        let guard = self.inner.lock().expect("AuthManager 锁中毒");
        guard
            .store
            .devices()
            .iter()
            .any(|d| d.id == device_id && d.expires_at > now)
    }

    /// 导出待审批列表、已配对设备列表以及当前活跃配对码信息（供状态快照使用）。
    pub fn snapshot_views(
        &self,
    ) -> (
        Vec<PendingPairView>,
        Vec<PairedDeviceView>,
        Option<i64>,
        Option<String>,
    ) {
        let now = now_ms();
        let mut guard = self.inner.lock().expect("AuthManager 锁中毒");
        guard.store.prune_expired(now);
        let devices = guard
            .store
            .devices()
            .iter()
            .map(StoredDevice::to_view)
            .collect();
        (Vec::new(), devices, None, None)
    }

    fn match_device_token(
        &self,
        token: &str,
        expected_client: PairClientType,
    ) -> Option<AuthenticatedCaller> {
        let now = now_ms();
        let digest = sha256_hex(token);
        let guard = self.inner.lock().expect("AuthManager 锁中毒");
        let device = guard.store.devices().iter().find(|d| {
            d.expires_at > now && d.client_type == expected_client && ct_eq(&d.token_hash, &digest)
        })?;
        Some(AuthenticatedCaller {
            device_id: device.id.clone(),
            device_name: device.name.clone(),
            client_type: device.client_type,
            expires_at: device.expires_at,
            is_local_control: false,
        })
    }
}

/// 从 `Cookie` 头字符串中提取指定名称的 Cookie 值。
fn extract_cookie<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    for part in header.split(';') {
        let trimmed = part.trim();
        if let Some(rest) = trimmed.strip_prefix(name)
            && let Some(val) = rest.strip_prefix('=')
        {
            return Some(val.trim());
        }
    }
    None
}

/// 返回当前 Unix 毫秒时间戳。
pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}
