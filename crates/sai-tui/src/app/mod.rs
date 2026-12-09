//! 应用核心状态机：整合 ACP 异步事件、键盘/鼠标交互、斜杠命令与用户偏好持久化。

pub mod acp_config_modal;
mod acp_config_state;
#[cfg(test)]
mod acp_config_tests;
mod acp_pool;
mod backend_switch;
mod codemode_commands;
pub mod codemode_config_ui;
mod commands;
pub mod completion_async;
mod connect;
#[cfg(test)]
mod connect_tests;
mod demo;
mod elicitation;
mod events;
pub mod git_changes;
pub mod goal;
pub mod goal_files;
mod goal_modal_state;
mod jev_config_fields;
pub mod jev_config_ui;
#[cfg(test)]
mod jev_config_tests;
mod keyboard;
mod knowledge_commands;
pub mod knowledge_manager;
mod knowledge_manager_input;
#[cfg(test)]
mod knowledge_manager_tests;
mod local_commands;
pub mod memory_manager_ops;
mod mode_commands;
pub mod model_config;
mod mouse;
mod mouse_media;
mod mouse_overlay;
mod picker;
mod picker_info;
mod prefs;
mod prefs_commands;
pub mod prompt_config_modal;
mod prompt_config_state;
#[cfg(test)]
mod prompt_config_tests;
pub mod prompt_viewer;
#[cfg(test)]
mod prompt_viewer_tests;
mod queue;
mod session_slot;
mod sessions;
#[cfg(test)]
mod sessions_tests;
mod slash_completion;
mod title_commands;
pub mod tree_viewer;
mod tree_viewer_input;
#[cfg(test)]
mod tree_viewer_tests;
pub mod usage_modal;
mod wechat;
mod wechat_audit;
#[cfg(test)]
mod wechat_audit_tests;
mod wechat_commands;
mod wechat_insights;
#[cfg(test)]
mod wechat_insights_tests;
mod wechat_sessions;
#[cfg(test)]
mod wechat_tests;
mod worker_batch;
mod worker_commands;
mod worker_convert;
#[cfg(test)]
mod worker_convert_tests;
mod worker_events;
mod worker_lifecycle;
mod worker_reply;
mod worker_topology;
mod workers;
#[cfg(test)]
mod workers_orchestration_tests;
#[cfg(test)]
mod workers_tests;

pub use acp_config_modal::AcpConfigModalState;
pub use acp_pool::WorkerManager;
pub use backend_switch::PrimaryBackendHost;
pub use connect::{
    CatalogOverlayState, ConnectEvent, ConnectModalState, ConnectRow, ConnectStep, EditFormState,
    FormSlot, ProbeSuccessKind,
};
pub use elicitation::ElicitationState;
pub use goal::{GoalBadgeTone, GoalModalState, GoalViewState};
pub use knowledge_manager::KnowledgeManagerState;
pub use model_config::{ModelConfigModalState, PendingModelFollowup};
pub use prefs::UserPrefs;
pub use prompt_config_modal::PromptConfigModalState;
pub use prompt_viewer::PromptViewerState;
pub use queue::{InFlightPrompt, QueuedMessage, QueuedMode};
pub use session_slot::{
    SessionLiveStatus, SessionSlot, SidebarSessionItem, SidebarWorkerItem, WorkerMeta,
};
pub use tree_viewer::TreeViewerState;
pub use usage_modal::{UsageCacheState, UsageModalState};
pub use wechat::{WechatLoginOverlay, WechatRuntime};

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::acp::{
    ConfigOption, ModeInfo, PermissionRequest, SessionSummary, SlashCommandInfo,
};
use crate::backend::BackendHandle;
use crate::background::BackgroundTracker;
use crate::clipboard::LoadedImage;
use crate::completion::CompletionCache;
use completion_async::CompletionAsyncState;
use git_changes::GitChangesAsyncState;
use crate::input::InputEditor;
use crate::paste::WindowsPasteState;
use crate::transcript::Transcript;
use crate::ui::overlay::PickerState;
use crate::ui::rows::{MdCache, ToolLabelStyle};
use crate::ui::{FrameHits, HoverTarget, TextSelection, ViewState};
use crate::worker::worktree::WorktreeHandle;

