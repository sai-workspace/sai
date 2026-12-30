//! 【内置内核】【模块入口】装配多协议模型层、工具集、树状 JSONL 会话、双层循环与 ACP 适配层，
//! 对外提供进程内原生 `BuiltinBackend` 运行时句柄。

#![allow(missing_docs)]

pub mod adapter;
mod adapter_commands;
mod adapter_history;
pub mod adapter_host;
pub mod adapter_knowledge_cmds;
mod adapter_prompt_inspect;
pub use adapter_prompt_inspect::build_user_llm_message;
mod adapter_runtime;
mod adapter_tree_cmds;
pub mod agent;
pub mod ai;
pub mod code_mode;
pub mod config;
mod config_catalog;
pub mod config_store;
pub mod context_budget;
pub mod discovery;
pub mod goal;
pub mod jev;
pub mod personal;
pub mod prediction;
pub mod session;
pub mod tools;

#[cfg(test)]
mod tests_audit_fixes;
#[cfg(test)]
mod tests_background_search;
#[cfg(test)]
mod tests_btw;
#[cfg(test)]
mod tests_builtin_skills;
#[cfg(test)]
mod tests_code_mode;
#[cfg(test)]
mod tests_code_mode_upgrades;
#[cfg(test)]
mod tests_codex_tools;
#[cfg(test)]
mod tests_compaction_progress;
#[cfg(test)]
mod tests_compaction_summary;
#[cfg(test)]
mod tests_compaction_tools;
#[cfg(test)]
mod tests_connect;
#[cfg(test)]
mod tests_e2e;
#[cfg(test)]
mod tests_e2e_async;
#[cfg(test)]
mod tests_e2e_helpers;
#[cfg(test)]
mod tests_external_writes;
#[cfg(test)]
mod tests_goal_tools;
#[cfg(test)]
mod tests_im_tools;
#[cfg(test)]
mod tests_jev;
#[cfg(test)]
mod tests_jev_audit;
#[cfg(test)]
mod tests_jev_helpers;
#[cfg(test)]
mod tests_memory_distill;
#[cfg(test)]
mod tests_parallel_tools;
#[cfg(test)]
mod tests_prediction;
#[cfg(test)]
mod tests_prefix_cache;
#[cfg(test)]
mod tests_prefix_cache_helpers;
#[cfg(test)]
mod tests_prefix_cache_idle;
#[cfg(test)]
mod tests_prefix_wire;
#[cfg(test)]
mod tests_reload_config;
#[cfg(test)]
mod tests_session_lifetime;
#[cfg(test)]
mod tests_session_title;
#[cfg(test)]
mod tests_skill_policy;
#[cfg(test)]
mod tests_steer;
#[cfg(test)]
mod tests_streamed_reads;
#[cfg(test)]
mod tests_tool_images;
#[cfg(test)]
mod tests_unit;
#[cfg(test)]
mod tests_unit_compaction;
#[cfg(test)]
mod tests_unit_helpers;
#[cfg(test)]
mod tests_unit_models;
#[cfg(test)]
mod tests_web_tools;
#[cfg(test)]
mod tests_worker_reply;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::acp::{AcpCommand, AcpEvent};

use ai::{HttpLlmClient, LlmClient};

/// 从 Winc 主配置 (`ai.*`) 桥接注入的模型供应商参数。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct WincAiBridge {
    /// 协议标识（`openai` / `openai-responses` / `anthropic` / `gemini`）
    pub protocol: Option<String>,
    /// 接口基础地址
    pub base_url: Option<String>,
    /// 接口 API 密钥
    pub api_key: Option<String>,
    /// 默认模型 ID
    pub model: Option<String>,
    /// 自定义请求头
    pub headers: std::collections::HashMap<String, String>,
}

