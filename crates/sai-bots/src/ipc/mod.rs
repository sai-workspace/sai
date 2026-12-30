//! 【本机服务】【server.lock 锁文件】管理 Winc 兼容格式的 0600 锁文件，供 AttachClient 自动发现本机服务。

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::auth::mac::random_secret;

/// 本机 `server.lock` 中记录的运行态连接信息（仅本机当前用户 0600 可读）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerLockInfo {
    /// 持有锁的进程 PID
    pub pid: u32,
    /// 宿主来源标识
    pub host_kind: String,
    /// 网关监听端口
    pub gateway_port: u16,
    /// 本机控制面监听端口（仅 127.0.0.1）
    pub control_port: u16,
    /// 本机控制令牌
    pub local_control_token: String,
    /// 当前服务实例唯一标识
    pub gateway_id: String,
    /// 启动时间戳（Unix 毫秒）
    pub started_at: i64,
}

/// 随服务生命周期自动清理的锁文件守卫。
pub struct ServerLockGuard {
    path: PathBuf,
    gateway_id: String,
}

impl ServerLockGuard {
    /// 原子写入 0600 权限锁文件并返回 RAII 守卫。
    ///
    /// 参数:
    /// - `path`: `server.lock` 目标路径
    /// - `info`: 待写入的连接信息
    ///
    /// 返回:
    /// - 写入成功返回 ServerLockGuard
    pub fn write(path: PathBuf, info: &ServerLockInfo) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建锁文件目录失败: {}", parent.display()))?;
            set_dir_owner_only(parent);
        }
        let bytes = serde_json::to_vec_pretty(info).context("序列化 server.lock 失败")?;
        let tmp = path.with_file_name(format!("server.lock.{}.tmp", random_secret(6)));
        write_owner_only(&tmp, &bytes)
            .with_context(|| format!("写入临时锁文件失败: {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| {
            let _ = fs::remove_file(&tmp);
            format!("替换 server.lock 失败: {}", path.display())
        })?;
        Ok(Self {
            path,
            gateway_id: info.gateway_id.clone(),
        })
    }
}

impl Drop for ServerLockGuard {
    fn drop(&mut self) {
        // 1. 仅当磁盘锁文件仍属于当前实例时才移除，避免误删后来接管的新实例锁
        if let Ok(existing) = read_lock_file(&self.path)
            && existing.gateway_id == self.gateway_id
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 检查锁文件是否被活跃旧实例占用；若为陈旧锁则清理，活跃占用直接报错。
///
/// 参数:
/// - `path`: `server.lock` 路径
///
/// 返回:
/// - 无活跃旧实例时返回 Ok，活跃占用返回错误
pub async fn ensure_lock_available(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let Ok(info) = read_lock_file(path) else {
        // 1. 无法解析的损坏锁视为上次异常退出残留，直接清理
        let _ = fs::remove_file(path);
        return Ok(());
    };
    // 2. 通过本机回环健康探针确认锁内实例是否仍然活跃且实例标识一致
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_millis(400))
        .build()
        .context("初始化锁探针客户端失败")?;
    let health_url = format!("http://127.0.0.1:{}/health", info.gateway_port);
    if let Ok(resp) = client.get(&health_url).send().await
        && resp.status().is_success()
        && let Ok(body) = resp.json::<serde_json::Value>().await
        && body.get("gatewayId").and_then(|v| v.as_str()) == Some(info.gateway_id.as_str())
    {
        anyhow::bail!(
            "已有活跃的本机 sai 服务占用 {}（PID {}）",
            path.display(),
            info.pid
        );
    }
    // 3. 陈旧锁文件清理，避免与新实例冲突
    let _ = fs::remove_file(path);
    Ok(())
}

/// 返回默认 `server.lock` 路径。
pub fn default_lock_path() -> PathBuf {
    sai_core::paths::remote_server_dir().join("server.lock")
}

/// 读取指定路径的 `server.lock` 文件内容。
///
/// 参数:
/// - `path`: 锁文件路径
///
/// 返回:
/// - 解析后的 ServerLockInfo
pub fn read_lock_file(path: &Path) -> Result<ServerLockInfo> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("读取 server.lock 失败: {}", path.display()))?;
    serde_json::from_str(&raw).context("解析 server.lock 内容失败")
}

#[cfg(unix)]
fn set_dir_owner_only(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_dir_owner_only(_dir: &Path) {}

#[cfg(unix)]
fn write_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn write_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}
