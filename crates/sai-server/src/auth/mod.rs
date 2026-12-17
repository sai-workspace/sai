//! 【远程网关】【鉴权管理器】整合已配对设备哈希存储、5 分钟一次性配对状态机、
//! 滑动窗口速率限制、Bearer/Cookie 认证校验、局域网 HMAC 重定位验证与本机控制令牌。

pub mod mac;
pub mod pairing;
pub mod store;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::Result;
use chrono::Utc;

use crate::protocol::auth::{
    LanLocateResponse, PairClaimRequest, PairClientType, PairSubmitRequest, PairSubmitResponse,
    PairedDeviceView, PairingCodeIssued, PendingPairView,
};
use crate::protocol::dto::HostOriginAnnouncement;
use crate::protocol::{BROWSER_SESSION_COOKIE, NATIVE_TOKEN_PREFIX};

use self::mac::{
    ct_eq, device_mac, locate_mac_message, origin_update_mac_message, random_secret, sha256_hex,
};
use self::pairing::{ClaimOutcome, PairingError, PairingStateMachine};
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
    pairing: PairingStateMachine,
    rates: HashMap<String, RateBucket>,
    verified_public_url: Option<String>,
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
                pairing: PairingStateMachine::default(),
                rates: HashMap::new(),
                verified_public_url: None,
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

    /// 签发新的 5 分钟一次性配对码与二维码 URL。
    ///
    /// 参数:
    /// - `primary_origin`: 首选连接 Origin（公网优先，缺省回退局域网）
    /// - `lan_origin`: 局域网备用 Origin
    ///
    /// 返回:
    /// - 含秘密串、完整链接与过期时刻的 `PairingCodeIssued`
    pub fn issue_pairing_code(
        &self,
        primary_origin: &str,
        lan_origin: Option<&str>,
    ) -> PairingCodeIssued {
        let now = now_ms();
        let mut guard = self.inner.lock().expect("AuthManager 锁中毒");
        let (secret, code) = guard.pairing.issue_code(primary_origin, lan_origin, now);
        PairingCodeIssued {
            secret,
            pair_url: code.pair_url,
            lan_pair_url: code.lan_pair_url,
            expires_at: code.expires_at,
        }
    }

    /// 处理移动端提交的 `#pair` 配对请求。
    pub fn submit_pair(&self, req: &PairSubmitRequest) -> Result<PairSubmitResponse, PairingError> {
        let now = now_ms();
        let mut guard = self.inner.lock().expect("AuthManager 锁中毒");
        guard.store.prune_expired(now);
        let existing_count = guard.store.devices().len();
        guard.pairing.submit(
            req.secret.trim(),
            req.name.as_deref(),
            req.client_type.unwrap_or(PairClientType::Native),
            existing_count,
            now,
        )
    }

    /// 桌面端人工批准或拒绝待审批请求。
    pub fn decide_pair(&self, id: &str, approve: bool) -> Result<(), PairingError> {
        let now = now_ms();
        let mut guard = self.inner.lock().expect("AuthManager 锁中毒");
        guard.pairing.decide(id, approve, now)
    }

    /// 移动端轮询审批并换取 30 天设备 Token；若获批则同步原子持久化 SHA-256 哈希。
    pub fn claim_pair(&self, req: &PairClaimRequest) -> Result<ClaimOutcome, PairingError> {
        let now = now_ms();
        let mut guard = self.inner.lock().expect("AuthManager 锁中毒");
        let outcome = guard
            .pairing
            .claim(req.id.trim(), req.claim_secret.trim(), now)?;
        if let Some(device) = &outcome.new_device {
            guard
                .store
                .insert_device(device.clone())
                .map_err(|_| PairingError::LimitReached("持久化设备存储失败"))?;
        }
        Ok(outcome)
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

    /// 清理过期设备与限流桶，返回本次过期的设备 ID 列表（供上层强断其可续传流）。
    pub fn prune_and_collect_expired(&self) -> Vec<String> {
        let now = now_ms();
        let mut guard = self.inner.lock().expect("AuthManager 锁中毒");
        guard.rates.retain(|_, b| now - b.window_start_ms < 60_000);
        guard.pairing.prune(now);
        guard.store.prune_expired(now)
    }

    /// 清空未完成的配对码与审批队列（用于隧道重启或公网 Origin 变更）。
    pub fn reset_pending_pairings(&self) {
        let mut guard = self.inner.lock().expect("AuthManager 锁中毒");
        guard.pairing.clear_all();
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

        // 2. 无 Authorization 头时，再检查浏览器 H5 HttpOnly Cookie（且拒绝原生前缀混用）
        let raw_cookie = cookie_header?;
        let token = extract_cookie(raw_cookie, BROWSER_SESSION_COOKIE)?;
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

    /// 记录经 `/health` 验证可达的公网 Origin；若与上次广播地址不同，为所有已配对设备生成 HMAC 签名通告。
    ///
    /// 参数:
    /// - `origin`: 新的公网 HTTPS Origin
    ///
    /// 返回:
    /// - `(device_id, HostOriginAnnouncement)` 列表（若地址未变则返回空列表）
    pub fn confirm_verified_public_origin(
        &self,
        origin: &str,
    ) -> Vec<(String, HostOriginAnnouncement)> {
        let now = now_ms();
        let mut guard = self.inner.lock().expect("AuthManager 锁中毒");
        guard.verified_public_url = Some(origin.to_owned());
        let previous = guard.store.last_public_url().map(str::to_owned);
        if previous.as_deref() == Some(origin) {
            return Vec::new();
        }
        let _ = guard.store.set_last_public_url(origin.to_owned());
        if previous.is_none() {
            return Vec::new();
        }
        let msg = origin_update_mac_message(origin);
        guard
            .store
            .devices()
            .iter()
            .filter(|d| d.expires_at > now)
            .map(|d| {
                (
                    d.id.clone(),
                    HostOriginAnnouncement {
                        url: origin.to_owned(),
                        mac: device_mac(&d.token_hash, &msg),
                    },
                )
            })
            .collect()
    }

    /// 响应局域网 `+1` 端口的公网地址重定位查询（不传输明文 Token）。
    ///
    /// 参数:
    /// - `id_hash`: 客户端提交的 `sha256_hex(sha256_hex(token))`
    /// - `nonce`: 防重放随机串（16..=128 字符）
    ///
    /// 返回:
    /// - 命中已配对设备且存在已验证公网地址时返回 `Some(LanLocateResponse)`
    pub fn answer_lan_locate(&self, id_hash: &str, nonce: &str) -> Option<LanLocateResponse> {
        if id_hash.len() != 64 || !(16..=128).contains(&nonce.len()) {
            return None;
        }
        let now = now_ms();
        let guard = self.inner.lock().expect("AuthManager 锁中毒");
        let public_url = guard.verified_public_url.as_deref()?;
        let device = guard
            .store
            .devices()
            .iter()
            .find(|d| d.expires_at > now && ct_eq(&sha256_hex(&d.token_hash), id_hash))?;
        let mac = device_mac(&device.token_hash, &locate_mac_message(nonce, public_url));
        Some(LanLocateResponse {
            url: public_url.to_owned(),
            mac,
        })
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
        guard.pairing.prune(now);
        guard.store.prune_expired(now);
        let pending = guard.pairing.pending_views(now);
        let devices = guard
            .store
            .devices()
            .iter()
            .map(StoredDevice::to_view)
            .collect();
        let active_exp = guard.pairing.active_code(now).map(|c| c.expires_at);
        let active_url = guard.pairing.active_code(now).map(|c| c.pair_url.clone());
        (pending, devices, active_exp, active_url)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authenticates_native_bearer_and_answers_lan_locate_with_hmac() {
        let dir = std::env::temp_dir().join(format!("sai_auth_mgr_{}", random_secret(6)));
        let mgr = AuthManager::load(dir.join("devices.json")).expect("初始化 AuthManager 失败");

        let issued = mgr.issue_pairing_code("https://sai-demo.trycloudflare.com", None);
        let sub = mgr
            .submit_pair(&PairSubmitRequest {
                secret: issued.secret,
                name: Some("OnePlus 13".into()),
                client_type: Some(PairClientType::Native),
            })
            .expect("提交配对失败");
        mgr.decide_pair(&sub.id, true).expect("批准失败");
        let claimed = mgr
            .claim_pair(&PairClaimRequest {
                id: sub.id,
                claim_secret: sub.claim_secret,
            })
            .expect("认领失败");
        let token = claimed.response.token.expect("应返回 Bearer Token");

        // 原生认证通过
        let caller = mgr
            .authenticate(Some(&format!("Bearer {token}")), None, false)
            .expect("Bearer 认证应通过");
        assert_eq!(caller.device_name, "OnePlus 13");

        // 公网验证后，LAN 重定位返回合法 HMAC 签名
        let _ = mgr.confirm_verified_public_origin("https://sai-demo.trycloudflare.com");
        let token_hash = sha256_hex(&token);
        let id_hash = sha256_hex(&token_hash);
        let nonce = "nonce_1234567890abcdef";
        let located = mgr
            .answer_lan_locate(&id_hash, nonce)
            .expect("LAN 重定位应命中设备");
        assert_eq!(located.url, "https://sai-demo.trycloudflare.com");
        assert_eq!(
            located.mac,
            device_mac(&token_hash, &locate_mac_message(nonce, &located.url))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
