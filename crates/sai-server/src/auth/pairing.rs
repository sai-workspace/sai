//! 【远程网关】【一次性配对状态机】实现 5 分钟一次性 `#pair` 配对码签发、
//! 移动端提交申请、桌面端人工批准/拒绝，以及获批后签发 30 天逐设备 Token。

use std::collections::HashMap;

use crate::protocol::auth::{
    PairClaimResponse, PairClientType, PairSubmitResponse, PendingPairStatus, PendingPairView,
};
use crate::protocol::{DEVICE_SESSION_TTL_MS, NATIVE_TOKEN_PREFIX, PAIR_TTL_MS};

use super::mac::{ct_eq, random_secret, sha256_hex};
use super::store::StoredDevice;

/// 同一时刻允许积压的最大待审批请求数量，防止恶意刷屏。
const MAX_PENDING_PAIRS: usize = 8;

/// 单台电脑最多同时保留的已配对设备上限。
pub const MAX_PAIRED_DEVICES: usize = 32;

/// 当前生效的一次性配对码状态（内存中仅存摘要与展示用原串过期时刻）。
#[derive(Debug, Clone)]
pub struct ActivePairingCode {
    /// 一次性配对码的 SHA-256 哈希
    pub secret_hash: String,
    /// 供桌面端重新展示二维码的完整配对链接
    pub pair_url: String,
    /// 局域网备用配对链接
    pub lan_pair_url: Option<String>,
    /// 过期时间戳（Unix 毫秒）
    pub expires_at: i64,
}

/// 单条等待桌面端审批的配对申请。
#[derive(Debug, Clone)]
pub struct PendingPairEntry {
    pub id: String,
    pub name: String,
    pub client_type: PairClientType,
    pub claim_hash: String,
    pub status: PendingPairStatus,
    pub expires_at: i64,
}

impl PendingPairEntry {
    /// 转为桌面展示视图。
    pub fn to_view(&self) -> PendingPairView {
        PendingPairView {
            id: self.id.clone(),
            name: self.name.clone(),
            client_type: self.client_type,
            expires_at: self.expires_at,
        }
    }
}

/// 配对认领成功时的内部结果（包含新签发的明文 Token 与待落盘的哈希记录）。
#[derive(Debug, Clone)]
pub struct ClaimOutcome {
    /// 返回给客户端的响应体（原生客户端含 Bearer Token，浏览器不含）
    pub response: PairClaimResponse,
    /// 仅在浏览器获批时返回需要写入 HttpOnly Cookie 的明文 Token
    pub browser_cookie_token: Option<String>,
    /// 获批时生成的新设备持久化记录（仅含 SHA-256）
    pub new_device: Option<StoredDevice>,
}

