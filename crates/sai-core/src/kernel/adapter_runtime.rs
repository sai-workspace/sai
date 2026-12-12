//! 【内置内核】【宿主装配】将启动配置与宿主服务组合为回合共享依赖。

use std::sync::Arc;

use tokio::sync::mpsc;

use crate::acp::AcpEvent;

use super::BuiltinLaunchConfig;
use super::agent::loop_runner::LoopRuntime;
use super::agent::runtime_config::SharedRuntimeConfig;
use super::ai::LlmClient;
use super::jev::JevEvaluator;
use super::session::compaction::CompactionSettings;
use super::session::jsonl_store::JsonlSessionStore;
use super::tools::background::{BackgroundTaskCompleted, BackgroundTaskManager};
use super::tools::file_lock::FileLockTable;
use super::tools::{InteractiveHost, ToolRegistry};

/// 【内置内核】【装配回合运行时】将启动参数转换为可供多会话共享的运行时。
///
/// 参数 `launch` 提供启动配置，`extra_env` 提供工具环境变量，`llm` 与 `jev_evaluator` 提供模型服务，
/// `host` 处理交互，`event_tx` 与 `bg_done_tx` 分别接收会话事件和后台任务完成通知。
/// 返回已装配的回合运行时。
pub(super) fn build_loop_runtime(
    launch: BuiltinLaunchConfig,
    extra_env: Vec<(String, String)>,
    llm: Arc<dyn LlmClient>,
    jev_evaluator: Option<Arc<dyn JevEvaluator>>,
    host: Arc<dyn InteractiveHost>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
    bg_done_tx: mpsc::UnboundedSender<BackgroundTaskCompleted>,
) -> LoopRuntime {
    // 1. 【内置内核】【宿主装配】保留启动配置中的存储位置和宿主句柄
    let store = (!launch.ephemeral).then(|| {
        let root = launch
            .sessions_dir
            .clone()
            .unwrap_or_else(crate::paths::kernel_sessions_dir);
        JsonlSessionStore::new(root)
    });
    let memories_dir = launch
        .memories_dir
        .clone()
        .unwrap_or_else(crate::paths::kernel_memories_dir);
    let worker_bridge = launch.worker_bridge.clone();
    let worker_depth = launch.worker_depth;
    let im_runtime = launch.im_runtime.clone();
    let custom_web_runtime = launch.web_runtime.clone();

    // 2. 【内置内核】【宿主装配】构建共享配置，优先使用宿主提供的服务
    let config = SharedRuntimeConfig::new(launch);
    let web_runtime = custom_web_runtime.unwrap_or_else(|| {
        Arc::new(crate::kernel::tools::web::WebRuntime::from_shared_config(
            config.clone(),
        ))
    });

    LoopRuntime {
        llm,
        tools: Arc::new(ToolRegistry::coding_tools_with_im(im_runtime.is_some())),
        host,
        file_locks: Arc::new(FileLockTable::default()),
        background_tasks: BackgroundTaskManager::new(event_tx.clone(), bg_done_tx),
        store,
        event_tx,
        extra_env,
        compaction: CompactionSettings::default(),
        config,
        jev_evaluator,
        memories_dir,
        worker_bridge,
        web_runtime,
        im_runtime,
        worker_depth,
    }
}

/// 【内置内核】【装配调度器】根据启动配置 `launch` 返回使用指定目录或默认目录的个人任务调度器。
pub(super) fn personal_scheduler(
    launch: &BuiltinLaunchConfig,
) -> super::personal::BotRuntimeScheduler {
    match launch.personal_root.as_ref() {
        Some(root) => super::personal::BotRuntimeScheduler::new(
            super::personal::BotStore::new(root.join("bots")),
            super::personal::InboxStore::new(root.join("inbox.json")),
            super::personal::SecretsBroker::new(root.join("secrets.vault.json")),
        ),
        None => super::personal::BotRuntimeScheduler::default_scheduler(),
    }
}
