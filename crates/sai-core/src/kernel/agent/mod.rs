//! 【内置内核】【会话运行时状态】封装单个内置会话的树状历史、模型/思考等级/执行模式、
//! 冻结系统提示词快照、运行期上下文差异基线、永久放行类别集合以及在途回合控制句柄。

mod bot_approval;
pub use bot_approval::resume_approved_action;
mod bot_execution;
pub mod btw_driver;
pub mod compaction_driver;
pub mod hooks;
pub mod jev_bridge;
pub(crate) mod jev_events;
pub mod loop_runner;
mod loop_runtime;
pub mod memory_distill_driver;
pub(crate) mod model_context;
pub mod prompt;
mod runtime_bridge;
pub mod runtime_config;
pub mod runtime_context;
mod streamed_tools;
pub mod title_driver;
mod tool_events;
mod tool_executor;
mod write_permission;

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::acp::PlanItem;
use crate::kernel::ai::{LlmMessage, ModelSpec, ThinkingLevel};
use crate::kernel::code_mode::CodeModeService;
use crate::kernel::goal::runtime::GoalRuntimeHandle;
use crate::kernel::session::{PromptSource, SessionTree};
use crate::kernel::tools::ToolRegistry;
use crate::kernel::tools::exposure::{
    COMPACTION_RECALL_TOOLS, DynamicToolGates, GOAL_TOOLS, SessionToolVisibility, ToolPolicyConfig,
};
use crate::kernel::tools::history::SessionHistoryHandle;
use crate::kernel::tools::router::ToolRouter;
use crate::kernel::tools::shell::ShellSpec;
use crate::kernel::tools::skill_policy::SkillPolicyConfig;

use hooks::ExecutionMode;
use runtime_context::{FrozenSystemPrompt, RuntimeContextBaseline};

/// 单条排队或插话的在途用户输入项。
#[derive(Debug, Clone)]
pub struct QueuedPromptEntry {
    pub prompt_id: u64,
    pub message: LlmMessage,
    pub source: Option<PromptSource>,
}

impl QueuedPromptEntry {
    /// 【会话管理】【记录来源】根据 prompt_id 与原始 message 创建队列项，零编号保留给内核自动输入。
    pub fn new(prompt_id: u64, message: LlmMessage) -> Self {
        Self {
            prompt_id,
            message,
            source: (prompt_id != 0).then_some(PromptSource::User),
        }
    }
}

/// 运行中回合共享的 `steer`（回合间插话）与 `follow_up`（停机前续跑）双队列。
pub struct TurnQueues {
    pub(crate) automatic_goal: bool,
    pub(crate) goal_epoch: u64,
    steering: Mutex<VecDeque<QueuedPromptEntry>>,
    follow_up: Mutex<VecDeque<QueuedPromptEntry>>,
    /// 仅在真实用户主动插话（`prompt_id > 0`，如 `Ctrl+S`）时递增代数，用于即时唤醒阻塞中的前台工具
    user_steer_tx: watch::Sender<u64>,
}

impl Default for TurnQueues {
    fn default() -> Self {
        let (user_steer_tx, _) = watch::channel(0u64);
        Self {
            automatic_goal: false,
            goal_epoch: 0,
            steering: Mutex::new(VecDeque::new()),
            follow_up: Mutex::new(VecDeque::new()),
            user_steer_tx,
        }
    }
}

impl TurnQueues {
    /// 【目标管理】【自动回合】为版本 goal_epoch 创建独立队列，区分主动续行与普通对话。
    pub(crate) fn for_goal(goal_epoch: u64) -> Self {
        Self {
            automatic_goal: true,
            goal_epoch,
            ..Self::default()
        }
    }

    /// 压入一条运行中插话消息（真实用户插话将同步触发前台阻塞工具的即时让出信号）。
    pub fn push_steer(&self, entry: QueuedPromptEntry) {
        let is_user_steer = entry.prompt_id > 0;
        self.steering
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(entry);
        if is_user_steer {
            self.user_steer_tx
                .send_modify(|seq| *seq = seq.wrapping_add(1));
        }
    }

