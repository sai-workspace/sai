//! 【远程网关】【已配对设备持久化存储】以 0600 权限原子落盘 `devices.json`，
//! 仅保存逐设备 Token 的 SHA-256 哈希与 30 天过期时间戳，绝不明文落盘任何设备凭据。

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::protocol::auth::{PairClientType, PairedDeviceView};

use super::mac::random_secret;

/// 磁盘设备存储结构版本号。
const STORE_VERSION: u32 = 1;

/// 持久化到磁盘的单条已配对设备记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredDevice {
    /// 设备唯一标识
    pub id: String,
    /// 设备展示名称
    pub name: String,
    /// 客户端形态（原生 App 或浏览器）
    #[serde(default)]
    pub client_type: PairClientType,
    /// 创建时间戳（Unix 毫秒）
    pub created_at: i64,
    /// 过期时间戳（Unix 毫秒，签发后 30 天）
    pub expires_at: i64,
    /// 64 位小写十六进制 SHA-256 Token 摘要
    pub token_hash: String,
}

impl StoredDevice {
    /// 转换为不含敏感哈希的前端展示视图。
    pub fn to_view(&self) -> PairedDeviceView {
        PairedDeviceView {
            id: self.id.clone(),
            name: self.name.clone(),
            client_type: self.client_type,
            created_at: self.created_at,
            expires_at: self.expires_at,
        }
    }
}

/// 磁盘 `devices.json` 完整结构。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceStoreData {
    /// 存储结构版本号
    pub version: u32,
    /// 已配对设备列表
    #[serde(default)]
    pub devices: Vec<StoredDevice>,
    /// 上一次向手机广播并验证可达的公网 Origin（用于识别 Quick Tunnel 重启变址）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_public_url: Option<String>,
}

impl Default for DeviceStoreData {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            devices: Vec::new(),
            last_public_url: None,
        }
    }
}

/// 逐设备哈希存储管理器（负责加载、迁移校验、过期裁剪与 0600 原子写入）。
pub struct DeviceStore {
    path: PathBuf,
    data: DeviceStoreData,
}