/// 内置内核启动参数覆盖项（来自 CLI 参数或宿主继承配置）。
#[derive(Clone, Default)]
pub struct BuiltinLaunchConfig {
    /// 可选默认供应商覆盖（如 `anthropic` / `openai` / `google`）
    pub provider: Option<String>,
    /// 可选默认模型覆盖（支持 `provider/model` 或 `provider/model:thinking` 简写）
    pub model: Option<String>,
    /// 显式指定的启动思考等级，独立于模型 ID 和已保存偏好
    pub thinking: Option<ai::ThinkingLevel>,
    /// 仅对这次启动恢复的会话应用显式模型或等级，其他历史会话保留自己的选择
    pub resume_override: Option<String>,
    /// 启动时已校验的历史会话，仅交给第一个恢复请求，不参与后续配置重载
    pub resume_seed: Option<session::jsonl_store::ResumeSeed>,
    /// 本地时间线需要回放摘要正文和展示无模型压缩的统计信息，默认只发送分割线。
    pub compaction_reports: bool,
    /// 【输入预测】【宿主能力】只有带交互输入框的宿主才请求下一句建议
    pub input_predictions: bool,
    /// 【共享服务】【后台回合】服务端为内部唤醒生成仅用于订阅跟踪的编号，不改变输入来源或工具授权
    pub report_background_turns: bool,
    /// 可选初始执行模式覆盖（如通过 `--yolo` / `--plan` / `--mode` 指定）
    pub default_mode: Option<agent::hooks::ExecutionMode>,
    /// 可选显式指定的单个指令文件路径（来自 `--instruction-file`，优先级高于配置文件）
    pub instruction_file: Option<PathBuf>,
    /// 可选来自 `prefs.json` 的指令文件路径回退（仅当 CLI 与 `agent.json` 均未配置时生效）
    pub fallback_instruction_file: Option<PathBuf>,
    /// 可选模型文件路径，行为和 ACP 设置按该路径定位，缺省读取用户配置目录
    pub models_path: Option<PathBuf>,
    /// 可选自定义会话落盘根目录（缺省读取用户配置会话目录）
    pub sessions_dir: Option<PathBuf>,
    /// 是否关闭会话落盘（测试或一次性 Worker 场景使用）
    pub ephemeral: bool,
    /// 可选 Jev System One 路由与权限审计配置覆盖
    pub jev: Option<jev::JevConfig>,
    /// 可选工具暴露策略与 Code Mode 模式覆盖
    pub tool_policy: Option<tools::exposure::ToolPolicyConfig>,
    /// 可选技能暴露与 Jev 路由策略覆盖
    pub skill_policy: Option<tools::skill_policy::SkillPolicyConfig>,
    /// 可选会话自动命名与标题模型配置覆盖
    pub session_title: Option<session::title_config::SessionTitleConfig>,
    /// 可选压缩后跨会话记忆提炼配置覆盖
    pub memory_distill: Option<session::memory_distill_config::MemoryDistillConfig>,
    /// 可选多供应商网络搜索与抓取配置覆盖
    pub web: Option<tools::web::WebConfig>,
    /// 可选自定义网络搜索/抓取运行时覆盖（用于宿主插件注入自定义搜索供应商或测试 Mock）
    pub web_runtime: Option<Arc<tools::web::WebRuntime>>,
    /// 由宿主绑定当前会话的文件发送通道，未绑定时禁止外发
    pub im_runtime: Option<Arc<tools::im::ImOutboundRuntime>>,
    /// 可选跨会话记忆存储根目录覆盖（便于测试隔离）
    pub memories_dir: Option<PathBuf>,
    /// 从 Winc `ai.*` 设置桥接注入的供应商/模型配置
    pub winc_bridge: Option<WincAiBridge>,
    /// 可选宿主 Worker 编排桥接（存在时内置内核原生 `worker` 工具直连宿主 `WorkerRuntime`）
    pub worker_bridge: Option<Arc<dyn crate::worker::bridge::WorkerHostBridge>>,
    /// 当前内核实例的 Worker 嵌套派生深度（主会话为 `0`，子 Worker 依次递增）
    pub worker_depth: usize,
    /// 【子代理】【会话授权】派发时主会话已明确允许的操作类别
    pub worker_allowed_kinds: std::collections::HashSet<String>,
    /// 【个人助手】【子代理授权】仅宿主可设置的父级权限上限，不从 RPC 参数反序列化。
    pub worker_guard: Option<Arc<personal::BotExecutionGuard>>,
    /// 若该内置内核实例由父会话或 Bot 作为子代理派生，记录其归属父会话 ID（写入 JSONL `parentSession`）
    pub parent_session_id: Option<String>,
    /// 可选启动时默认绑定的 Personal Bot ID（例如 `sai --bot daily-review`）
    pub default_bot_id: Option<String>,
    /// 可选 Personal Agent 隔离根目录覆盖（为空时读取用户默认 `bots/` 与 `inbox.json`）
    pub personal_root: Option<PathBuf>,
}

impl std::fmt::Debug for BuiltinLaunchConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuiltinLaunchConfig")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("thinking", &self.thinking)
            .field("resume_override", &self.resume_override)
            .field("compaction_reports", &self.compaction_reports)
            .field("input_predictions", &self.input_predictions)
            .field("default_mode", &self.default_mode)
            .field("instruction_file", &self.instruction_file)
            .field("fallback_instruction_file", &self.fallback_instruction_file)
            .field("models_path", &self.models_path)
            .field("sessions_dir", &self.sessions_dir)
            .field("ephemeral", &self.ephemeral)
            .field("jev", &self.jev)
            .field("tool_policy", &self.tool_policy)
            .field("skill_policy", &self.skill_policy)
            .field("session_title", &self.session_title)
            .field("memory_distill", &self.memory_distill)
            .field("web", &self.web)
            .field("web_runtime", &self.web_runtime.is_some())
            .field("im_runtime", &self.im_runtime.is_some())
            .field("memories_dir", &self.memories_dir)
            .field("winc_bridge", &self.winc_bridge)
            .field("worker_bridge", &self.worker_bridge.is_some())
            .field("worker_depth", &self.worker_depth)
            .field("parent_session_id", &self.parent_session_id)
            .field("default_bot_id", &self.default_bot_id)
            .field("personal_root", &self.personal_root)
            .finish()
    }
}