#[derive(Debug, Clone)]
pub struct PendingImage {
    pub label: String,
    pub image: LoadedImage,
}

pub struct App {
    pub client: Option<BackendHandle>,
    /// 主后端宿主上下文（支持 `/acp` 热切换与 `/connect` 写盘热重载）
    pub primary_host: PrimaryBackendHost,
    /// 当前前台会话所绑定的 ACP 后端编号（`0` 为宿主默认后端，`>0` 为 Worker 独立后端）
    pub active_backend_id: u64,
    /// 当前前台若正在查看 Worker 会话则携带其编排元数据
    pub active_worker: Option<WorkerMeta>,
    /// 当前前台会话若绑定隔离 Git Worktree 则持有的工作树句柄（脱离 Worker 后保留）
    pub active_worktree: Option<WorktreeHandle>,
    /// 多 ACP Worker 运行时管理器（独立后端池、控制通道环境与 `--wait` 等待者）
    pub workers: WorkerManager,
    pub transcript: Transcript,
    pub editor: InputEditor,
    pub cwd: String,
    pub(super) git_branch_cache: Option<(String, Instant, Option<String>)>,
    pub git_changes: GitChangesAsyncState,
    pub agent_banner: String,
    pub config_options: Vec<ConfigOption>,
    pub modes: Vec<ModeInfo>,
    pub current_mode: String,
    pub fallback_model_name: String,
    pub tier: Option<String>,
    pub available_commands: Vec<SlashCommandInfo>,
    pub recent_sessions: Vec<SessionSummary>,
    /// 后台并行存活的会话槽位表（按 ACP `session_id` 索引，支持零延迟无缝切换）
    pub parallel_sessions: HashMap<String, SessionSlot>,
    pub pending_resume: Option<String>,
    pub background: BackgroundTracker,
    pub subagents: crate::subagent::Tracker,
    pub todo_call_ids: HashSet<String>,
    pub todo_bar_expanded: bool,
    /// 思考块默认是否收起为单行（持久化偏好）
    pub thought_compact: bool,
    /// 待办 Todos 默认是否收起为单行（持久化偏好，默认 `true`）
    pub todos_compact: bool,
    /// 持久化的模型思考等级偏好（重启/新建/恢复会话及切换模型后自动同步至后端）
    pub preferred_thought_level: Option<String>,
    /// 持久化的执行模式偏好（重启/新建/恢复会话后自动同步至主后端）
    pub preferred_mode: Option<String>,
    /// 用户偏好文件中配置的单个指令文件路径（保存其他偏好时原样保留）
    pub instruction_file: Option<String>,
    /// 已自动尝试同步思考等级的 `(session_id, model_value)` 键，防止同一会话+模型循环下发
    pub last_auto_applied_thought: Option<(String, String)>,
    /// 已自动尝试同步执行模式的 `session_id`，防止同一会话重复下发
    pub last_auto_applied_mode: Option<String>,
    pub busy: bool,
    pub queued_mode: QueuedMode,
    pub queued_messages: VecDeque<QueuedMessage>,
    pub in_flight_prompts: Vec<InFlightPrompt>,
    pub next_prompt_id: u64,
    pub async_turn_last_event: Option<Instant>,
    pub async_turn_saw_usage: bool,
    pub connecting: bool,
    pub scroll: usize,
    pub pending_scroll_to_entry: Option<u64>,
    pub sidebar_scroll: usize,
    pub sidebar_changes: crate::ui::sidebar_changes::SidebarChangesState,
    pub auto_follow: bool,
    pub show_sidebar: bool,
    pub tool_labels: ToolLabelStyle,
    pub mouse_capture: bool,
    pub mouse_toggle_pending: Option<bool>,
    pub external_editor_pending: bool,
    pub all_expanded: bool,
    pub started_at: Instant,
    pub toast: Option<(String, bool, Instant)>,
    pub completion_cache: CompletionCache,
    pub completion_async: CompletionAsyncState,
    pub completion_selected: usize,
    pub completion_dismissed_text: Option<String>,
    pub pending_images: Vec<PendingImage>,
    pub image_seq: usize,
    pub windows_paste: WindowsPasteState,
    pub selection: Option<TextSelection>,
    pub hover: HoverTarget,
    pub dragging: bool,
    pub dragging_scrollbar: bool,
    pub picker: Option<PickerState>,
    pub model_config_modal: Option<ModelConfigModalState>,
    pub acp_config_modal: Option<AcpConfigModalState>,
    pub prompt_config_modal: Option<PromptConfigModalState>,
    pub usage_cache: UsageCacheState,
    pub usage_modal: Option<UsageModalState>,
    pub pending_model_config_followup: Option<PendingModelFollowup>,
    pub current_goal: Option<GoalViewState>,
    pub goal_modal: Option<GoalModalState>,
    pub connect_modal: Option<ConnectModalState>,
    pub connect_tx: Option<mpsc::UnboundedSender<ConnectEvent>>,
    /// `/system-prompt` 全屏离屏系统提示词与工具定义阅读器状态
    pub prompt_viewer: Option<PromptViewerState>,
    /// `/skills`、`/memory` 与 `/jev` 全屏离屏交互管理视图状态
    pub knowledge_manager: Option<KnowledgeManagerState>,
    /// `/tree` 全屏离屏交互会话分支树视图状态
    pub tree_viewer: Option<TreeViewerState>,
    pub theme_preview_origin: Option<(String, bool)>,
    pub permission: Option<(PermissionRequest, usize)>,
    pub permission_detail_scroll: usize,
    pub elicitation: Option<ElicitationState>,
    pub wechat: WechatRuntime,
    pub last_ctrl_c: Option<Instant>,
    pub should_quit: bool,
    pub md_cache: MdCache,
    pub last_hits: FrameHits,
}

