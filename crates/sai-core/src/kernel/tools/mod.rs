//! 【内置内核】【工具注册与契约】定义内置工具 trait、风险类别、并发调度属性、6 态暴露面、
//! 运行时桥接、交互宿主接口与路径解析，并装配全套编码、补丁、记忆、技能与辅助内置工具。

pub mod apply_patch;
pub mod background;
pub mod bash;
pub mod bm25;
pub(crate) mod bot_items;
pub(crate) mod bot_self;
pub(crate) mod bot_shell;
pub mod discovery;
pub mod edit;
pub mod exposure;
pub mod file_lock;
pub mod freehand;
pub mod history;
mod history_bm25;
pub mod im;
pub mod image_norm;
pub mod interactive;
pub mod manage_task;
pub mod memory;
pub mod memory_scope;
pub mod memory_store;
pub mod path_guard;
pub mod read;
pub mod reload_config;
pub mod router;
pub mod search;
pub mod shell;
pub mod skill_policy;
pub mod skills;
pub mod truncate;
pub mod utility;
pub mod web;
pub mod worker;
pub mod write;

use std::borrow::Cow;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::watch;

use crate::acp::{ElicitationRequest, PermissionRequest, PlanItem, ToolDiff, ToolImage};

use super::ai::{ContentBlock, ToolSchema};
use exposure::{ToolExposure, ToolSearchMeta};
use file_lock::FileLockTable;
use router::DeferredToolHit;

/// 单个工具在同批多次调用时的并发策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolExecutionMode {
    /// 允许与同批其他并行工具在共享读锁下并发执行
    Parallel,
    /// 在独占写屏障下串行执行（仅隔离其前后段，如交互式提问与目标写工具）
    Sequential,
}

/// 工具操作风险分类，用于执行模式（default/accept-edits/plan）与权限策略判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRisk {
    Read,
    Search,
    Edit,
    Write,
    Execute,
    Interactive,
}

impl ToolRisk {
    /// 映射为前端与 Worker 护栏统一识别的 ACP `kind` 标签。
    pub const fn acp_kind(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Search => "search",
            Self::Edit => "edit",
            Self::Write => "write",
            Self::Execute => "execute",
            Self::Interactive => "other",
        }
    }

    /// 是否会对工作区文件或系统环境产生变更副作用。
    pub const fn is_mutating(self) -> bool {
        matches!(self, Self::Edit | Self::Write | Self::Execute)
    }
}

/// 工具单次执行完成后的结构化产出。
#[derive(Debug, Clone)]
pub struct ToolOutput {
    /// 回传给 LLM 的内容块（支持文本与多模态图片）
    pub content: Vec<ContentBlock>,
    /// 是否执行失败（将以 `isError: true` 告知 LLM）
    pub is_error: bool,
    /// 面向前端展示的简洁文本摘要
    pub display_output: String,
    /// 附带的文件结构化差异列表（直连前端 `ToolDiff` 渲染）
    pub diffs: Vec<ToolDiff>,
    /// 附带的图片附件列表（直连前端内联图片预览）
    pub images: Vec<ToolImage>,
    /// 若本批所有工具均设置 `terminate = true`，循环提前收尾不再追问模型
    pub terminate: bool,
    /// 工具已移交后台持续运行：本次仅向模型返回任务句柄，不向前端发送终态事件
    pub keep_open: bool,
}

impl ToolOutput {
    /// 构造标准纯文本成功结果。
    pub fn ok_text(text: impl Into<String>) -> Self {
        let s = text.into();
        Self {
            content: vec![ContentBlock::Text { text: s.clone() }],
            is_error: false,
            display_output: s,
            diffs: Vec::new(),
            images: Vec::new(),
            terminate: false,
            keep_open: false,
        }
    }

    /// 构造已转入后台继续运行的工具返回结果（保留前端 `in_progress` 状态直至后台任务结束）。
    pub fn backgrounded(text: impl Into<String>) -> Self {
        let mut out = Self::ok_text(text);
        out.keep_open = true;
        out
    }

    /// 构造标准纯文本错误结果。
    pub fn err_text(text: impl Into<String>) -> Self {
        let s = text.into();
        Self {
            content: vec![ContentBlock::Text { text: s.clone() }],
            is_error: true,
            display_output: s,
            diffs: Vec::new(),
            images: Vec::new(),
            terminate: false,
            keep_open: false,
        }
    }
}