    /// 订阅真实用户插话代数变更通知（用于唤醒正在前台阻塞执行的 `bash` / `manage_task(wait)`）。
    pub fn subscribe_user_steer(&self) -> watch::Receiver<u64> {
        self.user_steer_tx.subscribe()
    }

    /// 检查当前插话队列中是否已有尚未消费的真实用户插话（`prompt_id > 0`）。
    pub fn has_pending_user_steer(&self) -> bool {
        self.steering
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|e| e.prompt_id > 0)
    }

    /// 压入一条回合结束后的后续消息。
    #[allow(dead_code)]
    pub fn push_follow_up(&self, entry: QueuedPromptEntry) {
        self.follow_up
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(entry);
    }

    /// 取出全部待注入的插话消息。
    pub fn drain_steering(&self) -> Vec<QueuedPromptEntry> {
        let mut guard = self
            .steering
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.drain(..).collect()
    }

    /// 取出全部待续跑的 follow-up 消息。
    pub fn drain_follow_up(&self) -> Vec<QueuedPromptEntry> {
        let mut guard = self
            .follow_up
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.drain(..).collect()
    }

    /// 判断 `steer` 与 `follow_up` 两个队列是否均已清空。
    pub fn is_empty(&self) -> bool {
        let s_empty = self
            .steering
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty();
        let f_empty = self
            .follow_up
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty();
        s_empty && f_empty
    }
}

/// 当前正在执行的单会话回合控制句柄。
#[derive(Clone)]
pub struct ActiveTurnHandle {
    pub cancel_tx: watch::Sender<bool>,
    pub queues: Arc<TurnQueues>,
}

