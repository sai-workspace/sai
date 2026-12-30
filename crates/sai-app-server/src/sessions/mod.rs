//! 【共享服务】【会话目录】同一完整会话编号只对应一个内核，连接只持有订阅。
mod bridge;
mod connection;
mod live;
mod projection;
mod workers;
use anyhow::{Context, Result, ensure};
use live::Live;
use sai_bots::hub::SessionHub;
use sai_core::{
    acp::{AcpEvent, ResolvedAcpSpec, SessionSummary},
    kernel::session::jsonl_store::JsonlSessionStore,
};
use sai_protocol::{Launch, LiveSession};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, watch};

static NEXT: AtomicU64 = AtomicU64::new(1 << 62);
/// 【共享服务】【唯一编号】无参数，返回本进程独立的订阅、回合或裁决编号，与前端局部编号隔离。
fn next() -> u64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// 【共享服务】【短时互斥】从状态锁获取短期访问权，调用方不得跨异步等待持有。
fn locked<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(|err| err.into_inner())
}

type Sessions = HashMap<String, Arc<Live>>;
#[derive(Clone)]
pub(crate) struct Registry {
    entries: Arc<Mutex<Sessions>>,
    opening: Arc<tokio::sync::Mutex<()>>,
    hub: Arc<SessionHub>,
}

impl Registry {
    /// 【共享服务】【注册目录】传入 Bot 和网页共用的会话中枢，返回空目录，不启动任何任务。
    pub(crate) fn new(hub: Arc<SessionHub>) -> Self {
        Self {
            entries: Default::default(),
            opening: Default::default(),
            hub,
        }
    }
    /// 【共享服务】【精确定位】按 id 返回已加载会话，不允许控制命令按模糊前缀命中。
    pub(crate) fn get(&self, id: &str) -> Result<Arc<Live>> {
        locked(&self.entries)
            .get(id)
            .cloned()
            .context("会话未加载或已结束")
    }
    /// 【共享服务】【查询状态】无参数，返回内存中运行的会话和订阅数量，不读取私有配置。
    pub(crate) fn status(&self) -> Vec<LiveSession> {
        locked(&self.entries)
            .values()
            .map(|live| live.status())
            .collect()
    }
    /// 【共享服务】【历史合并】按 root 和可选工作目录 cwd 查询，合并同一存储下的已加载会话。
    pub(crate) async fn list(
        &self,
        root: Option<PathBuf>,
        cwd: Option<String>,
    ) -> Result<Vec<SessionSummary>> {
        let root = root.unwrap_or_else(sai_core::paths::kernel_sessions_dir);
        let store = JsonlSessionStore::new(root.clone());
        let filter = cwd.clone();
        let mut rows = tokio::task::spawn_blocking(move || store.list(filter.as_deref())).await?;
        for live in locked(&self.entries).values().filter(|l| l.root == root) {
            let current = live.status();
            if !live.builtin || cwd.as_ref().is_some_and(|dir| dir != &current.summary.cwd) {
                continue;
            }
            if let Some(row) = rows.iter_mut().find(|row| row.session_id == live.id) {
                if current.running || current.pending > 0 {
                    row.updated_at.clone_from(&current.summary.updated_at);
                }
                if !current.summary.title.is_empty() {
                    row.title = current.summary.title;
                }
            } else if current.running
                || current.pending > 0
                || current.workers > 0
                || live.has_content()
            {
                rows.push(current.summary);
            }
        }
        rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(rows)
    }
    /// 【共享服务】【打开会话】用 spec、launch 与 cwd 新建或按 requested 接管，先核对目录与完整编号再注册。
    async fn open(
        &self,
        spec: &ResolvedAcpSpec,
        launch: &Launch,
        cwd: String,
        requested: Option<String>,
    ) -> Result<(Arc<Live>, bool)> {
        let path = sai_core::paths::canonicalize_clean(Path::new(&cwd))?;
        ensure!(path.is_dir(), "工作目录无效");
        let mut cwd = path.to_str().context("工作目录不是 UTF-8")?.to_owned();
        let root = launch
            .sessions_dir
            .clone()
            .unwrap_or_else(sai_core::paths::kernel_sessions_dir);
        // 1. 【共享服务】【恢复互斥】两个客户端同时冷加载时，只有首次加载可创建执行器
        let _guard = if requested.is_some() {
            Some(self.opening.lock().await)
        } else {
            None
        };
        let mut launch: sai_core::BuiltinLaunchConfig = launch.clone().into();
        let mut target = requested;
        if let Some(id) = target.as_ref() {
            // 1. 【共享服务】【断线恢复】故障后用户显式重新连接时才释放已断开的执行器，不自动重放原请求
            let failed = {
                let mut entries = locked(&self.entries);
                if entries
                    .get(id)
                    .is_some_and(|live| locked(&live.state).closed)
                {
                    entries.remove(id)
                } else {
                    None
                }
            };
            if let Some(live) = failed {
                live.shutdown().await;
            }
            if let Ok(live) = self.get(id) {
                live.check_scope(&root, spec)?;
                return Ok((live, true));
            }
            if spec.is_builtin {
                let store = JsonlSessionStore::new(root.clone());
                let query = id.clone();
                let dir = cwd.clone();
                let snapshot = tokio::task::spawn_blocking(move || {
                    store.snapshot_if_found(&query, Some(&dir))
                })
                .await??
                .context("未找到内置会话")?;
                let id = snapshot.header().id.clone();
                if let Ok(live) = self.get(&id) {
                    live.check_scope(&root, spec)?;
                    return Ok((live, true));
                }
                if !snapshot.header().cwd.is_empty() {
                    cwd.clone_from(&snapshot.header().cwd);
                }
                ensure!(Path::new(&cwd).is_dir(), "历史会话的工作目录已失效");
                launch.resume_seed = Some(snapshot.into_seed());
                target = Some(id);
            }
        }
        // 2. 【共享服务】【创建执行器】只有显式新建或恢复才进入内核，握手期间断开不重复派发输入
        let live = tokio::time::timeout(
            Duration::from_secs(60),
            Live::start(self.hub.clone(), spec, launch, root, cwd, target),
        )
        .await
        .context("等待后端会话就绪超时")??;
        let mut entries = locked(&self.entries);
        ensure!(!entries.contains_key(&live.id), "后端返回重复会话编号");
        entries.insert(live.id.clone(), live.clone());
        Ok((live, false))
    }
    /// 【共享服务】【空闲清理】仅释放没有订阅、后台工作或未持久化对话的空白会话。
    pub(crate) async fn reap(&self) {
        let removed = {
            let mut entries = locked(&self.entries);
            let stale: Vec<_> = entries
                .iter()
                .filter(|(_, v)| Arc::strong_count(v) == 1 && v.expired())
                .map(|(k, _)| k.clone())
                .collect();
            stale
                .into_iter()
                .filter_map(|id| entries.remove(&id))
                .collect::<Vec<_>>()
        };
        for live in removed {
            live.shutdown().await;
        }
    }
    /// 【共享服务】【显式停机】取出全部会话后关闭内核和 Worker，不在目录锁中等待。
    pub(crate) async fn shutdown(&self) {
        let sessions = std::mem::take(&mut *locked(&self.entries));
        let mut jobs = tokio::task::JoinSet::new();
        for (_, session) in sessions {
            jobs.spawn(async move {
                session.shutdown().await;
            });
        }
        while jobs.join_next().await.is_some() {}
    }
}