/// 前端交互响应（来自 TUI 或微信端对 `ask_user` 表单的答复）。
#[derive(Debug, Clone)]
pub struct ElicitationAnswer {
    pub action: String,
    pub content: Option<Value>,
}

/// 异步宿主回调 Future 别名。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 内核工具与外层宿主（TUI / Worker / 微信）交互的异步桥接接口。
pub trait InteractiveHost: Send + Sync {
    /// 发起一次权限审批请求并异步等待用户或 Worker 策略裁决（返回选中的 `option_id`）。
    fn request_permission<'a>(&'a self, req: PermissionRequest) -> BoxFuture<'a, Option<String>>;

    /// 发起一次交互式表单提问并异步等待用户提交或取消。
    fn request_elicitation<'a>(
        &'a self,
        req: ElicitationRequest,
    ) -> BoxFuture<'a, Option<ElicitationAnswer>>;

    /// 推送最新结构化任务清单至前端 Todo 停靠栏。
    fn update_plan(&self, session_id: &str, items: Vec<PlanItem>);
}

/// `get_context_remaining` 工具查询的上下文预算快照。
#[derive(Debug, Clone)]
pub struct ContextRemainingSnapshot {
    pub model: String,
    pub context_window: u64,
    pub effective_limit: u64,
    pub estimated_used: u64,
    pub remaining_tokens: u64,
    pub auto_compact_threshold: u64,
    pub auto_compact_enabled: bool,
}

/// 解耦工具层与会话/Jev/CodeMode 控制面的运行期桥接契约。
pub trait KernelRuntimeBridge: Send + Sync {
    /// 标记若干延迟工具已加载并返回本次新增工具名列表。
    fn mark_tools_loaded(&self, names: Vec<String>) -> BoxFuture<'_, Vec<String>>;

    /// 标记指定技能已读取全文。
    fn mark_skill_loaded(&self, name: String) -> BoxFuture<'_, ()>;

    /// 读取当前会话精确上下文余量与压缩水位快照。
    fn context_remaining(&self) -> BoxFuture<'_, ContextRemainingSnapshot>;

    /// 在当前会话有效路由快照中执行 BM25 延迟工具检索。
    fn search_deferred_tools(&self, query: &str, limit: usize) -> Vec<DeferredToolHit>;

    /// 在当前会话有效路由快照中执行带可选命名空间过滤的加权 BM25 延迟工具检索。
    fn search_deferred_tools_filtered(
        &self,
        query: &str,
        namespace: Option<&str>,
        limit: usize,
    ) -> Vec<DeferredToolHit> {
        let _ = namespace;
        self.search_deferred_tools(query, limit)
    }

    /// 发起一次 `request_capability` 能力申请（Jev 优先、BM25 自动兜底）。
    fn request_capability<'a>(&'a self, need: &'a str) -> BoxFuture<'a, ToolOutput>;

    /// 执行一次 Code Mode `exec` 持久 Cell 调用。
    fn execute_code_mode_exec<'a>(
        &'a self,
        call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput>;

    /// 执行一次 Code Mode `wait` 持久 Cell 续等或终止调用。
    fn execute_code_mode_wait<'a>(
        &'a self,
        call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput>;

    /// 读取当前会话生效的技能暴露策略与 Jev 路由开关状态。
    fn skill_policy_state(&self) -> BoxFuture<'_, (skill_policy::SkillPolicyConfig, bool)>;

    /// 校验并热重载磁盘配置（`models.json`、`prefs.json`、`worker-roles.json`、主题与会话路由）。
    fn reload_config<'a>(&'a self, args: Value) -> BoxFuture<'a, ToolOutput>;

    /// 执行实验性 `context_freehand` 模型上下文自管理动作。
    fn execute_context_freehand<'a>(&'a self, _args: Value) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async {
            ToolOutput::err_text("context_freehand 仅在启用 FreeHand 模式的内置会话中可用")
        })
    }
}

/// 运行中用户实时插话（`Ctrl+S` / `steer`）监听句柄，用于让阻塞中的前台工具及时让出控制权。
#[derive(Clone)]
pub struct UserSteerSignal {
    rx: watch::Receiver<u64>,
    already_pending: bool,
}

