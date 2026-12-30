//! 【个人助手】【常驻服务层】聚合 Bot 仓储、收件箱与密钥保险库，供 HTTP 路由与 Bot 监管器共享。

pub mod adopted_session_bridge;
pub mod authz;
pub mod bot_actor;
mod bot_actor_loop;
mod bot_elicitation;
pub mod bot_mailbox;
mod bot_reviews;
mod bot_settings;
mod bot_turn;
mod bot_worker_approval;
pub mod supervisor;
pub mod worker_bridge;

use std::path::PathBuf;

use sai_core::kernel::personal::{BotRuntimeScheduler, BotStore, InboxStore, SecretsBroker};

/// 挂载在服务状态上的 Personal Agent 常驻服务。
#[derive(Debug, Clone)]
pub struct PersonalDaemonService {
    pub scheduler: BotRuntimeScheduler,
}

impl PersonalDaemonService {
    /// 以默认用户配置目录构造服务实例。
    pub fn default_service() -> Self {
        Self {
            scheduler: BotRuntimeScheduler::default_scheduler(),
        }
    }

    /// 以指定根目录构造完全隔离的服务实例。
    ///
    /// 参数:
    /// - `root`: 隔离数据根目录
    ///
    /// 返回:
    /// - 指向 `root` 下独立文件的 PersonalDaemonService
    pub fn with_root(root: PathBuf) -> Self {
        Self {
            scheduler: BotRuntimeScheduler::new(
                BotStore::new(root.join("bots")),
                InboxStore::new(root.join("inbox.json")),
                SecretsBroker::new(root.join("secrets.vault.json")),
            ),
        }
    }
}