/// 单个内置会话的完整内存状态。
pub struct BuiltinSession {
    pub tree: SessionTree,
    pub file_path: Option<PathBuf>,
    /// 首个实际回合需要把显式启动选择记入当前分支
    pub(super) pending_launch_selection: bool,
    pub cwd: String,
    pub model: ModelSpec,
    pub thinking: ThinkingLevel,
    pub mode: ExecutionMode,
    pub always_allowed_kinds: HashSet<String>,
    pub active_turn: Option<ActiveTurnHandle>,
    /// 【会话调试】【最近请求】仅保留当前实例实际发送的主模型请求
    pub(crate) last_request: crate::kernel::ai::request_snapshot::LastRequest,
    /// 手动摘要独立于主回合，保留至请求结算，取消时不提前释放。
    pub(super) manual_compaction_cancel: Option<watch::Sender<bool>>,
    pub goal_runtime: Option<GoalRuntimeHandle>,
    /// 只读历史回查句柄（含回合级连续回查刹车）
    pub history_handle: Option<SessionHistoryHandle>,
    /// 最近一次任务规划待办列表（供 Goal/Plan 感知压缩注入聚焦上下文）
    pub latest_plan: Vec<PlanItem>,
    /// 最近一次实际 LLM 调用结束时间戳（严格衡量真实闲置窗口，避免长回合误判缓存过期）
    pub last_activity_at: Instant,
    /// 从磁盘恢复久置历史会话时预先推导的初始闲置秒数（首轮判断后清零）
    pub restored_idle_secs: u64,
    /// 会话级冻结系统提示词快照（首轮构建并落盘后，整个会话期间永不改写）
    pub frozen_system_prompt: Option<FrozenSystemPrompt>,
    /// 当前上下文窗口已下发的运行期状态基线（模式/日期/磁盘指令与 Skills 指纹）
    pub runtime_context: RuntimeContextBaseline,
    /// 当前会话已解锁延迟工具/已加载技能/已预告记忆状态（随分支持久化）
    pub tool_visibility: SessionToolVisibility,
    /// 当前会话冻结生效的 6 态工具路由器（不可变快照，仅在用户主动切换模式时重建）
    pub tool_router: Arc<ToolRouter>,
    /// 【Shell】【会话配置】工具定义、命令执行和模型提示使用同一份解释器快照
    pub(crate) agent_shell: ShellSpec,
    /// 当前会话生效的工具暴露面与 Code Mode 策略配置
    pub tool_policy: ToolPolicyConfig,
    /// 绑定 Personal Bot 前的基础工具策略快照（解绑 Bot 时原样恢复）
    pub base_tool_policy: Option<ToolPolicyConfig>,
    /// 当前会话生效的技能 4 态暴露与 Jev 路由策略配置
    pub skill_policy: SkillPolicyConfig,
    /// 本会话是否启用 Jev System One 语义前导路由（开启时静态前缀不倾倒全量 Skills XML）
    pub jev_routing_enabled: bool,
    /// 本会话是否启用 Jev System One 权限自动审计
    pub jev_audit_enabled: bool,
    /// 本会话专属的 Code Mode 持久 JS Cell 与跨 Cell `store` 服务
    pub code_mode: CodeModeService,
    /// 当前激活分支路径是否已发生至少一次压缩或微压缩（控制上下文回查工具的自动注入）
    pub has_compacted: bool,
    /// 当前激活分支路径是否存在用户或工具启用的长程 Goal（控制 Goal 工具的自动注入）
    pub has_goal: bool,
    pub(crate) persistent: bool,
    pub(crate) goal_epoch: u64,
    /// `reload_config` 触发后的待刷新标记：通知下一次内层 LLM 步立即检测指令文件与技能盘面变化
    pub pending_disk_context_refresh: bool,
    /// 当前会话是否已尝试过自动标题命名（新建默认 `false`，恢复已有 `Auto`/`Manual` 标题时为 `true`）
    pub auto_title_attempted: bool,
    /// 在途旁路标题请求的取消信号发送端（用户手动 `/rename` 或关闭内核时立即取消防竞态）
    pub title_cancel: Option<watch::Sender<bool>>,
    /// 【输入预测】【取消请求】新回合或分支切换时丢弃发送端，立即结束旧预测
    pub(super) prediction_cancel: Option<watch::Sender<bool>>,
    /// 在途 `/btw` 旁路追问的 `(btw_id, 取消发送端)`，与主回合完全解耦
    pub btw_cancel: Option<(u64, watch::Sender<bool>)>,
    /// 可选挂载的 Personal Agent 运行时安全守卫（普通交互会话为 `None`，零行为影响）
    pub bot_guard: Option<Arc<crate::kernel::personal::BotExecutionGuard>>,
    /// 当前绑定的 Personal Bot 标识（`None` 表示普通交互会话）
    pub active_bot_id: Option<String>,
    /// 当前绑定 Bot 的组装后人设提示词（`SOUL.md` + `MEMORY.md` + `skills/*.md`）
    pub bot_persona_prompt: Option<String>,
}

impl BuiltinSession {
    /// 构建指定初始执行模式的内置会话运行时实例（使用默认工具策略，兼容既有测试与调用方）。
    #[allow(dead_code)]
    pub fn with_mode(
        tree: SessionTree,
        file_path: Option<PathBuf>,
        cwd: String,
        model: ModelSpec,
        thinking: ThinkingLevel,
        mode: ExecutionMode,
    ) -> Self {
        let default_tools = ToolRegistry::default_coding_tools();
        Self::with_runtime_policy(
            tree,
            file_path,
            cwd,
            model,
            thinking,
            mode,
            &default_tools,
            ShellSpec::resolve(None),
            ToolPolicyConfig::default(),
            SkillPolicyConfig::default(),
            false,
            false,
        )
    }

