//! 【内置内核】【回合依赖】集中管理宿主注入的共享句柄及运行配置访问。

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::mpsc;

use crate::acp::AcpEvent;
use crate::kernel::ai::LlmClient;
use crate::kernel::jev::{HttpJevClient, JevConfig, JevEvaluator};
use crate::kernel::session::compaction::CompactionSettings;
use crate::kernel::session::freehand::ContextFreehandConfig;
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::session::memory_distill_config::MemoryDistillConfig;
use crate::kernel::session::title_config::SessionTitleConfig;
use crate::kernel::tools::background::BackgroundTaskManager;
use crate::kernel::tools::exposure::ToolPolicyConfig;
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::tools::skill_policy::SkillPolicyConfig;
use crate::kernel::tools::web::WebRuntime;
use crate::kernel::tools::{InteractiveHost, ToolRegistry};

use super::runtime_config::SharedRuntimeConfig;

/// 驱动单个内置回合所需的全部共享依赖。
#[derive(Clone)]
pub struct LoopRuntime {
    pub llm: Arc<dyn LlmClient>,
    pub tools: Arc<ToolRegistry>,
    pub host: Arc<dyn InteractiveHost>,
    pub file_locks: Arc<FileLockTable>,
    pub background_tasks: BackgroundTaskManager,
    pub store: Option<JsonlSessionStore>,
    pub event_tx: mpsc::UnboundedSender<AcpEvent>,
    pub extra_env: Vec<(String, String)>,
    pub compaction: CompactionSettings,
    /// 线程安全的共享配置状态（支持模型调用 `reload_config` 与 `/connect` 无重启热重载）
    pub config: SharedRuntimeConfig,
    /// 可选注入的 Jev 评估器（单测可注入 Mock，生产按 `config.jev_config()` 自动构建 `HttpJevClient`）
    pub jev_evaluator: Option<Arc<dyn JevEvaluator>>,
    /// 跨会话记忆文件根目录
    pub memories_dir: PathBuf,
    /// 可选的宿主 Worker 编排桥接（供内置原生 `worker` 工具直连宿主 `WorkerRuntime`）
    pub worker_bridge: Option<Arc<dyn crate::worker::bridge::WorkerHostBridge>>,
    /// 多供应商网络搜索与抓取运行时句柄（支持 `reload_config` 热更新与自定义供应商注入）
    pub web_runtime: Arc<WebRuntime>,
    /// 由宿主绑定当前会话的文件发送通道，未绑定时禁止外发
    pub im_runtime: Option<Arc<crate::kernel::tools::im::ImOutboundRuntime>>,
    /// 当前内核实例所处的 Worker 嵌套派生深度（主会话为 `0`）
    pub worker_depth: usize,
}

impl LoopRuntime {
    /// 获取当前最新生效的单指令文件路径（热重载后即时反映最新配置）。
    pub fn instruction_file(&self) -> Option<PathBuf> {
        self.config.instruction_file()
    }

    /// 获取当前最新生效的自定义开头内置系统提示词（未自定义时返回 `None`）。
    pub fn base_prompt(&self) -> Option<String> {
        self.config.base_prompt()
    }

    /// 获取当前最新生效的 Jev System One 路由与审计配置。
    pub fn jev_config(&self) -> JevConfig {
        self.config.jev_config()
    }

    /// 获取当前最新生效的工具暴露策略与 Code Mode 配置。
    pub fn tool_policy(&self) -> ToolPolicyConfig {
        self.config.tool_policy()
    }

    /// 获取当前最新生效的技能 4 态暴露与路由策略配置。
    pub fn skill_policy(&self) -> SkillPolicyConfig {
        self.config.skill_policy()
    }

    /// 获取当前最新生效的会话自动命名与标题模型配置。
    pub fn session_title_config(&self) -> SessionTitleConfig {
        self.config.session_title()
    }

    /// 获取当前最新生效的压缩后跨会话记忆提炼配置。
    pub fn memory_distill_config(&self) -> MemoryDistillConfig {
        self.config.memory_distill()
    }

    /// 获取当前最新生效的实验性 FreeHand 上下文自管理配置。
    pub fn freehand_config(&self) -> ContextFreehandConfig {
        self.config.freehand_config()
    }

    /// 解析当前可用的 Jev System One 评估器（优先使用显式注入实例，其次按最新配置自动构建 HTTP 客户端）。
    pub fn resolve_jev_evaluator(&self) -> Option<Arc<dyn JevEvaluator>> {
        if let Some(eval) = &self.jev_evaluator {
            return Some(Arc::clone(eval));
        }
        let conn = self.jev_config().resolve_connection().ok()?;
        HttpJevClient::new(&conn)
            .ok()
            .map(|c| Arc::new(c) as Arc<dyn JevEvaluator>)
    }
}
