//! 【计划值守】【服务入口】在常驻后端维护显式计划的执行任务，支持停止、重连查询与终态读取。
//! 只有收到 Start 请求才会领取计划；客户端断开不会停止任务，也不修改 Bot 权限或预算。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, ensure};
use sai_core::kernel::{
    BuiltinLaunchConfig,
    ai::{HttpLlmClient, LlmClient},
    personal::{BotConfig, BotRuntimeScheduler, BotStore, InboxStore, SecretsBroker},
};
use sai_protocol::Launch;
use sai_protocol::schedules::{ScheduleRequest, ScheduleResponse};
use tokio::sync::Notify;

mod job;

#[cfg(test)]
mod tests;

/// 【计划值守】【互斥读取】传入互斥锁，即使发生毒化也取回内部状态。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

type LlmFactory = Arc<dyn Fn() -> Arc<dyn LlmClient> + Send + Sync>;

/// 【计划值守】【共享状态】保存任务表、活动计数和关闭标记。
struct Inner {
    jobs: Mutex<BTreeMap<String, Arc<job::JobHandle>>>,
    active: AtomicUsize,
    next_job: AtomicU64,
    done: Notify,
    shutting_down: AtomicBool,
    scheduler: Option<BotRuntimeScheduler>,
    llm_factory: Option<LlmFactory>,
    #[cfg(test)]
    launch_override: Option<BuiltinLaunchConfig>,
}

impl Default for Inner {
    /// 【计划值守】【默认状态】无参数，返回空任务表和默认生命周期状态。
    fn default() -> Self {
        Self {
            jobs: Mutex::new(BTreeMap::new()),
            active: AtomicUsize::new(0),
            next_job: AtomicU64::new(0),
            done: Notify::new(),
            shutting_down: AtomicBool::new(false),
            scheduler: None,
            llm_factory: None,
            #[cfg(test)]
            launch_override: None,
        }
    }
}

/// 【计划值守】【任务计数】任务结束时递减活动计数并唤醒 shutdown 等待者。
struct ActiveGuard(Arc<Inner>);

impl Drop for ActiveGuard {
    /// 【计划值守】【释放计数】无参数，任务退出时更新活动计数，清零时通知关闭等待方。
    fn drop(&mut self) {
        if self.0.active.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.done.notify_waiters();
        }
    }
}

/// 【计划值守】【服务句柄】可克隆的后台计划管理器，默认不启动任何任务。
#[derive(Clone, Default)]
pub struct Schedules {
    inner: Arc<Inner>,
}

impl Schedules {
    /// 【计划值守】【指定调度器】传入自定义调度协调器，返回使用该隔离档案目录的服务句柄。
    pub fn with_scheduler(scheduler: BotRuntimeScheduler) -> Self {
        Self {
            inner: Arc::new(Inner {
                scheduler: Some(scheduler),
                ..Inner::default()
            }),
        }
    }

    /// 【计划值守】【指定模型】传入调度协调器与模型客户端，返回便于隔离测试的服务句柄。
    pub fn with_llm(scheduler: BotRuntimeScheduler, llm: Arc<dyn LlmClient>) -> Self {
        let factory: LlmFactory = Arc::new(move || llm.clone());
        Self {
            inner: Arc::new(Inner {
                scheduler: Some(scheduler),
                llm_factory: Some(factory),
                ..Inner::default()
            }),
        }
    }

    /// 【计划值守】【测试装配】传入调度器、脚本模型和启动配置覆盖项，返回完全隔离的服务句柄。
    #[cfg(test)]
    pub(super) fn for_test(
        scheduler: BotRuntimeScheduler,
        llm: Arc<dyn LlmClient>,
        launch: BuiltinLaunchConfig,
    ) -> Self {
        let factory: LlmFactory = Arc::new(move || llm.clone());
        Self {
            inner: Arc::new(Inner {
                scheduler: Some(scheduler),
                llm_factory: Some(factory),
                launch_override: Some(launch),
                ..Inner::default()
            }),
        }
    }

    /// 【计划值守】【请求分发】处理客户端显式请求，不因客户端断开取消已启动任务。
    pub async fn handle(&self, req: ScheduleRequest) -> Result<ScheduleResponse> {
        match req {
            ScheduleRequest::Start {
                bot,
                config,
                cwd,
                watch,
                launch,
            } => self.start(bot, config, cwd, watch, launch),
            ScheduleRequest::Status { bot } => {
                let job = self.lookup(&bot).map(|job| job.snapshot());
                Ok(ScheduleResponse::Snapshot { job })
            }
            ScheduleRequest::Stop { bot, job_id } => self.stop(&bot, job_id.as_deref()),
            ScheduleRequest::Wait {
                bot,
                revision,
                timeout_ms,
                job_id,
            } => {
                self.wait(&bot, revision, timeout_ms, job_id.as_deref())
                    .await
            }
            ScheduleRequest::Jobs => {
                let jobs = lock(&self.inner.jobs)
                    .values()
                    .map(|job| job.snapshot())
                    .collect();
                Ok(ScheduleResponse::Jobs { jobs })
            }
        }
    }