    /// 【内置内核】【带路由策略构建会话】复用已构建的 `ToolRegistry` 组装会话路由器、
    /// 恢复持久化的工具可见性快照，并绑定 Jev 路由/审计开关与独立 Code Mode 服务。
    #[allow(clippy::too_many_arguments)]
    pub fn with_runtime_policy(
        tree: SessionTree,
        file_path: Option<PathBuf>,
        cwd: String,
        model: ModelSpec,
        thinking: ThinkingLevel,
        mode: ExecutionMode,
        tools: &ToolRegistry,
        agent_shell: ShellSpec,
        tool_policy: ToolPolicyConfig,
        skill_policy: SkillPolicyConfig,
        jev_routing_enabled: bool,
        jev_audit_enabled: bool,
    ) -> Self {
        let path = tree.path_to_leaf();
        let restored_idle_secs = infer_restored_idle_secs(&tree);
        let frozen_system_prompt = runtime_context::restore_frozen_system_prompt(&path);
        let tool_visibility = jev_bridge::restore_tool_visibility(&path);
        let has_compacted = tree.has_compaction_history();
        let has_goal = tree.current_goal().is_some();
        let auto_title_attempted = tree.has_ai_or_manual_title();
        let tool_router = Arc::new(ToolRouter::build_with_gates(
            &tools.with_shell(&agent_shell),
            &tool_policy,
            jev_routing_enabled,
            DynamicToolGates {
                has_compacted,
                has_goal,
            },
        ));
        Self {
            tree,
            file_path,
            pending_launch_selection: false,
            cwd,
            model,
            thinking,
            mode,
            always_allowed_kinds: HashSet::new(),
            active_turn: None,
            last_request: Default::default(),
            manual_compaction_cancel: None,
            goal_runtime: None,
            history_handle: None,
            latest_plan: Vec::new(),
            last_activity_at: Instant::now(),
            restored_idle_secs,
            frozen_system_prompt,
            runtime_context: RuntimeContextBaseline::default(),
            tool_visibility,
            tool_router,
            agent_shell,
            tool_policy,
            base_tool_policy: None,
            skill_policy,
            jev_routing_enabled,
            jev_audit_enabled,
            code_mode: CodeModeService::new(),
            has_compacted,
            has_goal,
            persistent: false,
            goal_epoch: 0,
            pending_disk_context_refresh: false,
            auto_title_attempted,
            title_cancel: None,
            prediction_cancel: None,
            btw_cancel: None,
            bot_guard: None,
            active_bot_id: None,
            bot_persona_prompt: None,
        }
    }

    /// 使用当前会话策略、Jev 路由开关与动态门控态（压缩/Goal）原地重建不可变 `ToolRouter` 快照
    /// （供 `/codemode`、`/jev`、`reload_config`、首轮压缩与 Goal 启停后使用）。
    pub fn rebuild_tool_router(&mut self, tools: &ToolRegistry) {
        // 【个人助手】【工具绑定】只扩展本会话快照，共享注册表和下派的子代理保持原样
        let mut scoped = tools.with_shell(&self.agent_shell);
        if let Some(guard) = self.bot_guard.as_ref()
            && self.active_bot_id.as_ref() == Some(&guard.bot_id)
            && let Some(store) = guard.bot_store.as_ref()
        {
            scoped.register(Arc::new(crate::kernel::tools::bot_self::BotSelfTool {
                store: store.clone(),
                id: guard.bot_id.clone(),
                mode: guard.policy.mode,
                secrets: guard.secrets.clone(),
            }));
            scoped.register(Arc::new(crate::kernel::tools::bot_items::BotItems {
                store: store.clone(),
                id: guard.bot_id.clone(),
                mode: guard.policy.mode,
                secrets: guard.secrets.clone(),
            }));
        }
        self.tool_router = Arc::new(ToolRouter::build_with_gates(
            &scoped,
            &self.tool_policy,
            self.jev_routing_enabled,
            DynamicToolGates {
                has_compacted: self.has_compacted,
                has_goal: self.has_goal,
            },
        ));
    }

    /// 根据当前激活分支是否已包含压缩/微压缩节点同步 `has_compacted`；状态翻转时自动重建 `ToolRouter`
    /// 以实现“未压缩隐藏、首轮压缩后自动注入上下文回查工具”。
    ///
    /// 参数:
    /// - `tools`: 内核工具注册表
    ///
    /// 返回:
    /// - 压缩状态发生变化并已重建 `ToolRouter` 时返回 `true`
    pub fn sync_compaction_state(&mut self, tools: &ToolRegistry) -> bool {
        let now_compacted = self.tree.has_compaction_history();
        if now_compacted != self.has_compacted {
            self.has_compacted = now_compacted;
            self.rebuild_tool_router(tools);
            return true;
        }
        false
    }

