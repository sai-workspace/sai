//! 【内置内核】【文件写互斥队列】按规范化路径隔离并发写操作，确保同一文件上的并发 `edit`/`write`
//! 严格串行化执行，同时允许不同文件之间保持高并发写入。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::sync::Mutex as AsyncMutex;

/// 按规范路径索引的文件级异步互斥锁表。
#[derive(Default)]
pub struct FileLockTable {
    locks: Mutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>,
}

impl FileLockTable {
    /// 获取目标路径对应的文件写锁句柄（同一路径共享同一异步互斥锁）。
    ///
    /// 参数:
    /// - `path`: 待修改的目标文件路径
    ///
    /// 返回:
    /// - 对应的 `Arc<tokio::sync::Mutex<()>>`
    pub fn lock_for(&self, path: &Path) -> Arc<AsyncMutex<()>> {
        let key = normalize_lock_key(path);
        let mut guard = self
            .locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entry(key)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }
}

fn normalize_lock_key(path: &Path) -> PathBuf {
    crate::paths::canonicalize_clean(path).unwrap_or_else(|_| path.to_path_buf())
}