impl App {
    pub fn new(
        client: Option<BackendHandle>,
        cwd: String,
        pending_resume: Option<String>,
        show_sidebar: bool,
        demo: bool,
    ) -> Self {
        let mut app = Self {
            client,
            primary_host: PrimaryBackendHost {
                current_spec: "builtin".into(),
                is_builtin: true,
                ..PrimaryBackendHost::default()
            },
            active_backend_id: 0,
            active_worker: None,
            active_worktree: None,
            workers: WorkerManager::default(),
            transcript: Transcript::new(),
            editor: InputEditor::new(),
            cwd,
            git_branch_cache: None,
            git_changes: GitChangesAsyncState::default(),
            agent_banner: if demo {
                "Demo 预览模式（内置样例）".into()
            } else {
                "等待握手…".into()
            },
            config_options: Vec::new(),
            modes: Vec::new(),
            current_mode: "default".into(),
            fallback_model_name: if demo {
                "Gemini 4 Neon".into()
            } else {
                "连接中…".into()
            },
            tier: None,
            available_commands: Vec::new(),
            recent_sessions: Vec::new(),
            parallel_sessions: HashMap::new(),
            pending_resume,
            background: BackgroundTracker::default(),
            subagents: Default::default(),
            todo_call_ids: HashSet::new(),
            todo_bar_expanded: false,
            thought_compact: false,
            todos_compact: true,
            preferred_thought_level: None,
            preferred_mode: None,
            instruction_file: None,
            last_auto_applied_thought: None,
            last_auto_applied_mode: None,
            busy: false,
            queued_mode: QueuedMode::default(),
            queued_messages: VecDeque::new(),
            in_flight_prompts: Vec::new(),
            next_prompt_id: 1,
            async_turn_last_event: None,
            async_turn_saw_usage: false,
            connecting: !demo,
            scroll: 0,
            pending_scroll_to_entry: None,
            sidebar_scroll: 0,
            sidebar_changes: Default::default(),
            auto_follow: true,
            show_sidebar,
            tool_labels: ToolLabelStyle::default(),
            mouse_capture: true,
            mouse_toggle_pending: None,
            external_editor_pending: false,
            all_expanded: false,
            started_at: Instant::now(),
            toast: None,
            completion_cache: CompletionCache::default(),
            completion_async: CompletionAsyncState::default(),
            completion_selected: 0,
            completion_dismissed_text: None,
            pending_images: Vec::new(),
            image_seq: 0,
            windows_paste: WindowsPasteState::default(),
            selection: None,
            hover: HoverTarget::None,
            dragging: false,
            dragging_scrollbar: false,
            picker: None,
            model_config_modal: None,
            acp_config_modal: None,
            prompt_config_modal: None,
            usage_cache: UsageCacheState::default(),
            usage_modal: None,
            pending_model_config_followup: None,
            current_goal: None,
            goal_modal: None,
            connect_modal: None,
            connect_tx: None,
            prompt_viewer: None,
            knowledge_manager: None,
            tree_viewer: None,
            theme_preview_origin: None,
            permission: None,
            permission_detail_scroll: 0,
            elicitation: None,
            wechat: WechatRuntime::default(),
            last_ctrl_c: None,
            should_quit: false,
            md_cache: MdCache::new(),
            last_hits: FrameHits::default(),
        };
        if demo {
            app.load_demo_content();
        }
        app
    }

