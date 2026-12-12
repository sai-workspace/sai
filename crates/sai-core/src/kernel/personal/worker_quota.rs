//! 【个人助手】【派发配额】按 Bot 和 UTC 日期持久化派发计数，启动失败时自动撤销预留。

use super::{BotExecutionGuard, sanitize_bot_id};
use anyhow::{Result, ensure};
use chrono::{NaiveDate, Utc};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

pub(crate) struct WorkerSlot {
    _lock: File,
    path: PathBuf,
    date: NaiveDate,
    before: usize,
    started: bool,
}

impl WorkerSlot {
    /// 【个人助手】【预留名额】接收父级守卫，返回单次启动凭据；配额耗尽或无法核对计数时拒绝启动。
    pub(crate) fn reserve(parent: &BotExecutionGuard) -> Result<Self> {
        let id = sanitize_bot_id(&parent.bot_id)?;
        let path = parent
            .inbox
            .path()
            .with_extension(format!("workers-{id}.json"));
        Self::reserve_on(
            path,
            Utc::now().date_naive(),
            parent.max_daily_worker_spawns,
        )
    }

    /// 【个人助手】【核对计数】接收计数文件、日期和上限，独占当前 Bot 的启动名额直至后端返回。
    fn reserve_on(path: PathBuf, date: NaiveDate, limit: usize) -> Result<Self> {
        // 1. 跨进程争用时立即返回，不等待其他后端完成初始化
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path.with_extension("lock"))?;
        lock.try_lock()
            .map_err(|_| anyhow::anyhow!("当前 Bot 正在启动其他子代理"))?;
        let before = match fs::read(&path) {
            Ok(raw) => {
                let (day, count): (NaiveDate, usize) = serde_json::from_slice(&raw)?;
                if day == date { count } else { 0 }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e.into()),
        };
        // 2. 预先保存新计数，防止进程退出后重复使用已发放的名额
        ensure!(before < limit, "已达到当前 Bot 的当日派发上限");
        save(&path, date, before + 1)?;
        Ok(Self {
            _lock: lock,
            path,
            date,
            before,
            started: false,
        })
    }

    /// 【个人助手】【启动成功】消耗本次预留并释放文件锁，无返回值。
    pub(crate) fn commit(mut self) {
        self.started = true;
    }
}

impl Drop for WorkerSlot {
    /// 【个人助手】【退回名额】作用域提前结束时在原锁内恢复计数，失败时保守保留预留。
    fn drop(&mut self) {
        if !self.started {
            let _ = save(&self.path, self.date, self.before);
        }
    }
}

/// 【个人助手】【保存配额】接收计数路径、日期和次数，原子写入新记录，返回落盘结果。
fn save(path: &Path, date: NaiveDate, used: usize) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!("{:x}.tmp", rand::random::<u64>()));
    let mut file = File::create_new(&tmp)?;
    file.write_all(&serde_json::to_vec(&(date, used))?)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    Ok(())
}

/// 【个人助手】【配额测试】无参数，验证同日恢复、并发互斥、启动失败归还和跨日重置。
#[test]
fn worker_slots_survive_restarts_and_roll_back_failures() {
    let dir = std::env::temp_dir().join(format!("sai-slots-{:x}", rand::random::<u64>()));
    let path = dir.join("counter.json");
    let day = Utc::now().date_naive();
    let reserve = || WorkerSlot::reserve_on(path.clone(), day, 1);
    let first = reserve().unwrap();
    assert!(reserve().is_err());
    drop(first);
    reserve().unwrap().commit();
    assert!(reserve().is_err());
    WorkerSlot::reserve_on(path, day.succ_opt().unwrap(), 1)
        .unwrap()
        .commit();
    std::fs::remove_dir_all(dir).unwrap();
}