impl UserSteerSignal {
    /// 构造绑定当前用户插话代数的监听句柄。
    ///
    /// 参数:
    /// - `rx`: 来自 `TurnQueues::subscribe_user_steer()` 的代数监听端
    /// - `already_pending`: 构造时队列中是否已有尚未消费的真实用户插话
    pub fn new(rx: watch::Receiver<u64>, already_pending: bool) -> Self {
        Self {
            rx,
            already_pending,
        }
    }

    /// 返回自构造以来是否收到了新的真实用户插话。
    pub fn has_new_steer(&self) -> bool {
        self.rx.has_changed().unwrap_or(false)
    }

    /// 【内置内核】【重置插话基线】将工具真正进入执行前已到达的插话转为待消费基线，
    /// 保留短宽限期以防止审批放行后的短命令被 0ms 误转后台。
    pub fn rebase_to_current(&mut self) {
        if self.rx.has_changed().unwrap_or(false) {
            let _ = *self.rx.borrow_and_update();
            self.already_pending = true;
        }
    }

    /// 等待用户插话触发：运行中新到达时立即唤醒；若启动前已有排队插话则在 `pending_grace` 后让出前台。
    ///
    /// 参数:
    /// - `pending_grace`: 启动前已有待消费插话时的短宽限时长（允许快命令自然结束，避免误中断）
    pub async fn wait_triggered(&mut self, pending_grace: std::time::Duration) {
        if self.rx.has_changed().unwrap_or(false) {
            return;
        }
        if self.already_pending {
            if pending_grace.is_zero() {
                return;
            }
            tokio::select! {
                biased;
                res = self.rx.changed() => {
                    if res.is_ok() {
                        return;
                    }
                }
                () = tokio::time::sleep(pending_grace) => {
                    return;
                }
            }
        }
        if self.rx.changed().await.is_ok() {
            return;
        }
        std::future::pending::<()>().await
    }
}

/// 传给每个工具执行实例的运行时上下文。
#[derive(Clone)]
pub struct ToolContext {
    pub session_id: String,
    pub cwd: PathBuf,
    /// 【文件工具】【写入范围】仅由本次调用的权限预检提供，默认限制在工作区内
    pub write_scope: path_guard::WriteScope,
    pub extra_env: Vec<(String, String)>,
    pub file_locks: Arc<FileLockTable>,
    pub cancel: watch::Receiver<bool>,
    /// 可选的用户实时插话信号（收到 `Ctrl+S` 等用户插话时让阻塞中的前台命令/等待立即让出前台）
    pub user_steer: Option<UserSteerSignal>,
    pub on_output_delta: Arc<dyn Fn(String) + Send + Sync>,
    pub host: Arc<dyn InteractiveHost>,
    /// 可选的会话级后台任务托管器（生产环境由内核注入，独立单测可置 `None`）
    pub background_tasks: Option<background::BackgroundTaskManager>,
    /// 可选的会话级长程目标（Goal）协调运行时（生产环境由内核注入，独立单测可置 `None`）
    pub goal_runtime: Option<crate::kernel::goal::runtime::GoalRuntimeHandle>,
    /// 可选的会话只读历史回查句柄（供 `history_search`/`history_read` 零额外存储取回归档原文）
    pub session_history: Option<history::SessionHistoryHandle>,
    /// 可选的跨会话记忆存储目录（留空时回退用户配置默认目录）
    pub memories_dir: Option<PathBuf>,
    /// 可选的会话控制面桥接（供 `tool_search`/`request_capability`/`skills_read`/`get_context_remaining`/`exec`/`wait` 使用）
    pub runtime_bridge: Option<Arc<dyn KernelRuntimeBridge>>,
    /// 可选的宿主 Worker 编排桥接（供内置原生 `worker` 工具直连宿主 `WorkerRuntime`）
    pub worker_bridge: Option<Arc<dyn crate::worker::bridge::WorkerHostBridge>>,
    /// 可选的网络搜索与网页抓取多供应商运行时句柄（缺省使用默认配置注册表）
    pub web_runtime: Option<Arc<web::WebRuntime>>,
    /// 由宿主绑定当前会话的文件发送通道，未绑定时禁止外发
    pub im_runtime: Option<Arc<im::ImOutboundRuntime>>,
    /// 当前会话所处的 Worker 嵌套派生深度（主会话为 `0`）
    pub worker_depth: usize,
}

/// 内置 Agent 工具统一接口。
pub trait KernelTool: Send + Sync {
    /// 供模型调用的唯一工具名。
    fn name(&self) -> &'static str;