    pub fn toast(&mut self, msg: impl Into<String>, is_error: bool) {
        self.toast = Some((msg.into(), is_error, Instant::now()));
    }

    /// 判断当前会话是否存在正在运行的后台任务（供主循环驱动轻量 250ms 刷新节拍）。
    ///
    /// 返回:
    /// - 有后台任务、活跃子代理、运行中并行会话、前台配置中 Worker 或待处理编排时返回 `true`
    pub fn has_background_tasks(&self) -> bool {
        let has_running_subagent = self.subagents.agents.iter().any(|agent| {
            matches!(
                agent.phase,
                crate::subagent::Phase::Launching | crate::subagent::Phase::Running
            )
        });
        let fg_worker_pending_cfg = self
            .active_worker
            .as_ref()
            .is_some_and(|w| !w.closed && w.pending_config_acks > 0);
        self.background.has_running()
            || (!self.connecting && (self.subagents.watching() || has_running_subagent))
            || fg_worker_pending_cfg
            || self.has_running_parallel_session()
            || self.workers.has_pending_orchestration()
    }

    /// 判断当前是否存在待用户回答的代理提问抽屉（供主循环驱动 32ms Ember 心跳动效）。
    ///
    /// 返回:
    /// - 存在前台提问抽屉时返回 `true`
    pub fn has_active_question(&self) -> bool {
        self.elicitation.is_some()
    }

    /// 判断当前是否处于生成动效活跃态（包含前台回合与后台任务唤醒后的异步续答）。
    ///
    /// 返回:
    /// - 需要显示底行流光状态行并按 32ms 节拍刷新时返回 `true`
    pub fn is_generating(&self) -> bool {
        self.busy || self.async_turn_last_event.is_some()
    }

    /// 返回下一次应用内定时事件（Toast 过期、异步续答静默收尾、Goal 秒表推进等）的剩余等待时长。
    ///
    /// 返回:
    /// - 有待触发定时器时返回 `Some(Duration)`，完全无定时需求时返回 `None`
    pub fn next_timer_delay(&self) -> Option<Duration> {
        let mut min_delay: Option<Duration> = None;
        let mut consider = |d: Duration| {
            min_delay = Some(match min_delay {
                Some(cur) => cur.min(d),
                None => d,
            });
        };
        if let Some((_, _, at)) = &self.toast {
            let rem = Duration::from_secs(3).saturating_sub(at.elapsed());
            consider(rem);
        }
        if let Some(last_ev) = self.async_turn_last_event
            && !self.busy
            && !self.background.has_foreground_tool()
            && self.elicitation.is_none()
            && self.permission.is_none()
        {
            let limit = session_slot::async_turn_idle_limit(
                self.async_turn_saw_usage,
                &self.transcript.entries,
            );
            consider(limit.saturating_sub(last_ev.elapsed()));
        }
        if let Some(gv) = &self.current_goal
            && gv.goal.status == crate::acp::ThreadGoalStatus::Active
        {
            let elapsed_ms = gv.observed_at.elapsed().as_millis() as u64;
            let rem_ms = 1000 - (elapsed_ms % 1000);
            consider(Duration::from_millis(rem_ms.max(50)));
        }
        if let Some(bg_delay) = self.next_parallel_timer_delay() {
            consider(bg_delay);
        }
        if let Some(w_delay) = self.next_worker_timer_delay() {
            consider(w_delay);
        }
        if let Some(u_delay) = self.next_usage_timer_delay() {
            consider(u_delay);
        }
        if let Some(g_delay) = self.next_git_changes_timer_delay() {
            consider(g_delay);
        }
        min_delay
    }