    /// 根据当前激活分支是否存在持久化 Goal 同步 `has_goal`；状态翻转时自动重建 `ToolRouter`，
    /// 以实现“默认隐藏（开启 Jev 时由 Jev 延迟暴露），用户启用 Goal 后自动注入直连”。
    ///
    /// 参数:
    /// - `tools`: 内核工具注册表
    ///
    /// 返回:
    /// - Goal 激活状态发生变化并已重建 `ToolRouter` 时返回 `true`
    pub fn sync_goal_state(&mut self, tools: &ToolRegistry) -> bool {
        let now_has_goal = self.tree.current_goal().is_some();
        if now_has_goal != self.has_goal {
            self.has_goal = now_has_goal;
            self.rebuild_tool_router(tools);
            return true;
        }
        false
    }

    /// 判断当前会话是否需要向模型提示上下文压缩回查工具（压缩后通过延迟目录按需发现）。
    pub fn has_exposed_history_recall_tools(&self) -> bool {
        self.has_compacted
            && COMPACTION_RECALL_TOOLS.iter().any(|name| {
                self.tool_router.get(name).is_some_and(|e| {
                    e.exposure.is_deferred()
                        || e.exposure.is_direct()
                        || self.tool_visibility.is_tool_loaded(name)
                })
            })
    }

    /// 判断当前会话是否已向模型暴露 Goal 工具（用户已启用 Goal / 策略直连，或已由 Jev 预选/能力申请解锁）。
    pub fn has_exposed_goal_tools(&self) -> bool {
        GOAL_TOOLS.iter().any(|name| {
            self.tool_router.get(name).is_some_and(|e| {
                e.exposure.is_direct() || self.tool_visibility.is_tool_loaded(name)
            })
        })
    }

    /// 返回自上次真实 LLM 响应（或恢复会话末条历史节点）以来经过的闲置时长。
    pub fn idle_elapsed(&self) -> Duration {
        let local = self.last_activity_at.elapsed();
        if self.restored_idle_secs > 0 {
            local.saturating_add(Duration::from_secs(self.restored_idle_secs))
        } else {
            local
        }
    }

    /// 刷新真实活动时间戳并清除恢复态闲置基线（在每次 LLM 响应结束与回合收尾时调用）。
    pub fn touch_activity(&mut self) {
        self.last_activity_at = Instant::now();
        self.restored_idle_secs = 0;
    }

    /// 取消当前在途回合（如存在）。
    pub fn cancel_active_turn(&self) {
        if let Some(tx) = &self.prediction_cancel {
            let _ = tx.send(true);
        }
        if let Some(turn) = &self.active_turn {
            let _ = turn.cancel_tx.send(true);
        }
    }

    /// 【上下文压缩】【取消手动请求】通知正在运行的 `/compact`，不影响主回合，无参数和返回值。
    pub(super) fn cancel_manual_compaction(&self) {
        if let Some(tx) = &self.manual_compaction_cancel {
            let _ = tx.send(true);
        }
    }

    /// 取消当前在途的旁路会话标题生成任务（如存在）。
    pub fn cancel_pending_title(&mut self) {
        if let Some(tx) = self.title_cancel.take() {
            let _ = tx.send(true);
        }
    }

    /// 取消当前在途的 `/btw` 旁路追问任务（如存在，不影响主回合）。
    pub fn cancel_pending_btw(&mut self) {
        if let Some((_, tx)) = self.btw_cancel.take() {
            let _ = tx.send(true);
        }
    }
}

/// 根据恢复会话路径末条节点的持久化时间戳推导真实闲置秒数（新建空白会话返回 0）。
fn infer_restored_idle_secs(tree: &SessionTree) -> u64 {
    let path = tree.path_to_leaf();
    let Some(last) = path.last() else {
        return 0;
    };
    let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&last.timestamp) else {
        return 0;
    };
    let now = chrono::Utc::now().timestamp();
    now.saturating_sub(dt.timestamp()).max(0) as u64
}
