//! 【并行会话】【单会话槽位状态】封装停泊在后台的单个并行会话状态（时间线、输入框草稿、
//! 挂起权限/提问、在途 Prompt 与待发队列），支持后台独立推进流式更新与计时收尾。

use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use crate::acp::{ConfigOption, ModeInfo, PermissionRequest, SessionUpdate, TurnUsage};
use crate::background::BackgroundTracker;
use crate::input::InputEditor;
use crate::transcript::{EntryKind, Transcript, short_id};
use crate::worker::WorkerPermissionPolicy;
use crate::worker::worktree::WorktreeHandle;

use super::{ElicitationState, InFlightPrompt, PendingImage, QueuedMessage};

/// 并行会话在右侧边栏与 `/resume` 选择器中的实时状态分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionLiveStatus {
    /// 等待用户交互输入（存在挂起的权限审批或提问表单）
    WaitingInput,
    /// 正在生成回复、异步续答或有后台任务运行
    Running,
    /// 已在内存中激活且空闲（可零延迟无缝切换；`unread_done` 标识后台刚完成尚未查看）
    ActiveIdle { unread_done: bool },
    /// 历史冷会话（尚未加载到并行会话池，点击后按需恢复）
    Inactive,
}

impl SessionLiveStatus {
    /// 返回用于 `/resume` 选择器与状态提示的简洁中文标签。
    ///
    /// 返回:
    /// - 对应状态的简短标签文本
    ///
    /// 按当前界面语言返回会话实时状态短徽标文案。
    pub const fn badge_label_styled(self, lang: crate::i18n::UiLang) -> &'static str {
        use crate::i18n::t;
        match self {
            Self::WaitingInput => t(lang, "待输入", "Waiting"),
            Self::Running => t(lang, "运行中", "Running"),
            Self::ActiveIdle { unread_done: true } => t(lang, "已完成", "Done"),
            Self::ActiveIdle { unread_done: false } => t(lang, "已激活", "Active"),
            Self::Inactive => t(lang, "未激活", "Idle"),
        }
    }

    #[allow(dead_code)]
    pub const fn badge_label(self) -> &'static str {
        self.badge_label_styled(crate::i18n::UiLang::Zh)
    }

    /// 返回排序优先级（数值越小越靠前，确保待输入与运行中会话始终置顶可见）。
    pub(super) const fn sort_rank(self) -> u8 {
        match self {
            Self::WaitingInput => 0,
            Self::Running => 1,
            Self::ActiveIdle { unread_done: true } => 2,
            Self::ActiveIdle { unread_done: false } => 3,
            Self::Inactive => 4,
        }
    }
}

/// 由 `agy-tui worker spawn` 创建或通过 `attach` 纳管的 Worker 会话专属元数据。
#[derive(Debug, Clone)]
pub struct WorkerMeta {
    pub worker_id: String,
    /// 该 Worker 在 `parallel_sessions` / 前台中的稳定槽位键（派生 Worker 为 `worker:<id>`，纳管普通会话沿用原 `session_id`）
    pub slot_key: String,
    pub name: String,
    pub parent_session_id: String,
    pub acp_label: String,
    pub acp_cmd: String,
    pub role: Option<String>,
    pub group: Option<String>,
    pub scope: Option<String>,
    pub requested_model: Option<String>,
    pub requested_effort: Option<String>,
    pub requested_mode: Option<String>,
    pub permission_policy: WorkerPermissionPolicy,
    pub timeout_secs: Option<u64>,
    pub oneshot: bool,
    pub depth: usize,
    /// 等待 `SetConfigOption` 返回的确认计数，归零后自动派发待发指令
    pub pending_config_acks: usize,
    /// 是否已完成关闭（`--oneshot` 结束后进程退出，槽位保留只读复盘）
    pub closed: bool,
    pub turns_completed: usize,
    /// 已被 `--wait`、`worker wait` 或 `status --last` 消费的最高轮次，用于抑制重复异步回调
    pub consumed_turn: usize,
    /// 本轮开始执行的单调时间戳（用于计算耗时与硬超时熔断）
    pub turn_started_at: Option<Instant>,
    /// 最近一轮总耗时（毫秒）
    pub last_duration_ms: Option<u64>,
    /// 本轮/累计工具调用次数
    pub tool_calls_count: usize,
    /// 最近一轮结束原因（`completed` / `timeout` / `cancelled` / `error` / `rejected`）
    pub exit_reason: Option<String>,
    /// 最近一轮落盘 Artifact 文件路径
    pub last_artifact_path: Option<String>,
    /// 最近一轮采集到的改动文件与 diff 统计
    pub changed_files: Vec<String>,
    pub diff_stat: Option<String>,
    /// 开始等待人工审批/提问的时间戳及是否已推送超时告警
    pub waiting_approval_since: Option<Instant>,
    pub approval_alerted: bool,
    /// 侧栏心跳展示用的最近一次动作摘要（如工具标题）
    pub current_action: Option<String>,
    pub last_reply: Option<String>,
    pub last_error: Option<String>,
    /// 用户直接接管该 Worker 标签页发言时的近期人工消息（已脱敏与裁剪，最多保留 5 条）
    pub recent_human_messages: Vec<String>,
}

