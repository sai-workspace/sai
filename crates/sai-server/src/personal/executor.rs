//! 【Personal Agent】【守护进程自动执行调度器】消费后台 `PersonalRuntimeEvent::DueAutomation`，
//! 通过并发防重入锁安全拉起 `sai-core` 无头回合执行到期 `LookAround` / `MemoryUpkeep` / `Routine`，
//! 执行完毕后自动将新产出的 `Needs You` 建议广播至免 FCM 移动端推送队列。

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::kernel::ai::{HttpLlmClient, LlmClient};
use sai_core::kernel::personal::{HeadlessBotRunOutcome, UpNextItem, run_headless_bot_automation};

use crate::push::{PushQueueManager, triggers};

use super::PersonalDaemonService;

/// 守护进程侧无头自动化任务执行协调器（带 `(bot_id, automation_id)` 并发防重入保护）。
#[derive(Clone)]
pub struct AutomationExecutor {
    in_flight: Arc<Mutex<HashSet<(String, String)>>>,
    llm: Arc<dyn LlmClient>,
    launch: BuiltinLaunchConfig,
    default_cwd: String,
}

/// RAII 并发槽位释放守卫，确保无论正常完成还是发生异常都会归还槽位。
struct InFlightGuard {
    in_flight: Arc<Mutex<HashSet<(String, String)>>>,
    key: (String, String),
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = self.in_flight.lock() {
            set.remove(&self.key);
        }
    }
}

impl AutomationExecutor {
    /// 构造守护进程自动化执行协调器。
    ///
    /// 参数:
    /// - `llm`: 可选覆盖 LLM 客户端（为空时使用生产 `HttpLlmClient::new()`）
    /// - `launch`: 内核模型与策略配置
    /// - `default_cwd`: 执行默认工作目录
    ///
    /// 返回:
    /// - 初始化完成的 [`AutomationExecutor`]
    pub fn new(
        llm: Option<Arc<dyn LlmClient>>,
        launch: BuiltinLaunchConfig,
        default_cwd: String,
    ) -> Self {
        Self {
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            llm: llm.unwrap_or_else(|| Arc::new(HttpLlmClient::new())),
            launch,
            default_cwd,
        }
    }

    /// 异步派发一条已到期的 [`UpNextItem`]（同一 `(bot_id, automation_id)` 已在执行时静默跳过）。
    ///
    /// 参数:
    /// - `personal`: Personal Agent 守护服务上下文
    /// - `due`: 到期的计划条目
    /// - `push`: 免 FCM 移动端推送队列管理器
    pub fn dispatch_due(
        &self,
        personal: Arc<PersonalDaemonService>,
        due: UpNextItem,
        push: Arc<PushQueueManager>,
    ) {
        let key = (due.bot_id.clone(), due.automation_id.clone());
        {
            let mut set = self.in_flight.lock().expect("AutomationExecutor 锁中毒");
            if !set.insert(key.clone()) {
                return;
            }
        }

        let guard = InFlightGuard {
            in_flight: Arc::clone(&self.in_flight),
            key,
        };
        let llm = Arc::clone(&self.llm);
        let launch = self.launch.clone();
        let cwd = self.default_cwd.clone();

        tokio::spawn(async move {
            let _slot = guard;
            let outcome =
                run_headless_bot_automation(&personal.scheduler, &due, llm, launch, cwd, None)
                    .await;
            if let Ok(HeadlessBotRunOutcome::LookAroundCompleted {
                suggested_to_inbox: true,
                ..
            }) = outcome
                && let Ok(pending) = personal.scheduler.inbox.list_pending_now(Some(&due.bot_id))
                && let Some(latest) = pending.first()
                && let Ok(Some(bot)) = personal.scheduler.bots.load_bot(&due.bot_id)
            {
                push.broadcast_with(
                    triggers::from_needs_you_item(latest),
                    bot.config.preferences.notifications,
                );
            }
        });
    }
}