    /// 面向模型的静态工具功能说明。
    fn description(&self) -> &'static str;

    /// 返回最终面向模型的工具说明（允许 `exec`/`wait` 等元工具携带动态渲染的 TypeScript 声明）。
    fn resolved_description(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.description())
    }

    /// 工具入参 JSON Schema。
    fn parameters(&self) -> Value;

    /// 工具风险等级分类。
    fn risk(&self) -> ToolRisk;

    /// 向前端时间线广播的 ACP 语义类别（默认从风险等级派生，`exec`/`wait` 等专属工具可覆写）。
    fn acp_kind(&self) -> &'static str {
        self.risk().acp_kind()
    }

    /// 结合具体入参计算动态风险等级（默认直接回退静态 `risk()`；多动作工具可按参数分级）。
    fn effective_risk(&self, _args: &Value) -> ToolRisk {
        self.risk()
    }

    /// 工具并发执行策略。
    fn execution_mode(&self) -> ToolExecutionMode {
        ToolExecutionMode::Parallel
    }

    /// 工具默认 6 态暴露面（可被 `ToolPolicyConfig` 与 Jev 路由策略覆写）。
    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Direct
    }

    /// 工具 BM25 检索与 Jev 路由元信息。
    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta::default()
    }

    /// 是否允许参与流式响应阶段的前导只读预执行（默认仅免审批只读并发业务工具开启）。
    fn is_read_only_prefetch_safe(&self) -> bool {
        matches!(self.risk(), ToolRisk::Read | ToolRisk::Search)
            && self.execution_mode() == ToolExecutionMode::Parallel
            && !matches!(
                self.name(),
                discovery::TOOL_SEARCH_NAME
                    | discovery::REQUEST_CAPABILITY_NAME
                    | discovery::INVOKE_TOOL_NAME
                    | reload_config::RELOAD_CONFIG_TOOL_NAME
                    | "skills_read"
                    | "get_context_remaining"
                    | history::HISTORY_SEARCH_TOOL_NAME
                    | history::HISTORY_READ_TOOL_NAME
                    | worker::WORKER_TOOL_NAME
                    | web::WEB_SEARCH_TOOL_NAME
                    | web::WEB_FETCH_TOOL_NAME
            )
    }

    /// 结合具体入参生成前端时间线展示的紧凑标题。
    fn title_for_args(&self, args: &Value) -> String {
        let _ = args;
        self.name().to_string()
    }

    /// 异步执行工具并返回结构化产出。
    fn execute<'a>(
        &'a self,
        call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput>;
}

/// 内置工具注册表（维护有序工具列表与按名称 O(1) 查找）。
#[derive(Clone)]
pub struct ToolRegistry {
    order: Vec<String>,
    tools: HashMap<String, Arc<dyn KernelTool>>,
}

impl ToolRegistry {
    /// 【内置内核】【构建默认工具注册表】注册核心读写执行、多文件补丁、代码检索、交互桥接、
    /// 目标、无损历史回查与 Codex 风格延迟扩展工具集（记忆/技能/上下文预算/时钟）。
    pub fn default_coding_tools() -> Self {
        Self::coding_tools_with_im(true)
    }

