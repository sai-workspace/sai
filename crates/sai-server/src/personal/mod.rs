//! 【Personal Agent】【守护控制面服务层】统一聚合 `sai-core` 调度协调器、
//! HMAC Webhook 离线事件队列与三向正交授权检查，供 HTTP 路由与后台调度循环共享。

mod adopted_session_bridge;
pub mod authz;
pub mod bot_actor;
mod bot_actor_loop;
mod bot_elicitation;
pub mod bot_mailbox;
mod bot_reviews;
mod bot_settings;
mod bot_turn;
mod bot_worker_approval;
pub mod executor;
pub mod supervisor;
pub mod webhooks;
pub mod worker_bridge;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_bot_actor;
#[cfg(test)]
mod tests_im_files;
#[cfg(test)]
mod tests_worker_takeover;

use std::path::PathBuf;

use sai_core::kernel::personal::{BotRuntimeScheduler, BotStore, InboxStore, SecretsBroker};

use self::webhooks::WebhookQueueStore;

/// 挂载在 `ServerAppState` 上的 Personal Agent 常驻控制面服务。
#[derive(Debug, Clone)]
pub struct PersonalDaemonService {
    pub scheduler: BotRuntimeScheduler,
    pub webhooks: WebhookQueueStore,
}

impl PersonalDaemonService {
    /// 以默认用户配置目录构造服务实例。
    pub fn default_service() -> Self {
        Self {
            scheduler: BotRuntimeScheduler::default_scheduler(),
            webhooks: WebhookQueueStore::new(
                sai_core::paths::remote_server_dir().join("webhook_queue.json"),
            ),
        }
    }

    /// 以指定根目录构造完全隔离的服务实例（供集成测试与沙箱使用）。
    ///
    /// 参数:
    /// - `root`: 隔离数据根目录
    ///
    /// 返回:
    /// - 指向 `root` 下独立文件的 [`PersonalDaemonService`]
    pub fn with_root(root: PathBuf) -> Self {
        Self {
            scheduler: BotRuntimeScheduler::new(
                BotStore::new(root.join("bots")),
                InboxStore::new(root.join("inbox.json")),
                SecretsBroker::new(root.join("secrets.vault.json")),
            ),
            webhooks: WebhookQueueStore::new(root.join("webhook_queue.json")),
        }
    }
}
