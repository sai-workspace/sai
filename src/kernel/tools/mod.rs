//! 【内置内核】【工具注册与契约】定义内置工具 trait、风险类别、并发调度属性、交互宿主桥接与路径解析。

pub mod background;
pub mod bash;
pub mod edit;
pub mod file_lock;
pub mod history;
pub mod interactive;
pub mod read;
pub mod search;
pub mod shell;
pub mod truncate;
pub mod write;

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::watch;

use crate::acp::{ElicitationRequest, PermissionRequest, PlanItem, ToolDiff, ToolImage};

use super::ai::{ContentBlock, ToolSchema};
use file_lock::FileLockTable;

/// 单个工具在同批多次调用时的并发策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolExecutionMode {
    /// 允许与同批其他工具并行执行
    Parallel,
    /// 强制整批工具按顺序串行执行（如交互式提问工具）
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

/// 传给每个工具执行实例的运行时上下文。
#[derive(Clone)]
pub struct ToolContext {
    pub session_id: String,
    pub cwd: PathBuf,
    pub extra_env: Vec<(String, String)>,
    pub file_locks: Arc<FileLockTable>,
    pub cancel: watch::Receiver<bool>,
    pub on_output_delta: Arc<dyn Fn(String) + Send + Sync>,
    pub host: Arc<dyn InteractiveHost>,
    /// 可选的会话级后台任务托管器（生产环境由内核注入，独立单测可置 `None`）
    pub background_tasks: Option<background::BackgroundTaskManager>,
    /// 可选的会话级长程目标（Goal）协调运行时（生产环境由内核注入，独立单测可置 `None`）
    pub goal_runtime: Option<crate::kernel::goal::runtime::GoalRuntimeHandle>,
    /// 可选的会话只读历史回查句柄（供 `history_search`/`history_read` 零额外存储取回归档原文）
    pub session_history: Option<history::SessionHistoryHandle>,
}

/// 内置 Agent 工具统一接口。
pub trait KernelTool: Send + Sync {
    /// 供模型调用的唯一工具名。
    fn name(&self) -> &'static str;

    /// 面向模型的工具功能说明。
    fn description(&self) -> &'static str;

    /// 工具入参 JSON Schema。
    fn parameters(&self) -> Value;

    /// 工具风险等级分类。
    fn risk(&self) -> ToolRisk;

    /// 工具并发执行策略。
    fn execution_mode(&self) -> ToolExecutionMode {
        ToolExecutionMode::Parallel
    }

    /// 结合具体入参生成前端时间线展示的紧凑标题。
    fn title_for_args(&self, args: &Value) -> String {
        let _ = args;
        self.name().to_string()
    }

    /// 异步执行工具并返回结构化产出。
    fn execute<'a>(&'a self, call_id: &'a str, args: Value, ctx: ToolContext) -> BoxFuture<'a, ToolOutput>;
}

/// 内置工具注册表（维护有序工具列表与按名称 O(1) 查找）。
pub struct ToolRegistry {
    order: Vec<&'static str>,
    tools: HashMap<&'static str, Arc<dyn KernelTool>>,
}

impl ToolRegistry {
    /// 【内置内核】【构建默认工具注册表】注册核心读写执行、代码检索与交互桥接全套内置工具。
    pub fn default_coding_tools() -> Self {
        let mut reg = Self {
            order: Vec::new(),
            tools: HashMap::new(),
        };
        reg.register(Arc::new(read::ReadTool));
        reg.register(Arc::new(write::WriteTool));
        reg.register(Arc::new(edit::EditTool));
        reg.register(Arc::new(bash::BashTool));
        reg.register(Arc::new(background::ManageTaskTool));
        reg.register(Arc::new(search::GrepTool));
        reg.register(Arc::new(search::FindTool));
        reg.register(Arc::new(search::LsTool));
        reg.register(Arc::new(interactive::AskUserTool));
        reg.register(Arc::new(interactive::UpdatePlanTool));
        reg.register(Arc::new(crate::kernel::goal::tool::GetGoalTool));
        reg.register(Arc::new(crate::kernel::goal::tool::CreateGoalTool));
        reg.register(Arc::new(crate::kernel::goal::tool::UpdateGoalTool));
        reg.register(Arc::new(history::HistorySearchTool));
        reg.register(Arc::new(history::HistoryReadTool));
        reg
    }

    /// 注册单个工具实例（同名覆盖并保持注册顺序）。
    pub fn register(&mut self, tool: Arc<dyn KernelTool>) {
        let name = tool.name();
        if !self.tools.contains_key(name) {
            self.order.push(name);
        }
        self.tools.insert(name, tool);
    }

    /// 按工具名查找工具实现。
    pub fn get(&self, name: &str) -> Option<Arc<dyn KernelTool>> {
        self.tools.get(name).cloned()
    }

    /// 按注册顺序导出全部工具的 LLM Schema 定义。
    pub fn schemas(&self) -> Vec<ToolSchema> {
        self.order
            .iter()
            .filter_map(|name| self.tools.get(name))
            .map(|t| ToolSchema {
                name: t.name().to_string(),
                description: t.description().to_string(),
                parameters: t.parameters(),
            })
            .collect()
    }

    /// 返回当前已注册的全部工具名称列表。
    pub fn names(&self) -> Vec<&'static str> {
        self.order.clone()
    }
}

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
    if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\"))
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