impl DeviceStore {
    /// 从指定路径加载设备存储；文件不存在时初始化为空存储。
    ///
    /// 参数:
    /// - `path`: `devices.json` 落盘路径
    ///
    /// 返回:
    /// - 加载成功的 `DeviceStore` 实例
    pub fn load(path: PathBuf) -> Result<Self> {
        let data = match fs::read_to_string(&path) {
            Ok(raw) => {
                let parsed: DeviceStoreData = serde_json::from_str(&raw)
                    .with_context(|| format!("解析设备存储文件失败: {}", path.display()))?;
                if parsed.version > STORE_VERSION {
                    anyhow::bail!("不支持的远程设备存储版本: {}", parsed.version);
                }
                sanitize_store_data(parsed)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => DeviceStoreData::default(),
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("读取设备存储文件失败: {}", path.display()));
            }
        };
        Ok(Self { path, data })
    }

    /// 返回当前落盘路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 返回全部有效设备切片。
    pub fn devices(&self) -> &[StoredDevice] {
        &self.data.devices
    }

    /// 返回上次验证过的公网 Origin。
    pub fn last_public_url(&self) -> Option<&str> {
        self.data.last_public_url.as_deref()
    }

    /// 更新上次验证过的公网 Origin 并立即原子落盘。
    ///
    /// 参数:
    /// - `origin`: 新的公网 HTTPS Origin
    ///
    /// 返回:
    /// - 落盘是否成功
    pub fn set_last_public_url(&mut self, origin: String) -> Result<()> {
        self.data.last_public_url = Some(origin);
        self.persist()
    }

    /// 新增一条已配对设备并立即原子落盘；若写入失败自动回滚内存状态。
    ///
    /// 参数:
    /// - `device`: 待新增的设备记录
    ///
    /// 返回:
    /// - 持久化结果
    pub fn insert_device(&mut self, device: StoredDevice) -> Result<()> {
        self.data.devices.push(device);
        if let Err(err) = self.persist() {
            self.data.devices.pop();
            return Err(err);
        }
        Ok(())
    }

    /// 按设备 ID 撤销设备并原子落盘。
    ///
    /// 参数:
    /// - `device_id`: 待撤销的设备 ID
    ///
    /// 返回:
    /// - 若确实删除了目标设备返回 `true`
    pub fn revoke_device(&mut self, device_id: &str) -> Result<bool> {
        let before = self.data.devices.len();
        self.data.devices.retain(|d| d.id != device_id);
        let removed = self.data.devices.len() != before;
        if removed {
            self.persist()?;
        }
        Ok(removed)
    }

    /// 清理所有已过期设备，返回被淘汰的设备 ID 列表。
    ///
    /// 参数:
    /// - `now_ms`: 当前 Unix 毫秒时间戳
    ///
    /// 返回:
    /// - 已过期并被移除的设备 ID 集合
    pub fn prune_expired(&mut self, now_ms: i64) -> Vec<String> {
        let mut expired = Vec::new();
        self.data.devices.retain(|d| {
            if d.expires_at > now_ms {
                true
            } else {
                expired.push(d.id.clone());
                false
            }
        });
        if !expired.is_empty() {
            let _ = self.persist();
        }
        expired
    }

    /// 以临时文件 + 重命名方式原子写回磁盘，在 Unix 上强制设置目录 0700、文件 0600 权限。
    pub fn persist(&self) -> Result<()> {
        // 1. 确保父目录存在且在 Unix 下仅当前用户可读写
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建远程配置目录失败: {}", parent.display()))?;
            set_dir_owner_only(parent);
        }

        // 2. 序列化并写入同目录随机临时文件
        let payload = serde_json::to_vec_pretty(&self.data).context("序列化设备存储失败")?;
        let tmp_name = format!(
            "{}.{}.tmp",
            self.path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("devices.json"),
            random_secret(8)
        );
        let tmp_path = self.path.with_file_name(tmp_name);
        write_file_owner_only(&tmp_path, &payload)
            .with_context(|| format!("写入临时设备存储失败: {}", tmp_path.display()))?;

        // 3. 原子替换正式文件
        fs::rename(&tmp_path, &self.path).with_context(|| {
            let _ = fs::remove_file(&tmp_path);
            format!("原子替换设备存储失败: {}", self.path.display())
        })?;
        Ok(())
    }
}

/// 过滤无效或格式损坏的哈希记录，确保仅合法 SHA-256 条目生效。
fn sanitize_store_data(mut parsed: DeviceStoreData) -> DeviceStoreData {
    parsed.version = STORE_VERSION;
    parsed.devices.retain(|d| {
        !d.id.is_empty()
            && d.token_hash.len() == 64
            && d.token_hash
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    });
    parsed
}

#[cfg(unix)]
fn set_dir_owner_only(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_dir_owner_only(_dir: &Path) {}

#[cfg(unix)]
fn write_file_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn write_file_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::mac::sha256_hex;

    #[test]
    fn persists_and_reloads_devices_atomically() {
        let dir = std::env::temp_dir().join(format!("sai_server_store_{}", random_secret(6)));
        let path = dir.join("devices.json");
        let mut store = DeviceStore::load(path.clone()).expect("初始化空存储失败");
        store
            .insert_device(StoredDevice {
                id: "dev-1".into(),
                name: "Pixel 9".into(),
                client_type: PairClientType::Native,
                created_at: 1000,
                expires_at: 5000,
                token_hash: sha256_hex("native_abc"),
            })
            .expect("写入设备失败");

        let reloaded = DeviceStore::load(path).expect("重载设备存储失败");
        assert_eq!(reloaded.devices().len(), 1);
        assert_eq!(reloaded.devices()[0].id, "dev-1");
        assert_eq!(reloaded.devices()[0].name, "Pixel 9");
        let _ = fs::remove_dir_all(&dir);
    }
}