    /// 【内置内核】【装配宿主工具】按 `has_im_runtime` 指示的通道可用性返回工具注册表。
    pub(crate) fn coding_tools_with_im(has_im_runtime: bool) -> Self {
        let mut reg = Self {
            order: Vec::new(),
            tools: HashMap::new(),
        };
        // 1. 核心编码、补丁与终端工具（Direct）
        reg.register(Arc::new(read::ReadTool));
        reg.register(Arc::new(write::WriteTool));
        reg.register(Arc::new(edit::EditTool));
        reg.register(Arc::new(apply_patch::ApplyPatchTool));
        reg.register(Arc::new(bash::BashTool));
        reg.register(Arc::new(manage_task::ManageTaskTool));
        reg.register(Arc::new(search::GrepTool));
        reg.register(Arc::new(search::FindTool));
        reg.register(Arc::new(search::LsTool));
        reg.register(Arc::new(interactive::AskUserTool));
        reg.register(Arc::new(interactive::UpdatePlanTool));
        // 1.5 可扩展网络搜索与网页抓取工具（常规模式 Direct；开启 defer_non_core/Jev 时自动延迟按需加载）
        reg.register(Arc::new(web::WebSearchTool));
        reg.register(Arc::new(web::WebFetchTool));
        // 【内置内核】【装配宿主工具】没有外发通道时不改变普通会话的工具清单
        if has_im_runtime {
            reg.register(Arc::new(im::SendFileTool));
        }
        // 2. 长程目标与无损历史回查工具（默认 Direct，开启 Jev 路由或 defer_non_core 时自动转为 Deferred）
        reg.register(Arc::new(crate::kernel::goal::tool::GetGoalTool));
        reg.register(Arc::new(crate::kernel::goal::tool::CreateGoalTool));
        reg.register(Arc::new(crate::kernel::goal::tool::UpdateGoalTool));
        reg.register(Arc::new(crate::kernel::goal::tool::ScheduleWakeTool));
        reg.register(Arc::new(history::HistorySearchTool));
        reg.register(Arc::new(history::HistoryReadTool));
        // 2.5 实验性 FreeHand 模型上下文自管理工具（默认 Hidden，仅开启 FreeHand 时动态提升为 DirectModelOnly）
        reg.register(Arc::new(freehand::ContextFreehandTool));
        // 3. 迁移自 Codex 的按需延迟扩展工具（默认 Deferred，不占初始前缀 Token）
        reg.register(Arc::new(memory::MemoryListTool));
        reg.register(Arc::new(memory::MemorySearchTool));
        reg.register(Arc::new(memory::MemoryReadTool));
        reg.register(Arc::new(memory::MemoryWriteTool));
        reg.register(Arc::new(skills::SkillsListTool));
        reg.register(Arc::new(skills::SkillsReadTool));
        reg.register(Arc::new(reload_config::ReloadConfigTool));
        reg.register(Arc::new(utility::GetContextRemainingTool));
        reg.register(Arc::new(utility::ClockNowTool));
        // 4. 原生并行/异构 Worker 编排工具（默认 Deferred，不占初始前缀 Token）
        reg.register(Arc::new(worker::WorkerTool));
        reg
    }

    /// 注册单个工具实例（同名覆盖并保持注册顺序）。
    pub fn register(&mut self, tool: Arc<dyn KernelTool>) {
        let name = tool.name().to_string();
        if !self.tools.contains_key(&name) {
            self.order.push(name.clone());
        }
        self.tools.insert(name, tool);
    }

    /// 按工具名查找工具实现。
    #[allow(dead_code)]
    pub fn get(&self, name: &str) -> Option<Arc<dyn KernelTool>> {
        self.tools.get(name).cloned()
    }

    /// 按注册顺序遍历全部已注册工具。
    pub fn iter(&self) -> impl Iterator<Item = Arc<dyn KernelTool>> + '_ {
        self.order
            .iter()
            .filter_map(|name| self.tools.get(name).cloned())
    }

    /// 按注册顺序导出全部默认 `Direct` 工具的 LLM Schema 定义（兼容独立单测）。
    #[allow(dead_code)]
    pub fn schemas(&self) -> Vec<ToolSchema> {
        self.iter()
            .filter(|t| t.default_exposure().is_direct())
            .map(|t| ToolSchema {
                name: t.name().to_string(),
                description: t.resolved_description().into_owned(),
                parameters: t.parameters(),
            })
            .collect()
    }

    /// 返回全部默认 `Direct` 工具名称列表（兼容独立单测）。
    #[allow(dead_code)]
    pub fn names(&self) -> Vec<&str> {
        self.order
            .iter()
            .filter(|name| {
                self.tools
                    .get(*name)
                    .is_some_and(|t| t.default_exposure().is_direct())
            })
            .map(String::as_str)
            .collect()
    }
}

pub use path_guard::resolve_safe_write_path;

/// 将工具入参路径解析为绝对路径（兼容 `@path` 前缀、`~` 主目录展开与相对路径拼接）。
///
/// 参数:
/// - `cwd`: 当前会话工作区根目录
/// - `raw`: 模型传入的路径文本
///
/// 返回:
/// - 规范解析后的 `PathBuf`
pub fn resolve_tool_path(cwd: &Path, raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_start_matches('@');
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home).join(rest);
    }
    if trimmed == "~"
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home);
    }
    let p = PathBuf::from(trimmed);
    if p.is_absolute() { p } else { cwd.join(p) }
}
