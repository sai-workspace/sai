//! 【远程网关】【本机守护进程发现与锁文件】管理 `~/.config/sai-agent/remote/server.lock`（0600 权限），
//! 供 `sai --attach` 与桌面端/终端命令自动发现本机运行中的 `sai-server` 守护进程或 Winc 内嵌网关。

pub mod attach;
mod bot_chat;
pub mod daemon_backend;
#[cfg(test)]
mod daemon_backend_tests;
mod daemon_convert;
pub mod host_bridge_client;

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
    /// 宿主来源标识（`"sai-serve"` 或 `"winc-embedded"`）
    pub host_kind: String,
    /// 网关监听端口
    pub gateway_port: u16,
    /// 本机控制面监听端口（仅 `127.0.0.1`）
    pub control_port: u16,
    /// 本机控制令牌（用于控制面与 `--attach` 本地复用）
    pub local_control_token: String,
    /// 当前网关实例唯一标识
    pub gateway_id: String,
    /// 启动时间戳（Unix 毫秒）
    pub started_at: i64,
}

/// 随 `SaiServerHandle` 生命周期自动清理的锁文件守卫。
pub struct ServerLockGuard {
    path: PathBuf,
    gateway_id: String,
}

impl ServerLockGuard {
    /// 原子写入 0600 权限锁文件并返回 RAII 守卫。
    ///
    /// 参数:
    /// - `path`: `server.lock` 目标路径
    /// - `info`: 待写入的网关连接信息
    ///
    /// 返回:
    /// - 写入成功返回 `ServerLockGuard`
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
        // 仅当磁盘锁文件仍属于当前实例时才移除，避免误删后来接管的新进程锁
        if let Ok(existing) = read_lock_file(&self.path)
            && existing.gateway_id == self.gateway_id
        {
            let _ = fs::remove_file(&self.path);
        }
    }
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
/// - 解析后的 `ServerLockInfo`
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
