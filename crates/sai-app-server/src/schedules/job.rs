//! 【计划值守】【任务执行】单个 Bot 的后台计划循环、快照版本推进和终态结算。

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Result, ensure};
use chrono::Utc;
use sai_core::kernel::{
    BuiltinLaunchConfig,
    ai::LlmClient,
    personal::{BotConfig, BotRuntimeScheduler},
};
use sai_protocol::schedules::{ScheduleJobSnapshot, ScheduleState};
use tokio::sync::watch;

/// 【计划值守】【互斥读取】传入互斥锁，即使发生毒化也取回内部状态，避免后台任务永久失效。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// 【计划值守】【任务句柄】保存单个 Bot 任务的最新快照、版本通知和停止信号。
pub(super) struct JobHandle {
    snapshot: Mutex<ScheduleJobSnapshot>,
    revision_tx: watch::Sender<u64>,
    stop_tx: watch::Sender<bool>,
}

impl JobHandle {
    /// 【计划值守】【创建任务】传入 bot、规范工作目录和值守模式，返回共享句柄及停止信号接收端。
    pub(super) fn new(
        job_id: String,
        bot: String,
        cwd: std::path::PathBuf,
        watch: bool,
    ) -> (Arc<Self>, watch::Receiver<bool>) {
        let snapshot = ScheduleJobSnapshot {
            bot,
            job_id,
            cwd,
            watch,
            state: ScheduleState::Running,
            revision: 0,
            receipts_revision: 0,
            receipts: Vec::new(),
            error: None,
            updated_at: Utc::now(),
        };
        let (revision_tx, _) = watch::channel(0);
        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = Arc::new(Self {
            snapshot: Mutex::new(snapshot),
            revision_tx,
            stop_tx,
        });
        (handle, stop_rx)
    }

    /// 【计划值守】【读取快照】无参数，返回当前任务状态的独立副本，不暴露内部锁。
    pub(super) fn snapshot(&self) -> ScheduleJobSnapshot {
        lock(&self.snapshot).clone()
    }

    /// 【计划值守】【当前状态】无参数，返回当前生命周期阶段。
    pub(super) fn state(&self) -> ScheduleState {
        lock(&self.snapshot).state
    }

    /// 【计划值守】【订阅版本】无参数，返回版本监听器供 Wait 请求等待变化。
    pub(super) fn subscribe_revision(&self) -> watch::Receiver<u64> {
        self.revision_tx.subscribe()
    }

    /// 【计划值守】【停止信号】无参数，向任务循环发送停止通知但不取消已认领执行。
    pub(super) fn signal_stop(&self) {
        self.stop_tx.send_replace(true);
    }

    /// 【计划值守】【标记停止】无参数，若任务仍运行则推进为 Stopping 并返回最新快照。
    pub(super) fn mark_stopping(&self) -> ScheduleJobSnapshot {
        let mut snapshot = lock(&self.snapshot);
        if snapshot.state == ScheduleState::Running {
            snapshot.state = ScheduleState::Stopping;
            Self::bump(&mut snapshot);
        }
        snapshot.clone()
    }

    /// 【计划值守】【推进快照】接收修改闭包，原子更新快照并广播新版本号。
    fn update(&self, edit: impl FnOnce(&mut ScheduleJobSnapshot)) -> ScheduleJobSnapshot {
        let updated = {
            let mut snapshot = lock(&self.snapshot);
            edit(&mut snapshot);
            Self::bump(&mut snapshot);
            snapshot.clone()
        };
        self.revision_tx.send_replace(updated.revision);
        updated
    }

    /// 【计划值守】【版本递增】传入快照引用，更新时间和单调版本号。
    fn bump(snapshot: &mut ScheduleJobSnapshot) {
        snapshot.revision = snapshot.revision.saturating_add(1);
        snapshot.updated_at = Utc::now();
    }

    /// 【计划值守】【交付回执】传入本轮脱敏回执，记录新批次并推进版本。
    pub(super) fn publish_receipts(&self, receipts: Vec<sai_core::kernel::personal::RunReceipt>) {
        self.update(|snapshot| {
            snapshot.receipts_revision = snapshot.receipts_revision.saturating_add(1);
            snapshot.receipts = receipts;
        });
    }

    /// 【计划值守】【写入终态】传入终态和可选脱敏错误，更新快照并通知等待中的客户端。
    pub(super) fn finish(&self, state: ScheduleState, error: Option<String>) {
        self.update(|snapshot| {
            snapshot.state = state;
            snapshot.error = error;
        });
    }
}