impl WorkerMeta {
    /// 记录一条用户直接向该 Worker 标签页发送的人工接管消息（自动脱敏、单行裁剪与相邻去重）。
    ///
    /// 参数:
    /// - `raw`: 用户发送的原始展示文本
    pub(super) fn record_human_takeover(&mut self, raw: &str) {
        let single = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if single.is_empty() {
            return;
        }
        let redacted = sai_core::kernel::personal::redact_secrets(&single);
        let mut clipped: String = redacted.chars().take(400).collect();
        if redacted.chars().count() > 400 {
            clipped.push_str("...");
        }
        if self.recent_human_messages.last().map(String::as_str) == Some(clipped.as_str()) {
            return;
        }
        if self.recent_human_messages.len() >= 5 {
            self.recent_human_messages.remove(0);
        }
        self.recent_human_messages.push(clipped);
    }
}

/// 右侧边栏「Workers」独立分区单条展示快照。
#[derive(Debug, Clone)]
pub struct SidebarWorkerItem {
    pub slot_key: String,
    pub name: String,
    pub acp_label: String,
    pub model_label: String,
    pub role: Option<String>,
    pub group: Option<String>,
    pub is_current: bool,
    pub closed: bool,
    pub has_error: bool,
    pub elapsed_secs: Option<u64>,
    pub current_action: Option<String>,
    pub status: SessionLiveStatus,
}

/// 右侧边栏「Bots」独立分区单条展示快照（常驻 Personal Bot 名称、在线态与活跃 Worker 数）。
#[derive(Debug, Clone)]
pub struct SidebarBotItem {
    pub bot_id: String,
    pub name: String,
    pub online: bool,
    pub active_workers: usize,
    pub is_current: bool,
    pub status: SessionLiveStatus,
}

/// 右侧边栏「最近会话」单条展示快照（融合实时并行会话与历史冷会话）。
#[derive(Debug, Clone)]
pub struct SidebarSessionItem {
    pub session_id: String,
    pub title: String,
    pub updated_at: String,
    pub is_current: bool,
    pub status: SessionLiveStatus,
}

/// 停泊在后台并行会话池中的完整单个会话运行时状态。
pub struct SessionSlot {
    pub session_id: String,
    /// 所属 ACP 后端编号（0 为宿主默认后端，>0 为 Worker 独立后端）
    pub backend_id: u64,
    /// 若该槽位为 Worker 会话则携带其编排元数据
    pub worker: Option<WorkerMeta>,
    /// 若该会话绑定隔离 Git Worktree 则持有的工作树句柄（脱离 Worker 后保留）
    pub worktree: Option<WorktreeHandle>,
    /// 若该槽位绑定常驻 Personal Bot，保留其 `(bot_id, bot_name)` 身份
    pub active_bot: Option<(String, String)>,
    pub cwd: String,
    pub transcript: Transcript,
    pub editor: InputEditor,
    pub pending_images: Vec<PendingImage>,
    pub image_seq: usize,
    pub config_options: Vec<ConfigOption>,
    pub modes: Vec<ModeInfo>,
    pub current_mode: String,
    pub fallback_model_name: String,
    pub background: BackgroundTracker,
    pub subagents: crate::subagent::Tracker,
    pub todo_call_ids: HashSet<String>,
    pub todo_bar_expanded: bool,
    pub busy: bool,
    pub queued_messages: VecDeque<QueuedMessage>,
    pub in_flight_prompts: Vec<InFlightPrompt>,
    pub async_turn_last_event: Option<Instant>,
    pub async_turn_saw_usage: bool,
    pub connecting: bool,
    pub pending_resume: Option<String>,
    pub scroll: usize,
    pub auto_follow: bool,
    pub permission: Option<(PermissionRequest, usize)>,
    pub elicitation: Option<ElicitationState>,
    pub current_goal: Option<super::GoalViewState>,
    pub has_unread_done: bool,
    pub last_activity_at: Instant,
    pub updated_at: String,
}

