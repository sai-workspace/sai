//! 【微信接入】【持久化存储】账号凭证、最近会话上下文与单实例运行锁管理。

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const DEFAULT_BASE_URL: &str = "https://ilinkai.weixin.qq.com";
pub const DEFAULT_CDN_BASE_URL: &str = "https://novac2c.cdn.weixin.qq.com/c2c";
pub const DEFAULT_BOT_TYPE: &str = "3";

/// 已登录保存的微信 iLink 机器人账号凭证。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WechatAccount {
    pub account_id: String,
    pub token: String,
    #[serde(default = "default_base_url_string")]
    pub base_url: String,
    #[serde(default = "default_cdn_base_url_string")]
    pub cdn_base_url: String,
    pub user_id: Option<String>,
    pub saved_at: String,
}

/// 最近一次收到微信消息的会话目标与上下文凭证（供回合回复与 CLI 发文件复用）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WechatContext {
    pub to_user_id: String,
    pub context_token: Option<String>,
    pub updated_at: String,
}

/// 本地微信 Broker 守护进程的监听端点与认证令牌（供多 `agy-tui` 实例发现与鉴权）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrokerEndpoint {
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

/// 长轮询同步游标快照（按账号隔离持久化，避免守护重启后丢失游标）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncCursor {
    pub account_id: String,
    pub get_updates_buf: String,
    pub updated_at: String,
}

/// 进程级微信长轮询运行锁，退出时由操作系统自动释放。
pub struct RuntimeLock {
    _file: File,
}

impl RuntimeLock {
    /// 【微信接入】【获取运行锁】尝试获取单实例长轮询锁，避免多开 `agy-tui` 竞争拉取同一账号消息。
    ///
    /// 参数:
    /// - `state_dir`: 微信状态目录
    ///
    /// 返回:
    /// - 成功获取返回 `Ok(Some(RuntimeLock))`；已被其他实例占用返回 `Ok(None)`
    pub fn try_acquire(state_dir: &Path) -> Result<Option<Self>> {
        std::fs::create_dir_all(state_dir)?;
        let path = state_dir.join("runtime.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("无法打开微信运行锁文件：{}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(err) => Err(err).with_context(|| format!("锁定微信运行锁失败：{}", path.display())),
        }
    }
}

/// 返回默认的微信状态根目录。
///
/// 返回:
/// - 解析成功返回 `Ok(PathBuf)`，环境变量缺失时返回错误
pub fn default_state_dir() -> Result<PathBuf> {
    crate::paths::wechat_state_dir().ok_or_else(|| anyhow::anyhow!("无法解析微信配置目录"))
}

/// 【微信接入】【保存账号】将扫码登录后的账号凭证写入状态目录。
///
/// 参数:
/// - `state_dir`: 微信状态目录
/// - `account`: 待保存的账号凭证
///
/// 返回:
/// - 保存后的文件路径
pub fn save_account(state_dir: &Path, account: &WechatAccount) -> Result<PathBuf> {
    std::fs::create_dir_all(state_dir)?;
    let path = account_path(state_dir);
    write_json_atomic(&path, account)?;
    Ok(path)
}

/// 【微信接入】【读取账号】从状态目录读取已保存的微信账号凭证。
///
/// 参数:
/// - `state_dir`: 微信状态目录
///
/// 返回:
/// - 存在且合法时返回 `Ok(Some(WechatAccount))`，不存在返回 `Ok(None)`
pub fn load_account(state_dir: &Path) -> Result<Option<WechatAccount>> {
    let path = account_path(state_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("读取微信账号失败：{}", path.display()));
        }
    };
    let account = serde_json::from_str::<WechatAccount>(&raw)
        .with_context(|| format!("解析微信账号文件失败：{}", path.display()))?;
    if account.token.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(account))
}

/// 【微信接入】【清除账号】删除本地保存的微信账号、游标与上下文文件（退出登录用）。
///
/// 参数:
/// - `state_dir`: 微信状态目录
pub fn clear_account(state_dir: &Path) {
    let _ = std::fs::remove_file(account_path(state_dir));
    let _ = std::fs::remove_file(context_path(state_dir));
    clear_sync_buf(state_dir);
}