/// 进程内运行的内置内核句柄（通过异步命令通道与后台协调循环通信）。
pub struct BuiltinBackend {
    cmd_tx: mpsc::UnboundedSender<AcpCommand>,
    abort_handle: tokio::task::AbortHandle,
}

impl BuiltinBackend {
    /// 【内置内核】【启动生产内置内核】使用默认多协议 HTTP 客户端拉起进程内 Agent 内核任务。
    ///
    /// 参数:
    /// - `cwd`: 初始工作目录
    /// - `extra_env`: 注入给内置 `bash` 工具的环境变量列表
    /// - `launch`: 启动配置覆盖项
    /// - `event_tx`: 对外回传 `AcpEvent` 的异步通道
    ///
    /// 返回:
    /// - 成功时返回 `BuiltinBackend` 句柄
    pub fn spawn(
        cwd: String,
        extra_env: Vec<(String, String)>,
        launch: BuiltinLaunchConfig,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
    ) -> Result<Self> {
        let llm: Arc<dyn LlmClient> = Arc::new(HttpLlmClient::new());
        Ok(Self::spawn_inner(
            cwd, extra_env, launch, llm, None, event_tx,
        ))
    }

    /// 使用指定 `LlmClient` 实现启动内置内核（便于端到端单测注入确定性模拟模型）。
    #[allow(dead_code)]
    pub fn spawn_with_client(
        cwd: String,
        extra_env: Vec<(String, String)>,
        launch: BuiltinLaunchConfig,
        llm: Arc<dyn LlmClient>,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
    ) -> Self {
        Self::spawn_with_clients(cwd, extra_env, launch, llm, None, event_tx)
    }

    /// 使用指定 `LlmClient` 与可选 `JevEvaluator` 桩客户端启动内置内核（便于 Jev 路由/审计端到端测试）。
    pub fn spawn_with_clients(
        cwd: String,
        extra_env: Vec<(String, String)>,
        mut launch: BuiltinLaunchConfig,
        llm: Arc<dyn LlmClient>,
        jev_evaluator: Option<Arc<dyn jev::JevEvaluator>>,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
    ) -> Self {
        // 离线模拟测试隔离宿主 ~/.config/sai/models.json，避免误触发线上 Jev、CodeModeOnly 或意外旁路标题调用
        if launch.models_path.is_none() {
            if launch.jev.is_none() {
                launch.jev = Some(jev::JevConfig::default());
            }
            if launch.tool_policy.is_none() {
                launch.tool_policy = Some(tools::exposure::ToolPolicyConfig::default());
            }
        }
        if launch.session_title.is_none() {
            let explicit_file_title = launch
                .models_path
                .as_deref()
                .and_then(config_store::read_models_file)
                .and_then(|doc| doc.title)
                .is_some();
            if !explicit_file_title {
                launch.session_title = Some(session::title_config::SessionTitleConfig::disabled());
            }
        }
        if launch.memory_distill.is_none() {
            let explicit_file_mem = launch
                .models_path
                .as_deref()
                .and_then(config_store::read_models_file)
                .and_then(|doc| doc.memory)
                .is_some();
            if !explicit_file_mem {
                launch.memory_distill =
                    Some(session::memory_distill_config::MemoryDistillConfig::disabled());
            }
        }
        Self::spawn_inner(cwd, extra_env, launch, llm, jev_evaluator, event_tx)
    }

    fn spawn_inner(
        cwd: String,
        extra_env: Vec<(String, String)>,
        launch: BuiltinLaunchConfig,
        llm: Arc<dyn LlmClient>,
        jev_evaluator: Option<Arc<dyn jev::JevEvaluator>>,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<AcpCommand>();
        let join = tokio::spawn(adapter::run_builtin_kernel_with_clients(
            cwd,
            extra_env,
            launch,
            llm,
            jev_evaluator,
            cmd_rx,
            event_tx,
        ));
        Self {
            cmd_tx,
            abort_handle: join.abort_handle(),
        }
    }

    /// 向内核调度任务发送一条异步控制命令。
    ///
    /// 参数:
    /// - `cmd`: 待投递的 `AcpCommand`
    pub fn send(&self, cmd: AcpCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// 优雅通知内核关闭并终止挂起的后台任务。
    pub async fn shutdown(&self) {
        let _ = self.cmd_tx.send(AcpCommand::Shutdown);
        // 1. 【内置内核】【关闭确认】等待协调器完成子进程清理，不以固定的短暂休眠代替退出确认
        if tokio::time::timeout(std::time::Duration::from_secs(5), self.cmd_tx.closed())
            .await
            .is_err()
        {
            self.abort_handle.abort();
        }
    }
}

impl Drop for BuiltinBackend {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(AcpCommand::Shutdown);
        self.abort_handle.abort();
    }
}