    /// 推进应用内定时状态：清理已过期的 Toast、后台并行会话计时器，以及异步续答静默收尾。
    ///
    /// 返回:
    /// - 状态发生变化（需要重绘一帧）时返回 `true`
    pub fn tick_timers(&mut self) -> bool {
        let mut changed = !self.connecting && self.subagents.poll(self.transcript.session_id.as_deref());
        changed |= self.tick_parallel_session_timers();
        changed |= self.tick_worker_timers();
        changed |= self.poll_usage_events();
        self.tick_git_changes_timer();
        // 1. 清理超时 3 秒的 Toast，确保清除后空闲循环零空转
        if self
            .toast
            .as_ref()
            .is_some_and(|(_, _, at)| at.elapsed() >= Duration::from_secs(3))
        {
            self.toast = None;
            changed = true;
        }
        // 2. 服务端异步续答无 PromptFinished，静默超时且无前台工具/抽屉等待时自动收尾补全 ▣ 结束行
        if let Some(last_ev) = self.async_turn_last_event
            && !self.busy
            && !self.background.has_foreground_tool()
            && self.elicitation.is_none()
            && self.permission.is_none()
        {
            let idle_limit = session_slot::async_turn_idle_limit(
                self.async_turn_saw_usage,
                &self.transcript.entries,
            );
            if last_ev.elapsed() >= idle_limit {
                self.finish_async_turn();
                changed = true;
            }
        }
        changed
    }

    /// 标记服务端在 `busy == false` 期间主动推送了异步续答内容，启用底行流光动效并启动静默收尾计时。
    pub(super) fn mark_async_turn_activity(&mut self) {
        if self.busy || self.connecting {
            return;
        }
        let was_idle = self.async_turn_last_event.is_none();
        if was_idle {
            self.transcript.begin_turn();
            // 若当前展示的是非错误提示（如“后台任务已完成”），让位于实时流光状态行
            if self.toast.as_ref().is_some_and(|(_, is_err, _)| !*is_err) {
                self.toast = None;
            }
        }
        self.async_turn_last_event = Some(Instant::now());
        self.async_turn_saw_usage = false;
        if was_idle {
            self.sync_wechat_state();
        }
    }

    /// 结束当前异步续答回合，闭合未结束的思考块并写入 `▣` 轮次结束行。
    pub(super) fn finish_async_turn(&mut self) {
        if self.async_turn_last_event.take().is_none() {
            return;
        }
        self.async_turn_saw_usage = false;
        let label = self.turn_done_model_label();
        self.transcript.finish_turn(&label, "end_turn", None);
        self.notify_wechat_turn_finished();
        self.sync_wechat_state();
        self.flush_next_queued_message();
    }

    /// 组合写入轮次结束行 `▣` 的模型与思考等级标签。
    ///
    /// 返回:
    /// - 格式化后的模型标签字符串
    pub(super) fn turn_done_model_label(&self) -> String {
        let mut label = self.model_label();
        let effort = self.effort_label();
        if !effort.is_empty() {
            label.push_str(&format!(" ({effort})"));
        }
        label
    }

    pub fn model_label(&self) -> String {
        if let Some(opt) = self
            .config_options
            .iter()
            .find(|c| c.id == "model" || c.category == "model")
        {
            if let Some(choice) = opt.options.iter().find(|o| o.value == opt.current_value) {
                return choice.name.clone();
            }
            if !opt.current_value.is_empty() {
                return opt.current_value.clone();
            }
        }
        self.fallback_model_name.clone()
    }

    pub fn effort_label(&self) -> String {
        if let Some(opt) = self
            .config_options
            .iter()
            .find(|c| c.id == "thought_level" || c.category == "thought_level")
        {
            if let Some(choice) = opt.options.iter().find(|o| o.value == opt.current_value) {
                return choice.name.clone();
            }
            return opt.current_value.clone();
        }
        String::new()
    }

