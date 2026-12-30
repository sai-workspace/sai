//! 【共享服务】【本机档案】每个用户配置目录独立持有发现信息、生命周期锁和实例锁。
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize, Clone)]
pub struct Endpoint {
    pub pid: u32,
    pub port: u16,
    pub protocol: u32,
    pub key: [u8; 32],
}

/// 【共享服务】【私有目录】按本机配置计算服务根目录，返回仅当前用户可访问的路径，拒绝临时公共目录回退。
pub fn directory() -> Result<PathBuf> {
    let dir = sai_core::paths::prefs_path()
        .context("缺少用户配置目录")?
        .with_file_name("app-server");
    ensure!(dir.is_absolute(), "配置目录必须是绝对路径");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        let meta = dir.symlink_metadata()?;
        ensure!(
            meta.is_dir() && meta.uid() == rustix::process::geteuid().as_raw(),
            "服务目录不属于当前用户或不是目录"
        );
        if meta.mode() & 0o077 != 0 {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    #[cfg(not(unix))]
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// 【共享服务】【本机锁】在私有目录中打开指定用途的锁文件；持有文件期间由操作系统管理互斥。
pub fn lock_file(name: &str) -> Result<File> {
    let mut open = OpenOptions::new();
    open.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    Ok(open.open(directory()?.join(name))?)
}

impl Endpoint {
    /// 【共享服务】【当前实例】按服务实际监听端口 port 生成仅用于本次进程的凭证和版本信息。
    pub fn new(port: u16) -> Self {
        use rand::RngCore;
        let mut key = [0; 32];
        rand::rngs::OsRng.fill_bytes(&mut key);
        Self {
            pid: std::process::id(),
            port,
            key,
            protocol: crate::wire::VERSION,
        }
    }
    /// 【共享服务】【读取实例】无参数，返回发现记录，拒绝符号链接及权限不正确的凭证文件。
    pub fn load() -> Result<Self> {
        let path = directory()?.join("endpoint.json");
        let meta = path.symlink_metadata()?;
        ensure!(meta.is_file(), "无效的服务发现记录");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o077 == 0,
                "服务凭证权限错误"
            );
        }
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    }
    /// 【共享服务】【发布实例】写入同目录临时文件并原子替换，返回负责退出清理的守卫。
    pub fn publish(&self) -> Result<Published> {
        let path = directory()?.join("endpoint.json");
        let temp = path.with_extension(format!("{:016x}.tmp", rand::random::<u64>()));
        if let Err(error) = self
            .write_temp(&temp)
            .and_then(|_| Ok(fs::rename(&temp, &path)?))
        {
            let _ = fs::remove_file(temp);
            return Err(error);
        }
        Ok(Published(path))
    }
    /// 【共享服务】【写入凭证】在 path 独占创建私有文件并同步内容，返回落盘结果。
    fn write_temp(&self, path: &Path) -> Result<()> {
        let mut open = OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600);
        }
        let mut file = open.open(path)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.sync_all()?;
        Ok(())
    }
}

pub struct Published(PathBuf);
impl Drop for Published {
    /// 【共享服务】【注销实例】在释放进程互斥锁之前删除当前发现记录，无返回值。
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