/// 【计划值守】【目录复核】传入已确认的规范目录 cwd，拒绝链接改向、无效路径和非 UTF-8 工作目录。
pub(super) fn checked_directory(cwd: &Path) -> Result<&str> {
    ensure!(
        cwd.is_dir() && sai_core::paths::canonicalize_clean(cwd)? == cwd,
        "工作目录已变化，请重新选择"
    );
    cwd.to_str()
        .ok_or_else(|| anyhow::anyhow!("工作目录不是有效的 UTF-8 路径"))
}

/// 【计划值守】【启动复核】传入调度器、请求 bot、配置快照和目录，确认权限、创建时间与档案一致。
pub(super) fn validate_start(
    scheduler: &BotRuntimeScheduler,
    bot: &str,
    config: &BotConfig,
    cwd: &Path,
) -> Result<()> {
    ensure!(
        !bot.trim().is_empty() && bot == config.id,
        "Bot 标识与配置不一致"
    );
    ensure!(
        config.enabled && config.backend == "builtin",
        "需要启用使用内置后端的 Bot"
    );
    ensure!(
        cwd.is_absolute() && cwd.parent().is_some(),
        "请选择本地项目目录"
    );
    let profile = scheduler
        .bots
        .load_bot(bot)?
        .ok_or_else(|| anyhow::anyhow!("Bot 已移除"))?;
    ensure!(
        profile.config.created_at == config.created_at && profile.config == *config,
        "Bot 配置已变更，请刷新后重新确认"
    );
    ensure!(
        profile.config.enabled && profile.config.backend == "builtin",
        "需要启用使用内置后端的 Bot"
    );
    checked_directory(cwd)?;
    Ok(())
}

/// 【计划值守】【执行循环】在后台持续运行一个 Bot 的显式计划任务，每轮重新复核档案和目录。
#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    job: Arc<JobHandle>,
    scheduler: BotRuntimeScheduler,
    bot: String,
    config: BotConfig,
    cwd: std::path::PathBuf,
    watch: bool,
    launch: BuiltinLaunchConfig,
    llm: Arc<dyn LlmClient>,
) {
    let mut stop_rx = job.subscribe_stop();
    let mut first = true;
    let mut stop_requested = false;
    let outcome: Result<()> = loop {
        if *stop_rx.borrow() {
            stop_requested = true;
            break Ok(());
        }
        // 1. 【计划值守】【范围复核】每轮重新读取档案，拒绝同名替换、失效目录和无效 UTF-8
        let cycle = async {
            let profile = scheduler
                .bots
                .load_bot(&bot)?
                .ok_or_else(|| anyhow::anyhow!("Bot 已移除"))?;
            ensure!(
                profile.config.created_at == config.created_at
                    && (!first || profile.config == config),
                "Bot 配置已变更，请刷新后重新确认"
            );
            let path = checked_directory(&cwd)?;
            scheduler
                .run_due_once(&bot, path, llm.clone(), launch.clone())
                .await
        }
        .await;
        let receipts = match cycle {
            Ok(receipts) => receipts,
            Err(error) => break Err(error),
        };
        // 2. 【计划值守】【交付回执】首轮或出现新回执时推进批次版本，供重连客户端增量读取
        if first || !receipts.is_empty() {
            job.publish_receipts(receipts);
        }
        first = false;
        if !watch {
            break Ok(());
        }
        if *stop_rx.borrow() {
            stop_requested = true;
            break Ok(());
        }
        // 3. 【计划值守】【安全停止】等待下一轮间隔，停止请求在已认领执行结算后的边界生效
        let stopped = tokio::select! {
            changed = stop_rx.changed() => changed.is_ok() && *stop_rx.borrow(),
            _ = tokio::time::sleep(Duration::from_secs(10)) => false,
        };
        if stopped {
            stop_requested = true;
            break Ok(());
        }
    };
    match outcome {
        Ok(()) => {
            let state = if stop_requested || job.state() == ScheduleState::Stopping || watch {
                ScheduleState::Stopped
            } else {
                ScheduleState::Completed
            };
            job.finish(state, None);
        }
        Err(error) => {
            let message = scheduler.secrets.redact_output(&error.to_string());
            job.finish(ScheduleState::Failed, Some(message));
        }
    }
}

impl JobHandle {
    /// 【计划值守】【停止监听】无参数，返回任务循环使用的停止信号接收端。
    fn subscribe_stop(&self) -> watch::Receiver<bool> {
        self.stop_tx.subscribe()
    }
}