    /// 【计划值守】【安全关闭】标记服务停止，向全部活动任务发送停止信号并等待当前执行结算。
    pub async fn shutdown(&self) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
        let active: Vec<Arc<job::JobHandle>> = lock(&self.inner.jobs)
            .values()
            .filter(|job| job.state().is_active())
            .cloned()
            .collect();
        for job in active {
            job.mark_stopping();
            job.signal_stop();
        }
        loop {
            let notified = self.inner.done.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.inner.active.load(Ordering::SeqCst) == 0 {
                break;
            }
            notified.await;
        }
    }

    /// 【计划值守】【启动任务】复核配置、目录与凭据边界后创建后台任务；同 Bot 活动任务直接返回现有快照。
    fn start(
        &self,
        bot: String,
        config: BotConfig,
        cwd: std::path::PathBuf,
        watch: bool,
        launch: Launch,
    ) -> Result<ScheduleResponse> {
        let launch_cfg: BuiltinLaunchConfig = launch.into();
        #[cfg(test)]
        let launch_cfg = self.inner.launch_override.clone().unwrap_or(launch_cfg);
        let scheduler = self.scheduler_for(&launch_cfg);
        job::validate_start(&scheduler, &bot, &config, &cwd)
            .map_err(|err| anyhow!(scheduler.secrets.redact_output(&err.to_string())))?;
        let llm = self
            .inner
            .llm_factory
            .as_ref()
            .map(|factory| factory())
            .unwrap_or_else(|| Arc::new(HttpLlmClient::new()));
        let jobs = lock(&self.inner.jobs);
        ensure!(
            !self.inner.shutting_down.load(Ordering::SeqCst),
            "后台计划服务正在停止"
        );
        if let Some(existing) = jobs.get(&bot) {
            let snapshot = existing.snapshot();
            if snapshot.is_active() {
                ensure!(
                    snapshot.cwd == cwd && snapshot.watch == watch,
                    "该 Bot 已有不同的后台计划任务，请先停止或查询状态核对"
                );
                return Ok(ScheduleResponse::Snapshot {
                    job: Some(snapshot),
                });
            }
        }
        let sequence = self.inner.next_job.fetch_add(1, Ordering::SeqCst) + 1;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let job_id = format!("job-{}-{stamp}-{sequence}", std::process::id());
        let (handle, _) = job::JobHandle::new(job_id, bot.clone(), cwd.clone(), watch);
        let initial = handle.snapshot();
        // 1. 【计划值守】【任务登记】在持锁期间递增活动计数，避免与 shutdown 竞争遗漏等待
        self.inner.active.fetch_add(1, Ordering::SeqCst);
        let mut updated_jobs = jobs;
        updated_jobs.insert(bot.clone(), handle.clone());
        drop(updated_jobs);
        // 2. 【计划值守】【后台执行】任务独立于请求连接运行，客户端退出不会取消任务
        let inner = self.inner.clone();
        tokio::spawn(async move {
            let _guard = ActiveGuard(inner);
            job::run(handle, scheduler, bot, config, cwd, watch, launch_cfg, llm).await;
        });
        Ok(ScheduleResponse::Snapshot { job: Some(initial) })
    }

    /// 【计划值守】【停止任务】显式请求停止并在当前轮结算后进入 Stopped，不取消已认领调用。
    fn stop(&self, bot: &str, job_id: Option<&str>) -> Result<ScheduleResponse> {
        let Some(job) = self.lookup(bot) else {
            return Ok(ScheduleResponse::Snapshot { job: None });
        };
        let snapshot = job.snapshot();
        if job_id.is_some_and(|id| snapshot.job_id != id) {
            return Ok(ScheduleResponse::Snapshot { job: None });
        }
        if snapshot.is_terminal() {
            return Ok(ScheduleResponse::Snapshot {
                job: Some(snapshot),
            });
        }
        let snapshot = job.mark_stopping();
        job.signal_stop();
        Ok(ScheduleResponse::Snapshot {
            job: Some(snapshot),
        })
    }

    /// 【计划值守】【等待变化】等待版本变化或终态，超时返回当前快照供客户端重连核对。
    async fn wait(
        &self,
        bot: &str,
        revision: u64,
        timeout_ms: u64,
        job_id: Option<&str>,
    ) -> Result<ScheduleResponse> {
        let Some(job) = self.lookup(bot) else {
            return Ok(ScheduleResponse::Snapshot { job: None });
        };
        // 1. 【计划值守】【先订阅后取快照】避免更新发生在取快照与等待之间导致漏唤醒
        let mut revision_rx = job.subscribe_revision();
        let snapshot = job.snapshot();
        if job_id.is_some_and(|id| snapshot.job_id != id) {
            return Ok(ScheduleResponse::Snapshot { job: None });
        }
        if snapshot.revision != revision || snapshot.is_terminal() {
            return Ok(ScheduleResponse::Snapshot {
                job: Some(snapshot),
            });
        }
        let timeout = Duration::from_millis(timeout_ms.clamp(1, 30_000));
        tokio::select! {
            _ = revision_rx.changed() => {}
            _ = tokio::time::sleep(timeout) => {}
        }
        let snapshot = job.snapshot();
        if job_id.is_some_and(|id| snapshot.job_id != id) {
            return Ok(ScheduleResponse::Snapshot { job: None });
        }
        Ok(ScheduleResponse::Snapshot {
            job: Some(snapshot),
        })
    }

    /// 【计划值守】【查询句柄】按 Bot 标识从任务表取出共享句柄。
    fn lookup(&self, bot: &str) -> Option<Arc<job::JobHandle>> {
        lock(&self.inner.jobs).get(bot).cloned()
    }

    /// 【计划值守】【调度器选择】优先使用测试注入调度器，否则按启动配置的隔离根目录构造仓储。
    fn scheduler_for(&self, launch: &BuiltinLaunchConfig) -> BotRuntimeScheduler {
        if let Some(scheduler) = &self.inner.scheduler {
            return scheduler.clone();
        }
        match &launch.personal_root {
            Some(root) => BotRuntimeScheduler::new(
                BotStore::new(root.join("bots")),
                InboxStore::new(root.join("inbox.json")),
                SecretsBroker::new(root.join("secrets.vault.json")),
            ),
            None => BotRuntimeScheduler::default_scheduler(),
        }
    }
}