    pub fn mode_label(&self) -> String {
        if let Some(opt) = self
            .config_options
            .iter()
            .find(|c| c.id == "mode" || c.category == "mode")
        {
            if let Some(choice) = opt.options.iter().find(|o| o.value == opt.current_value) {
                return choice.name.clone();
            }
            return opt.current_value.clone();
        }
        self.modes
            .iter()
            .find(|m| m.id == self.current_mode)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| self.current_mode.clone())
    }

    pub fn render(&mut self, frame: &mut ratatui::Frame) {
        if let Some(viewer) = &mut self.prompt_viewer {
            let text_w = crate::ui::prompt_viewer::compute_text_width(frame.area());
            viewer.ensure_rendered_styled(text_w, self.tool_labels);
        }
        if let Some(mgr) = &mut self.knowledge_manager {
            let text_w = crate::ui::knowledge_manager::compute_preview_text_width(frame.area());
            mgr.ensure_preview_rendered_styled(text_w, self.tool_labels);
        }
        if let Some(tree) = &mut self.tree_viewer {
            let text_w = crate::ui::tree_viewer::compute_preview_text_width(frame.area());
            tree.ensure_preview_rendered(text_w);
        }
        let completion_menu = self.active_completion_menu();
        if let Some(menu) = &completion_menu {
            self.completion_selected = self
                .completion_selected
                .min(menu.items.len().saturating_sub(1));
        } else {
            self.completion_selected = 0;
        }
        let git_branch = self.current_git_branch();
        let need_sidebar = self.show_sidebar && frame.area().width >= 115;
        let sidebar_changes_items = if need_sidebar {
            self.resolve_sidebar_changes()
        } else {
            Vec::new()
        };
        let model = self.model_label();
        let effort = self.effort_label();
        let mode = self.mode_label();
        let code_mode_badge = codemode_config_ui::sidebar_badge_for_mode(self.current_code_mode());
        let toast = self.toast.as_ref().and_then(|(m, err, at)| {
            (at.elapsed() < Duration::from_secs(3)).then_some((m.as_str(), *err))
        });
        let permission = self.permission.as_ref().map(|(r, s)| (r, *s));
        let active_pending_images: Vec<&PendingImage> = self
            .pending_images
            .iter()
            .filter(|img| self.editor.text().contains(&img.label))
            .collect();
        let background_tasks = self.background.running_tasks();
        let sidebar_workers = if need_sidebar {
            self.build_sidebar_workers()
        } else {
            Vec::new()
        };
        let sidebar_sessions = if need_sidebar {
            self.build_sidebar_sessions()
        } else {
            Vec::new()
        };
        let active_worker_header = if need_sidebar {
            self.active_worker_header_info()
        } else {
            None
        };
        let parallel_count = self.parallel_session_count();
        let queued_head_preview = self.queued_messages.front().map(QueuedMessage::preview);
        let scroll_target_entry = self.pending_scroll_to_entry.take();
        let view = ViewState {
            transcript: &self.transcript,
            editor: &self.editor,
            cwd: &self.cwd,
            git_branch: git_branch.as_deref(),
            agent_banner: &self.agent_banner,
            model_label: &model,
            effort_label: &effort,
            mode_label: &mode,
            code_mode_badge,
            tier: self.tier.as_deref(),
            busy: self.is_generating(),
            connecting: self.connecting,
            scroll: self.scroll,
            scroll_target_entry,
            sidebar_scroll: self.sidebar_scroll,
            sidebar_changes: self.sidebar_changes,
            sidebar_changes_items: &sidebar_changes_items,
            auto_follow: self.auto_follow,
            show_sidebar: self.show_sidebar,
            todo_bar_expanded: self.todo_bar_expanded,
            dragging_scrollbar: self.dragging_scrollbar,
            tool_labels: self.tool_labels,
            started_at: self.started_at,
            toast,
            background_tasks: &background_tasks,
            subagents: &self.subagents.agents,
            recent_sessions: &self.recent_sessions,
            sidebar_workers: &sidebar_workers,
            sidebar_sessions: &sidebar_sessions,
            active_worker_header: active_worker_header.as_ref(),
            parallel_count,
            completion_menu: completion_menu.as_ref(),
            completion_selected: self.completion_selected,
            pending_images: &active_pending_images,
            queued_mode: self.queued_mode,
            queued_count: self.queued_messages.len(),
            queued_head_preview: queued_head_preview.as_deref(),
            selection: self.selection,
            hover: &self.hover,
            picker: self.picker.as_ref(),
            model_config_modal: self.model_config_modal.as_ref(),
            acp_config_modal: self.acp_config_modal.as_ref(),
            prompt_config_modal: self.prompt_config_modal.as_ref(),
            usage_modal: self.usage_modal.as_ref().map(|m| (m, &self.usage_cache)),
            current_goal: self.current_goal.as_ref(),
            goal_modal: self.goal_modal.as_ref(),
            connect_modal: self.connect_modal.as_ref(),
            prompt_viewer: self.prompt_viewer.as_ref(),
            knowledge_manager: self.knowledge_manager.as_ref(),
            tree_viewer: self.tree_viewer.as_ref(),
            permission,
            permission_detail_scroll: self.permission_detail_scroll,
            elicitation: self.elicitation.as_ref(),
            wechat_login: self.wechat.login_overlay.as_ref(),
        };
        let hits = crate::ui::draw(frame, &view, &mut self.md_cache);
        let max_s = hits
            .total_body_rows
            .saturating_sub(hits.visible_body_rows);
        if let Some(target_row) = scroll_target_entry
            .and_then(|eid| hits.entry_starts.get(&eid).copied())
        {
            self.scroll = target_row.min(max_s);
            self.auto_follow = false;
        } else if self.auto_follow {
            self.scroll = max_s;
        } else {
            self.scroll = self.scroll.min(max_s);
        }
        self.sidebar_scroll = self.sidebar_scroll.min(hits.sidebar.max_scroll);
        self.permission_detail_scroll = self
            .permission_detail_scroll
            .min(hits.overlay.permission.detail_max_scroll);
        if let Some(viewer) = &mut self.prompt_viewer {
            viewer.visible_rows = hits.overlay.prompt_viewer.visible_rows.max(1);
            viewer.max_scroll = hits.overlay.prompt_viewer.max_scroll;
            if hits.overlay.prompt_viewer.text_width > 0 {
                viewer.last_text_width = hits.overlay.prompt_viewer.text_width;
            }
            viewer.scroll = viewer.scroll.min(viewer.max_scroll);
        }
        if let Some(mgr) = &mut self.knowledge_manager {
            mgr.list_visible_rows = hits.overlay.knowledge_manager.list_visible_rows.max(1);
            mgr.list_max_scroll = hits.overlay.knowledge_manager.list_max_scroll;
            mgr.list_scroll = mgr.list_scroll.min(mgr.list_max_scroll);
            mgr.preview_visible_rows = hits.overlay.knowledge_manager.preview_visible_rows.max(1);
            mgr.preview_max_scroll = hits.overlay.knowledge_manager.preview_max_scroll;
            mgr.preview_scroll = mgr.preview_scroll.min(mgr.preview_max_scroll);
        }
        if let Some(tree) = &mut self.tree_viewer {
            tree.list_visible_rows = hits.overlay.tree_viewer.list_visible_rows.max(1);
            tree.list_max_scroll = hits.overlay.tree_viewer.list_max_scroll;
            tree.list_scroll = tree.list_scroll.min(tree.list_max_scroll);
            tree.preview_visible_rows = hits.overlay.tree_viewer.preview_visible_rows.max(1);
            tree.preview_max_scroll = hits.overlay.tree_viewer.preview_max_scroll;
            tree.preview_scroll = tree.preview_scroll.min(tree.preview_max_scroll);
        }
        if let Some(um) = &mut self.usage_modal {
            um.visible_rows = hits.overlay.usage_modal.visible_rows.max(1);
            um.max_scroll = hits.overlay.usage_modal.max_scroll;
            um.scroll = um.scroll.min(um.max_scroll);
        }
        self.last_hits = hits;
    }
}