/// 【微信接入】【读取同步游标】按账号加载最近一次持久化的 `get_updates_buf`。
///
/// 参数:
/// - `state_dir`: 微信状态目录
/// - `account_id`: 当前登录账号 ID
///
/// 返回:
/// - 账号匹配且游标非空时返回 `Ok(Some(buf))`，否则返回 `Ok(None)`
pub fn load_sync_buf(state_dir: &Path, account_id: &str) -> Result<Option<String>> {
    let path = sync_buf_path(state_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("读取微信同步游标失败：{}", path.display()));
        }
    };
    let Ok(cursor) = serde_json::from_str::<SyncCursor>(&raw) else {
        return Ok(None);
    };
    if cursor.account_id == account_id && !cursor.get_updates_buf.trim().is_empty() {
        Ok(Some(cursor.get_updates_buf))
    } else {
        Ok(None)
    }
}

/// 【微信接入】【保存同步游标】持久化当前账号最新的 `get_updates_buf`。
///
/// 参数:
/// - `state_dir`: 微信状态目录
/// - `account_id`: 当前登录账号 ID
/// - `buf`: 服务端返回的非空游标字符串
///
/// 返回:
/// - 写入成功返回 `Ok(())`
pub fn save_sync_buf(state_dir: &Path, account_id: &str, buf: &str) -> Result<()> {
    if buf.trim().is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(state_dir)?;
    write_json_atomic(
        &sync_buf_path(state_dir),
        &SyncCursor {
            account_id: account_id.to_string(),
            get_updates_buf: buf.to_string(),
            updated_at: chrono::Utc::now().to_rfc3339(),
        },
    )
}

/// 【微信接入】【清理同步游标】删除本地缓存的长轮询游标文件。
///
/// 参数:
/// - `state_dir`: 微信状态目录
pub fn clear_sync_buf(state_dir: &Path) {
    let _ = std::fs::remove_file(sync_buf_path(state_dir));
}

/// 【微信接入】【保存上下文】持久化最新入站消息的接收人与 `context_token`。
///
/// 参数:
/// - `state_dir`: 微信状态目录
/// - `ctx`: 最新上下文记录
///
/// 返回:
/// - 写入成功返回 `Ok(())`
pub fn save_context(state_dir: &Path, ctx: &WechatContext) -> Result<()> {
    std::fs::create_dir_all(state_dir)?;
    write_json_atomic(&context_path(state_dir), ctx)
}

/// 【微信接入】【读取上下文】加载最近一次保存的微信会话目标与 `context_token`。
///
/// 参数:
/// - `state_dir`: 微信状态目录
///
/// 返回:
/// - 存在时返回 `Ok(Some(WechatContext))`，不存在返回 `Ok(None)`
pub fn load_context(state_dir: &Path) -> Result<Option<WechatContext>> {
    let path = context_path(state_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("读取微信上下文失败：{}", path.display()));
        }
    };
    let ctx = serde_json::from_str::<WechatContext>(&raw)
        .with_context(|| format!("解析微信上下文失败：{}", path.display()))?;
    Ok(Some(ctx))
}

/// 查询指定接收人当前已持久化的非空 `context_token`。
///
/// 参数:
/// - `state_dir`: 微信状态目录
/// - `recipient`: 目标接收人 ID
///
/// 返回:
/// - 匹配同一接收人且 token 非空时返回 `Ok(Some(token))`
pub fn recipient_context_token(state_dir: &Path, recipient: &str) -> Result<Option<String>> {
    let Some(ctx) = load_context(state_dir)? else {
        return Ok(None);
    };
    if ctx.to_user_id == recipient {
        Ok(ctx.context_token.filter(|v| !v.trim().is_empty()))
    } else {
        Ok(None)
    }
}

