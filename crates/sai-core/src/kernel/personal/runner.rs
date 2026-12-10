//! 【Personal Agent】【后台 Tokio 调度循环】以低占用事件驱动方式定期扫描到期 `Up Next` 任务
//! 与 `Needs You` 收件箱变更，并向宿主（`sai-daemon` / `sai-tui` / `Winc`）发送结构化通知。

use std::collections::HashSet;
use std::time::Duration;

use chrono::Utc;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::automations::UpNextItem;
use super::scheduler::BotRuntimeScheduler;

/// 后台调度循环向宿主发出的运行时事件。
#[derive(Debug, Clone)]
pub enum PersonalRuntimeEvent {
    /// 某项自动化任务（例行任务 / `Look around` / `Memory upkeep`）已到期，等待宿主派发执行
    DueAutomation(UpNextItem),
    /// 全局 `Needs You` 待处理数量或最新条目发生变化，供侧栏角标与外部通道推送刷新
    InboxPendingUpdated {
        pending_count: usize,
        latest_pending_id: Option<String>,
    },
    /// 单次巡检读写失败的诊断消息（不中断后台循环）
    TickError(String),
}

/// 后台 Personal Agent 调度器运行句柄，支持优雅停止与任务回收。
pub struct PersonalRunnerHandle {
    shutdown_tx: Option<oneshot::Sender<()>>,
    join: Option<JoinHandle<()>>,
}

impl PersonalRunnerHandle {
    /// 停止后台调度循环并等待其退出。
    pub async fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.await;
        }
    }

    /// 异步触发关闭信号而不阻塞当前线程（适用于 GUI/TUI 析构路径）。
    pub fn signal_stop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for PersonalRunnerHandle {
    fn drop(&mut self) {
        self.signal_stop();
    }
}

/// 启动后台 Personal Agent 调度巡检循环。
///
/// 参数:
/// - `scheduler`: 绑定本地存储路径的调度协调器
/// - `tick_interval`: 巡检间隔（建议生产环境 `15s~30s`，测试可设为 `50ms`）
/// - `event_tx`: 向宿主投递 [`PersonalRuntimeEvent`] 的异步通道发送端
///
/// 返回:
/// - 用于生命周期管理的 [`PersonalRunnerHandle`]
pub fn spawn_personal_scheduler_loop(
    scheduler: BotRuntimeScheduler,
    tick_interval: Duration,
    event_tx: mpsc::UnboundedSender<PersonalRuntimeEvent>,
) -> PersonalRunnerHandle {
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
    let interval_dur = tick_interval.max(Duration::from_millis(20));

    let join = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval_dur);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        // 1. 记录已发射过的 (bot_id, automation_id, fire_ts) 防止同一到期窗口重复广播
        let mut emitted_due_keys: HashSet<(String, String, i64)> = HashSet::new();
        let mut last_inbox_sig: Option<(usize, Option<String>)> = None;

        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    break;
                }
                _ = ticker.tick() => {
                    let now = Utc::now();

                    // 2. 扫描到期自动化计划，仅对未广播过的到期窗口发出事件
                    match scheduler.collect_due_runs(now) {
                        Ok(due_items) => {
                            let active_keys: HashSet<(String, String, i64)> = due_items
                                .iter()
                                .map(|item| {
                                    (
                                        item.bot_id.clone(),
                                        item.automation_id.clone(),
                                        item.next_fire_at.timestamp(),
                                    )
                                })
                                .collect();
                            // 清理已经完成或过期不再处于到期集合中的旧去重键
                            emitted_due_keys.retain(|k| active_keys.contains(k));

                            for item in due_items {
                                let key = (
                                    item.bot_id.clone(),
                                    item.automation_id.clone(),
                                    item.next_fire_at.timestamp(),
                                );
                                if emitted_due_keys.insert(key)
                                    && event_tx.send(PersonalRuntimeEvent::DueAutomation(item)).is_err()
                                {
                                    return;
                                }
                            }
                        }
                        Err(err) => {
                            let _ = event_tx.send(PersonalRuntimeEvent::TickError(format!(
                                "【Personal Agent】【调度巡检】扫描到期任务失败: {err}"
                            )));
                        }
                    }

                    // 3. 扫描 Needs You 收件箱待处理快照，仅在数量或最新条目变更时通知宿主
                    match scheduler.inbox.list_pending(None, now) {
                        Ok(pending) => {
                            let sig = (
                                pending.len(),
                                pending.first().map(|item| item.id.clone()),
                            );
                            if last_inbox_sig.as_ref() != Some(&sig) {
                                last_inbox_sig = Some(sig.clone());
                                if event_tx
                                    .send(PersonalRuntimeEvent::InboxPendingUpdated {
                                        pending_count: sig.0,
                                        latest_pending_id: sig.1,
                                    })
                                    .is_err()
                                {
                                    return;
                                }
                            }
                        }
                        Err(err) => {
                            let _ = event_tx.send(PersonalRuntimeEvent::TickError(format!(
                                "【Personal Agent】【收件箱巡检】读取 Needs You 失败: {err}"
                            )));
                        }
                    }
                }
            }
        }
    });

    PersonalRunnerHandle {
        shutdown_tx: Some(shutdown_tx),
        join: Some(join),
    }
}
