//! 【终端偏好】【文件读写】为终端专用的偏好文件提供独占更新和原子替换。

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};

/// 【终端偏好】【读取设置】解析 path，文件缺失时返回默认值，其他错误交给调用方处理。
pub(super) fn read<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("解析 {} 失败", path.display()))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e.into()),
    }
}

/// 【终端偏好】【增量保存】锁定 path 后调用 edit 更新最新设置，返回修改后的值或错误。edit 返回 false 时跳过写入。
pub(super) fn update<T>(path: &Path, edit: impl FnOnce(&mut T) -> bool) -> Result<T>
where
    T: DeserializeOwned + Serialize + Default,
{
    // 1. 【终端偏好】【合并修改】不同终端同时调整选项时保留其他设置
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut prefs = read(path)?;
    if !edit(&mut prefs) {
        return Ok(prefs);
    }

    // 2. 【终端偏好】【原子保存】只在完整写入后替换原文件
    let bytes = serde_json::to_vec_pretty(&prefs)?;
    let tmp = path.with_file_name(format!(".sai-prefs-{:016x}.tmp", rand::random::<u64>()));
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.create_new(true).write(true).open(&tmp)?;
    let result = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = result.and_then(|()| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(tmp);
        return Err(err.into());
    }
    Ok(prefs)
}