/// 【微信接入】【保存 Broker 端点】写入本地 IPC 监听端口、鉴权令牌与守护 PID。
///
/// 参数:
/// - `state_dir`: 微信状态目录
/// - `endpoint`: 监听端点描述
///
/// 返回:
/// - 写入成功返回 `Ok(())`
pub fn save_broker_endpoint(state_dir: &Path, endpoint: &BrokerEndpoint) -> Result<()> {
    std::fs::create_dir_all(state_dir)?;
    let path = broker_path(state_dir);
    write_json_atomic(&path, endpoint)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// 【微信接入】【读取 Broker 端点】加载正在运行的本地守护进程连接信息。
///
/// 参数:
/// - `state_dir`: 微信状态目录
///
/// 返回:
/// - 存在且有效返回 `Ok(Some(BrokerEndpoint))`，不存在返回 `Ok(None)`
pub fn load_broker_endpoint(state_dir: &Path) -> Result<Option<BrokerEndpoint>> {
    let path = broker_path(state_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("读取 broker 端点失败：{}", path.display()));
        }
    };
    Ok(serde_json::from_str::<BrokerEndpoint>(&raw).ok())
}

/// 【微信接入】【清理 Broker 端点】守护进程退出时删除自身端点文件（校验 PID 避免误删新进程）。
///
/// 参数:
/// - `state_dir`: 微信状态目录
/// - `pid`: 当前退出守护进程 PID
pub fn remove_broker_endpoint_if_owned(state_dir: &Path, pid: u32) {
    if let Ok(Some(ep)) = load_broker_endpoint(state_dir)
        && ep.pid == pid
    {
        let _ = std::fs::remove_file(broker_path(state_dir));
    }
}

fn account_path(state_dir: &Path) -> PathBuf {
    state_dir.join("account.json")
}

fn context_path(state_dir: &Path) -> PathBuf {
    state_dir.join("context.json")
}

fn broker_path(state_dir: &Path) -> PathBuf {
    state_dir.join("broker.json")
}

fn sync_buf_path(state_dir: &Path) -> PathBuf {
    state_dir.join("sync_buf.json")
}

pub(crate) fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let data = serde_json::to_vec_pretty(value)?;
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, data).with_context(|| format!("写入临时文件失败：{}", tmp.display()))?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        // 1. Windows 目标文件已存在时直接覆盖写入并清理临时文件
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(path, serde_json::to_vec_pretty(value)?)
            .with_context(|| format!("覆盖写入失败：{} ({err})", path.display()))?;
    }
    Ok(())
}

fn default_base_url_string() -> String {
    DEFAULT_BASE_URL.to_string()
}

fn default_cdn_base_url_string() -> String {
    DEFAULT_CDN_BASE_URL.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_loads_and_clears_account_and_context() {
        let dir = std::env::temp_dir().join(format!(
            "agy_tui_wechat_store_{}_{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        assert!(load_account(&dir).unwrap().is_none());
        let acc = WechatAccount {
            account_id: "bot@im.bot".into(),
            token: "tok-123".into(),
            base_url: DEFAULT_BASE_URL.into(),
            cdn_base_url: DEFAULT_CDN_BASE_URL.into(),
            user_id: Some("user-1".into()),
            saved_at: "2026-12-02T00:00:00Z".into(),
        };
        save_account(&dir, &acc).unwrap();
        let loaded = load_account(&dir).unwrap().unwrap();
        assert_eq!(loaded.account_id, "bot@im.bot");
        assert_eq!(loaded.token, "tok-123");

        let ctx = WechatContext {
            to_user_id: "user-1".into(),
            context_token: Some("ctx-abc".into()),
            updated_at: "2026-12-02T00:00:00Z".into(),
        };
        save_context(&dir, &ctx).unwrap();
        assert_eq!(
            recipient_context_token(&dir, "user-1").unwrap().as_deref(),
            Some("ctx-abc")
        );
        assert_eq!(recipient_context_token(&dir, "other").unwrap(), None);

        save_sync_buf(&dir, "bot@im.bot", "cursor-v1").unwrap();
        assert_eq!(
            load_sync_buf(&dir, "bot@im.bot").unwrap().as_deref(),
            Some("cursor-v1")
        );
        assert_eq!(load_sync_buf(&dir, "other@im.bot").unwrap(), None);

        let lock = RuntimeLock::try_acquire(&dir).unwrap();
        assert!(lock.is_some());
        drop(lock);

        clear_account(&dir);
        assert!(load_account(&dir).unwrap().is_none());
        assert!(load_context(&dir).unwrap().is_none());
        assert!(load_sync_buf(&dir, "bot@im.bot").unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