/// 配对流程错误分类（用于映射精确 HTTP 状态码）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingError {
    /// 配对码或认领凭证无效/已过期（HTTP 401）
    Unauthorized(&'static str),
    /// 目标待审批记录不存在或已被消费（HTTP 404）
    NotFound(&'static str),
    /// 设备或待审批队列达到上限（HTTP 429）
    LimitReached(&'static str),
}

/// 内存态配对状态机（不直接做文件 IO，由 `AuthManager` 负责与 `DeviceStore` 协同）。
#[derive(Debug, Default)]
pub struct PairingStateMachine {
    active_code: Option<ActivePairingCode>,
    pending: HashMap<String, PendingPairEntry>,
}

impl PairingStateMachine {
    /// 签发一个新的 5 分钟一次性配对码（覆盖旧的未使用配对码）。
    ///
    /// 参数:
    /// - `primary_origin`: 优先用于生成二维码的 Origin（公网优先，缺省回退局域网）
    /// - `lan_origin`: 可选局域网 Origin（用于备用扫码）
    /// - `now_ms`: 当前 Unix 毫秒时间戳
    ///
    /// 返回:
    /// - `(一次性原串, ActivePairingCode)`
    pub fn issue_code(
        &mut self,
        primary_origin: &str,
        lan_origin: Option<&str>,
        now_ms: i64,
    ) -> (String, ActivePairingCode) {
        let secret = random_secret(32);
        let expires_at = now_ms + PAIR_TTL_MS;
        let base = primary_origin.trim_end_matches('/');
        let pair_url = format!("{base}/m/#pair={secret}");
        let lan_pair_url = lan_origin
            .map(|o| format!("{}/m/#pair={secret}", o.trim_end_matches('/')))
            .filter(|u| u != &pair_url);
        let code = ActivePairingCode {
            secret_hash: sha256_hex(&secret),
            pair_url,
            lan_pair_url,
            expires_at,
        };
        self.active_code = Some(code.clone());
        (secret, code)
    }

    /// 返回当前未过期的配对码元信息。
    pub fn active_code(&self, now_ms: i64) -> Option<&ActivePairingCode> {
        self.active_code.as_ref().filter(|c| c.expires_at > now_ms)
    }

    /// 清空当前一次性配对码与所有未完成审批（例如公网 Origin 变更或关闭远程访问时）。
    pub fn clear_all(&mut self) {
        self.active_code = None;
        self.pending.clear();
    }

    /// 清理所有已过期的配对码与待审批记录。
    pub fn prune(&mut self, now_ms: i64) {
        if let Some(code) = &self.active_code
            && code.expires_at <= now_ms
        {
            self.active_code = None;
        }
        self.pending.retain(|_, entry| entry.expires_at > now_ms);
    }

    /// 返回当前仍处于 `pending` 状态的审批列表。
    pub fn pending_views(&self, now_ms: i64) -> Vec<PendingPairView> {
        let mut out: Vec<PendingPairView> = self
            .pending
            .values()
            .filter(|p| p.status == PendingPairStatus::Pending && p.expires_at > now_ms)
            .map(PendingPairEntry::to_view)
            .collect();
        out.sort_by_key(|p| p.expires_at);
        out
    }

    /// 移动端提交一次性 `#pair` 秘密串，消费该配对码并生成待桌面审批项。
    ///
    /// 参数:
    /// - `secret`: 二维码 `#pair` 秘密串
    /// - `raw_name`: 设备显示名
    /// - `client_type`: 客户端形态（原生或浏览器）
    /// - `existing_device_count`: 当前已配对设备数
    /// - `now_ms`: 当前 Unix 毫秒时间戳
    ///
    /// 返回:
    /// - 成功时返回 `{ id, claim_secret, expires_at }`
    pub fn submit(
        &mut self,
        secret: &str,
        raw_name: Option<&str>,
        client_type: PairClientType,
        existing_device_count: usize,
        now_ms: i64,
    ) -> Result<PairSubmitResponse, PairingError> {
        self.prune(now_ms);
        // 1. 常量时间校验一次性配对码及其有效期
        let Some(code) = &self.active_code else {
            return Err(PairingError::Unauthorized("配对码不存在或已过期"));
        };
        if code.expires_at <= now_ms || !ct_eq(&sha256_hex(secret), &code.secret_hash) {
            return Err(PairingError::Unauthorized("配对码无效或已过期"));
        }
        if existing_device_count >= MAX_PAIRED_DEVICES || self.pending.len() >= MAX_PENDING_PAIRS {
            return Err(PairingError::LimitReached("已配对设备或待审批请求达到上限"));
        }

        // 2. 一次性消费配对码，防止同一二维码被二次提交
        let expires_at = code.expires_at;
        self.active_code = None;

        // 3. 清洗设备名并签发仅当前客户端持有的 claim_secret
        let id = random_secret(16);
        let claim_secret = random_secret(32);
        let name = sanitize_device_name(raw_name, client_type);
        self.pending.insert(
            id.clone(),
            PendingPairEntry {
                id: id.clone(),
                name,
                client_type,
                claim_hash: sha256_hex(&claim_secret),
                status: PendingPairStatus::Pending,
                expires_at,
            },
        );

        Ok(PairSubmitResponse {
            id,
            claim_secret,
            expires_at,
        })
    }

    /// 桌面端人工批准或拒绝指定的待审批配对申请。
    ///
    /// 参数:
    /// - `id`: 待审批记录 ID
    /// - `approve`: `true` 表示批准，`false` 表示拒绝
    /// - `now_ms`: 当前 Unix 毫秒时间戳
    ///
    /// 返回:
    /// - 操作是否成功
    pub fn decide(&mut self, id: &str, approve: bool, now_ms: i64) -> Result<(), PairingError> {
        self.prune(now_ms);
        let Some(entry) = self.pending.get_mut(id) else {
            return Err(PairingError::NotFound("配对请求不存在或已过期"));
        };
        if entry.status != PendingPairStatus::Pending {
            return Err(PairingError::NotFound("配对请求已被处理"));
        }
        entry.status = if approve {
            PendingPairStatus::Approved
        } else {
            PendingPairStatus::Rejected
        };
        Ok(())
    }

    /// 移动端携带 `(id, claim_secret)` 轮询审批结果；获批后一次性换取 30 天设备凭据。
    ///
    /// 参数:
    /// - `id`: 待审批记录 ID
    /// - `claim_secret`: 提交阶段拿到的换票秘密串
    /// - `now_ms`: 当前 Unix 毫秒时间戳
    ///
    /// 返回:
    /// - `ClaimOutcome`（处于 pending/rejected 时仅返回状态，approved 时附带新签发 Token 与待落盘记录）
    pub fn claim(
        &mut self,
        id: &str,
        claim_secret: &str,
        now_ms: i64,
    ) -> Result<ClaimOutcome, PairingError> {
        self.prune(now_ms);
        let Some(entry) = self.pending.get(id) else {
            return Err(PairingError::Unauthorized("配对认领凭证无效或已过期"));
        };
        if !ct_eq(&sha256_hex(claim_secret), &entry.claim_hash) {
            return Err(PairingError::Unauthorized("配对认领凭证校验失败"));
        }

        if entry.status != PendingPairStatus::Approved {
            let status = entry.status;
            // 若已被明确拒绝则移除记录，避免无效占位
            if status == PendingPairStatus::Rejected {
                self.pending.remove(id);
            }
            return Ok(ClaimOutcome {
                response: PairClaimResponse {
                    status,
                    token: None,
                    token_type: None,
                    device_id: None,
                    expires_at: None,
                },
                browser_cookie_token: None,
                new_device: None,
            });
        }

        // 获批后移除待审批项，并按客户端类型签发 30 天 Token（磁盘仅保存 SHA-256）
        let entry = self.pending.remove(id).expect("已校验存在的待审批记录");
        let raw_secret = random_secret(32);
        let token = match entry.client_type {
            PairClientType::Native => format!("{NATIVE_TOKEN_PREFIX}{raw_secret}"),
            PairClientType::Browser => raw_secret,
        };
        let expires_at = now_ms + DEVICE_SESSION_TTL_MS;
        let device = StoredDevice {
            id: entry.id.clone(),
            name: entry.name.clone(),
            client_type: entry.client_type,
            created_at: now_ms,
            expires_at,
            token_hash: sha256_hex(&token),
        };

        let (response, browser_cookie_token) = match entry.client_type {
            PairClientType::Native => (
                PairClaimResponse {
                    status: PendingPairStatus::Approved,
                    token: Some(token),
                    token_type: Some("Bearer".to_owned()),
                    device_id: Some(device.id.clone()),
                    expires_at: Some(expires_at),
                },
                None,
            ),
            PairClientType::Browser => (
                PairClaimResponse {
                    status: PendingPairStatus::Approved,
                    token: None,
                    token_type: None,
                    device_id: Some(device.id.clone()),
                    expires_at: Some(expires_at),
                },
                Some(token),
            ),
        };

        Ok(ClaimOutcome {
            response,
            browser_cookie_token,
            new_device: Some(device),
        })
    }
}

/// 过滤设备名称中的控制字符并截断长度。
fn sanitize_device_name(raw: Option<&str>, client_type: PairClientType) -> String {
    let cleaned: String = raw
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        match client_type {
            PairClientType::Native => "SAI Mobile".to_owned(),
            PairClientType::Browser => "Mobile Browser".to_owned(),
        }
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_pairing_lifecycle_consumes_secret_once_and_issues_30d_token() {
        let mut sm = PairingStateMachine::default();
        let now = 1_700_000_000_000i64;
        let (secret, code) = sm.issue_code("https://demo.trycloudflare.com", None, now);
        assert!(code.pair_url.ends_with(&format!("/m/#pair={secret}")));

        let submitted = sm
            .submit(
                &secret,
                Some("Pixel 9"),
                PairClientType::Native,
                0,
                now + 1000,
            )
            .expect("首次提交应成功");
        // 第二次复用同一个一次性配对码必须失败
        assert_eq!(
            sm.submit(&secret, Some("Evil"), PairClientType::Native, 0, now + 2000)
                .unwrap_err(),
            PairingError::Unauthorized("配对码不存在或已过期")
        );

        // 审批前轮询返回 pending
        let before = sm
            .claim(&submitted.id, &submitted.claim_secret, now + 3000)
            .expect("审批前轮询应返回 pending");
        assert_eq!(before.response.status, PendingPairStatus::Pending);
        assert!(before.new_device.is_none());

        // 桌面端批准后，手机换取 30 天 Bearer Token
        sm.decide(&submitted.id, true, now + 4000)
            .expect("审批应成功");
        let claimed = sm
            .claim(&submitted.id, &submitted.claim_secret, now + 5000)
            .expect("认领应成功");
        assert_eq!(claimed.response.status, PendingPairStatus::Approved);
        let tok = claimed.response.token.expect("原生端应拿到 Bearer Token");
        assert!(tok.starts_with(NATIVE_TOKEN_PREFIX));
        let dev = claimed.new_device.expect("应生成持久化设备记录");
        assert_eq!(dev.token_hash, sha256_hex(&tok));
        assert_eq!(dev.expires_at, now + 5000 + DEVICE_SESSION_TTL_MS);
    }
}