impl SessionSlot {
    /// 判断该后台会话当前是否正在生成或异步续答。
    ///
    /// 返回:
    /// - 处于生成态返回 `true`
    pub fn is_generating(&self) -> bool {
        self.busy || self.async_turn_last_event.is_some()
    }

    /// 计算该后台会话在右侧边栏展示的实时状态（待输入 > 运行中 > 已激活空闲）。
    ///
    /// 返回:
    /// - 对应的 `SessionLiveStatus`
    pub fn live_status(&self) -> SessionLiveStatus {
        if self.worker.as_ref().is_some_and(|w| w.closed) {
            return SessionLiveStatus::Inactive;
        }
        if self.permission.is_some() || self.elicitation.is_some() {
            SessionLiveStatus::WaitingInput
        } else if self.is_generating()
            || self.connecting
            || self
                .worker
                .as_ref()
                .is_some_and(|w| w.pending_config_acks > 0)
            || self.background.has_running()
            || self.subagents.watching()
        {
            SessionLiveStatus::Running
        } else {
            SessionLiveStatus::ActiveIdle {
                unread_done: self.has_unread_done,
            }
        }
    }

    /// 返回适合在侧边栏或通知中展示的会话标题（Worker 优先展示其名称，普通会话无标题时回退 `#短ID`）。
    ///
    /// 返回:
    /// - 非空展示标题
    pub fn display_title(&self) -> String {
        if let Some(w) = &self.worker {
            return w.name.clone();
        }
        self.transcript
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("#{}", short_id(&self.session_id)))
    }

    /// 当后台槽位属于 Worker 且该消息来自用户主动输入时，登记近期人工接管消息。
    pub(super) fn record_user_takeover_if_worker(&mut self, display_text: &str, is_user: bool) {
        if is_user && let Some(w) = &mut self.worker {
            w.record_human_takeover(display_text);
        }
    }

    pub(super) fn model_label(&self) -> String {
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

    fn effort_label(&self) -> String {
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

    fn turn_done_model_label(&self) -> String {
        let mut label = self.model_label();
        let effort = self.effort_label();
        if !effort.is_empty() {
            label.push_str(&format!(" ({effort})"));
        }
        label
    }

    fn mark_async_turn_activity(&mut self) {
        if self.busy || self.connecting {
            return;
        }
        if self.async_turn_last_event.is_none() {
            self.transcript.begin_turn();
        }
        self.async_turn_last_event = Some(Instant::now());
        self.async_turn_saw_usage = false;
    }

    /// 【并行会话】【后台流式更新】将属于该后台会话的 `SessionUpdate` 原地写入其独立时间线与状态。
    ///
    /// 参数:
    /// - `update`: ACP 会话流式更新事件
    pub fn apply_update(&mut self, update: SessionUpdate) {
        self.last_activity_at = Instant::now();
        self.updated_at = chrono::Utc::now().to_rfc3339();
        match update {
            SessionUpdate::UserMessageChunk {
                text,
                images,
                sent_at_ms,
            } => {
                self.transcript
                    .append_user_chunk_at(&text, images, sent_at_ms);
            }
            SessionUpdate::AgentThoughtChunk(text) => {
                if !text.is_empty() {
                    self.mark_async_turn_activity();
                }
                self.transcript.append_thought(&text);
            }
            SessionUpdate::AgentMessageChunk(text) => {
                if !text.is_empty() {
                    self.mark_async_turn_activity();
                }
                if !self.connecting {
                    self.background.on_agent_message_chunk(&text);
                }
                self.transcript.append_assistant(&text);
            }
            SessionUpdate::ToolCall {
                call_id,
                name,
                title,
                kind,
                status,
                raw_input,
                output,
                diffs,
                images,
            } => {
                if crate::todo::is_todo_tool(&name) {
                    if !call_id.is_empty() {
                        self.todo_call_ids.insert(call_id);
                    }
                    if let Some(items) =
                        crate::todo::extract_plan_items_from_tool(&name, raw_input.as_ref())
                    {
                        if !items.is_empty() {
                            self.mark_async_turn_activity();
                        }
                        self.transcript.update_plan(items);
                    }
                    return;
                }
                let is_active = !matches!(
                    status.trim().to_ascii_lowercase().as_str(),
                    "completed"
                        | "failed"
                        | "error"
                        | "cancelled"
                        | "canceled"
                        | "done"
                        | "succeeded"
                );
                if is_active {
                    self.mark_async_turn_activity();
                }
                let entry_id = self.transcript.upsert_tool(
                    call_id.clone(),
                    Some(name.clone()),
                    Some(title.clone()),
                    Some(kind.clone()),
                    Some(status.clone()),
                    raw_input.clone(),
                    output,
                    diffs,
                );
                self.transcript.attach_tool_images(entry_id, images);
                if let Some(snapshot) = self.transcript.tool_snapshot(&call_id) {
                    self.subagents.update(snapshot);
                }
                if !self.connecting {
                    let _ = self.background.on_tool_event(
                        &call_id,
                        entry_id,
                        Some(&name),
                        Some(&title),
                        Some(&kind),
                        Some(&status),
                        raw_input.as_ref(),
                    );
                }
            }
            SessionUpdate::ToolCallUpdate {
                call_id,
                name,
                title,
                kind,
                status,
                raw_input,
                output,
                diffs,
                images,
            } => {
                let matched_todo = name.as_deref().is_some_and(crate::todo::is_todo_tool)
                    || (!call_id.is_empty() && self.todo_call_ids.contains(&call_id));
                if matched_todo {
                    if !call_id.is_empty() {
                        self.todo_call_ids.insert(call_id);
                    }
                    let tool_name = name.as_deref().unwrap_or("update_steps");
                    if let Some(items) =
                        crate::todo::extract_plan_items_from_tool(tool_name, raw_input.as_ref())
                    {
                        if !items.is_empty() {
                            self.mark_async_turn_activity();
                        }
                        self.transcript.update_plan(items);
                    }
                    return;
                }
                let is_terminal = status.as_deref().is_some_and(|st| {
                    matches!(
                        st.trim().to_ascii_lowercase().as_str(),
                        "completed"
                            | "failed"
                            | "error"
                            | "cancelled"
                            | "canceled"
                            | "done"
                            | "succeeded"
                    )
                });
                if !is_terminal {
                    self.mark_async_turn_activity();
                } else if !self.busy && self.async_turn_last_event.is_some() {
                    // 工具刚返回终态时刷新异步计时并清除旧 usage 标记，防止等待模型下一轮 TTFT 时过早收尾
                    self.async_turn_last_event = Some(Instant::now());
                    self.async_turn_saw_usage = false;
                }
                let entry_id = self.transcript.upsert_tool(
                    call_id.clone(),
                    name.clone(),
                    title.clone(),
                    kind.clone(),
                    status.clone(),
                    raw_input.clone(),
                    output,
                    diffs,
                );
                self.transcript.attach_tool_images(entry_id, images);
                if let Some(snapshot) = self.transcript.tool_snapshot(&call_id) {
                    self.subagents.update(snapshot);
                }
                if !self.connecting {
                    let _ = self.background.on_tool_event(
                        &call_id,
                        entry_id,
                        name.as_deref(),
                        title.as_deref(),
                        kind.as_deref(),
                        status.as_deref(),
                        raw_input.as_ref(),
                    );
                }
            }
            SessionUpdate::ToolCallOutputDelta { call_id, chunk } => {
                if self.transcript.append_tool_output_delta(&call_id, &chunk) {
                    self.mark_async_turn_activity();
                }
            }
            SessionUpdate::ToolCallPreparing { call_id, name } => {
                self.transcript.mark_tool_call_preparing(&call_id, &name);
                self.mark_async_turn_activity();
            }
            SessionUpdate::ToolCallArgumentDelta { call_id, chunk } => {
                self.transcript.append_tool_argument_delta(&call_id, &chunk);
                self.mark_async_turn_activity();
            }
            SessionUpdate::Plan(items) => {
                if !items.is_empty() {
                    self.mark_async_turn_activity();
                }
                self.transcript.update_plan(items);
            }
            SessionUpdate::AvailableCommands(_) => {}
            SessionUpdate::ConfigOptions(opts) => {
                if !opts.is_empty() {
                    self.config_options = opts;
                }
            }
            SessionUpdate::CurrentMode(mode) => {
                self.current_mode = mode;
            }
            SessionUpdate::SessionTitle(title) => {
                if !title.trim().is_empty() {
                    self.transcript.title = Some(title);
                }
            }
            SessionUpdate::Usage { used, size } => {
                self.transcript.context_used = used;
                if size > 0 {
                    self.transcript.context_window = size;
                }
                let window = if size > 0 {
                    size
                } else {
                    self.transcript.context_window
                };
                self.transcript.record_context_usage(used, window);
                if self.async_turn_last_event.is_some() {
                    self.async_turn_saw_usage = true;
                    self.async_turn_last_event = Some(Instant::now());
                }
            }
            SessionUpdate::GoalUpdated(goal) => {
                self.current_goal = goal.map(super::GoalViewState::new);
            }
            SessionUpdate::RequestUsage(usage) => {
                self.transcript.apply_request_usage(&usage);
            }
            SessionUpdate::TurnMetrics(metrics) => {
                self.transcript.apply_turn_metrics(metrics);
            }
            SessionUpdate::GoalTurnStarted {
                round,
                objective,
                tokens_used,
                token_budget,
                time_used_seconds,
            } => {
                if !self.connecting && !self.busy && self.async_turn_last_event.take().is_some() {
                    self.async_turn_saw_usage = false;
                    let label = self.turn_done_model_label();
                    self.transcript.finish_turn(&label, "end_turn", None);
                }
                self.transcript.push_goal_turn(
                    round,
                    objective,
                    tokens_used,
                    token_budget,
                    time_used_seconds,
                );
                if !self.connecting {
                    self.mark_async_turn_activity();
                }
            }
        }
    }

    /// 结束后台会话中指定 `prompt_id` 的在途请求；若全部完结则返回需自动出队的下条消息。
    pub(super) fn finish_prompt(
        &mut self,
        prompt_id: u64,
        stop_reason: &str,
        usage: Option<&TurnUsage>,
    ) -> Option<QueuedMessage> {
        if let Some(pos) = self
            .in_flight_prompts
            .iter()
            .position(|p| p.id == prompt_id)
        {
            self.in_flight_prompts.remove(pos);
        }
        self.busy = !self.in_flight_prompts.is_empty();
        self.last_activity_at = Instant::now();
        self.updated_at = chrono::Utc::now().to_rfc3339();
        if self.busy {
            return None;
        }
        self.async_turn_last_event = None;
        self.async_turn_saw_usage = false;
        self.permission = None;
        self.elicitation = None;
        self.background.on_prompt_finished(stop_reason);
        let label = self.turn_done_model_label();
        self.transcript.finish_turn(&label, stop_reason, usage);
        if stop_reason != "cancelled" {
            self.has_unread_done = true;
            return self.queued_messages.pop_front();
        }
        None
    }

    /// 处理后台会话中指定 `prompt_id` 的 RPC 拒绝/失败错误。
    pub(super) fn reject_prompt(&mut self, prompt_id: u64, message: String) {
        let removed = self
            .in_flight_prompts
            .iter()
            .position(|p| p.id == prompt_id)
            .map(|pos| self.in_flight_prompts.remove(pos));
        self.busy = !self.in_flight_prompts.is_empty();
        self.last_activity_at = Instant::now();
        if let Some(mut entry) = removed
            && (entry.was_concurrent || self.busy)
        {
            let popped = entry.user_entry_id.is_some_and(|uid| {
                if self.transcript.entries.last().is_some_and(|e| e.id == uid) {
                    self.transcript.entries.pop();
                    true
                } else {
                    false
                }
            });
            if !popped && entry.user_entry_id.is_some() {
                entry.message.already_displayed = true;
            }
            self.queued_messages.push_front(entry.message);
            return;
        }
        self.async_turn_last_event = None;
        self.async_turn_saw_usage = false;
        self.permission = None;
        self.elicitation = None;
        self.background.on_prompt_finished("error");
        let label = self.turn_done_model_label();
        self.transcript.finish_turn(&label, "error", None);
        self.transcript.push_notice(message, true);
    }

    /// 推进后台会话的子代理轮询与异步续答静默收尾计时。
    pub(super) fn tick_timers(&mut self) -> (bool, Option<QueuedMessage>) {
        let mut changed = !self.connecting && self.subagents.poll(Some(&self.session_id));
        if let Some(last_ev) = self.async_turn_last_event
            && !self.busy
            && !self.background.has_foreground_tool()
        {
            let idle_limit =
                async_turn_idle_limit(self.async_turn_saw_usage, &self.transcript.entries);
            if last_ev.elapsed() >= idle_limit {
                self.async_turn_last_event = None;
                self.async_turn_saw_usage = false;
                let label = self.turn_done_model_label();
                self.transcript.finish_turn(&label, "end_turn", None);
                self.has_unread_done = true;
                self.last_activity_at = Instant::now();
                changed = true;
                return (changed, self.queued_messages.pop_front());
            }
        }
        (changed, None)
    }

    pub(super) fn next_timer_delay(&self) -> Option<Duration> {
        if let Some(last_ev) = self.async_turn_last_event
            && !self.busy
            && !self.background.has_foreground_tool()
        {
            let limit = async_turn_idle_limit(self.async_turn_saw_usage, &self.transcript.entries);
            return Some(limit.saturating_sub(last_ev.elapsed()));
        }
        None
    }
}

/// 根据是否已收到本步 `Usage` 及时间线尾部条目类型计算异步续答静默收尾阈值。
///
/// 参数:
/// - `saw_usage`: 当前异步续答回合是否已收到最新一次模型 `Usage`
/// - `entries`: 当前会话时间线条目切片
///
/// 返回:
/// - 距离最后一次流式活动后判定回合已自然结束的等待时长
pub(super) fn async_turn_idle_limit(
    saw_usage: bool,
    entries: &[crate::transcript::Entry],
) -> Duration {
    if saw_usage {
        return Duration::from_millis(500);
    }
    // 1. 工具刚结束、尚在思考或刚启动新一轮 Goal 续跑且未收到新一轮 Usage，拉长兜底窗口防中途误切
    let waiting_llm_after_tool = entries.last().is_some_and(|e| {
        matches!(
            e.kind,
            crate::transcript::EntryKind::Tool { .. }
                | crate::transcript::EntryKind::Thought { .. }
                | crate::transcript::EntryKind::GoalTurn { .. }
        )
    });
    if waiting_llm_after_tool {
        Duration::from_secs(15)
    } else {
        Duration::from_millis(1500)
    }
}

/// 提取最新一轮对话中产生的最后一条非空助手正文（遇到用户消息即终止回溯，避免串到上一轮正文）。
///
/// 参数:
/// - `transcript`: 目标会话的对话记录
///
/// 返回:
/// - 本轮最后一条助手正文；若本轮无正文输出则返回 `None`
pub(super) fn last_turn_assistant_text(transcript: &Transcript) -> Option<String> {
    for entry in transcript.entries.iter().rev() {
        match &entry.kind {
            EntryKind::Assistant { .. } => {
                let text = entry.text.trim();
                if !text.is_empty() {
                    return Some(text.to_string());
                }
            }
            EntryKind::User { .. } | EntryKind::GoalTurn { .. } => break,
            _ => {}
        }
    }
    None
}

/// 判断目标会话当前是否存在正在执行的命令行/Shell 类工具调用（用于反推 `agy-tui worker` 创建者）。
///
/// 参数:
/// - `transcript`: 目标会话的对话记录
///
/// 返回:
/// - 存在运行中的命令类工具时返回 `true`
pub(super) fn has_active_command_tool(transcript: &Transcript) -> bool {
    transcript.entries.iter().rev().any(|entry| {
        let EntryKind::Tool {
            name, kind, status, ..
        } = &entry.kind
        else {
            return false;
        };
        let st = status.trim().to_ascii_lowercase();
        let active = !matches!(
            st.as_str(),
            "completed" | "failed" | "error" | "cancelled" | "canceled" | "done" | "succeeded"
        );
        if !active {
            return false;
        }
        let k = kind.trim().to_ascii_lowercase();
        let n = name.trim().to_ascii_lowercase();
        k == "execute"
            || n.contains("command")
            || n.contains("bash")
            || n.contains("shell")
            || n.contains("exec")
            || n.contains("terminal")
    })
}
