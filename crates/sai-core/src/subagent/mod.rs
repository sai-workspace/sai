//! 关联 ACP 启动调用与子会话；仅本地 agy 后端可补充日志摘要。

mod log;
mod metadata;
mod parent;
#[cfg(test)]
mod tests;
pub mod transcript_view;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::transcript::{ToolSnapshot, format_duration, short_id};
use log::Cursor;
use metadata::{Launch, child_ids, field};
use parent::ParentLog;

/// 根据 `name` 判断该工具是否启动子代理或内置 Worker，消息发送和管理操作不新建记录。
pub fn is_subagent_family_tool(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "invoke_subagent"
            | "subagent"
            | "swarm"
            | "run_workflow"
            | "worker"
            | "spawn_worker"
            | "agy_worker"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Launching,
    Launched,
    Running,
    Completed,
    Stopped,
    Failed,
}

impl Phase {
    /// 按当前工具描述语言风格返回阶段标签；仅启动成功时不推断子任务已经结束。
    ///
    /// 参数:
    /// - `style`: 工具与侧栏语言风格（中文或英文语义）
    ///
    /// 返回:
    /// - 对应的短状态标签
    pub fn label_styled(self, style: crate::transcript::ToolLabelStyle) -> &'static str {
        match (style, self) {
            (crate::transcript::ToolLabelStyle::Zh, Self::Launching) => "启动中",
            (crate::transcript::ToolLabelStyle::Zh, Self::Launched) => "已启动",
            (crate::transcript::ToolLabelStyle::Zh, Self::Running) => "运行中",
            (crate::transcript::ToolLabelStyle::Zh, Self::Completed) => "已完成",
            (crate::transcript::ToolLabelStyle::Zh, Self::Stopped) => "已停止",
            (crate::transcript::ToolLabelStyle::Zh, Self::Failed) => "失败",
            (crate::transcript::ToolLabelStyle::Semantic, Self::Launching) => "Launching",
            (crate::transcript::ToolLabelStyle::Semantic, Self::Launched) => "Launched",
            (crate::transcript::ToolLabelStyle::Semantic, Self::Running) => "Running",
            (crate::transcript::ToolLabelStyle::Semantic, Self::Completed) => "Completed",
            (crate::transcript::ToolLabelStyle::Semantic, Self::Stopped) => "Stopped",
            (crate::transcript::ToolLabelStyle::Semantic, Self::Failed) => "Failed",
        }
    }

    /// 返回当前阶段是否已有明确的结束或停止信号。
    pub fn finished(self) -> bool {
        matches!(self, Self::Completed | Self::Stopped | Self::Failed)
    }
}

pub struct Agent {
    pub entry_id: u64,
    pub phase: Phase,
    tool: String,
    launch: Launch,
    pub id: Option<String>,
    started: Instant,
    last_activity: Instant,
    cursor: Cursor,
    observed_model: String,
    reported_to_parent: bool,
    current_tool: String,
    reply: String,
    first_stamp: Option<chrono::DateTime<chrono::FixedOffset>>,
    last_stamp: Option<chrono::DateTime<chrono::FixedOffset>>,
    observed_duration: Duration,
    last_step: Option<u64>,
    tokens: u64,
}

impl Agent {
    /// 用已合并的 ACP 工具快照 `tool` 初始化单个子任务记录。
    fn new(tool: &ToolSnapshot<'_>, launch: Launch, id: Option<String>) -> Self {
        Self {
            entry_id: tool.entry_id,
            tool: tool.name.into(),
            launch,
            id,
            phase: Phase::Launching,
            started: Instant::now(),
            last_activity: Instant::now(),
            cursor: Cursor::default(),
            observed_model: String::new(),
            reported_to_parent: false,
            current_tool: String::new(),
            tokens: 0,
            reply: String::new(),
            first_stamp: None,
            last_stamp: None,
            observed_duration: Duration::ZERO,
            last_step: None,
        }
    }

    /// 返回子代理纯角色名称（去除重复状态前缀，供侧边栏配合前置状态图标精简展示）。
    pub fn role_label(&self) -> &str {
        [&self.launch.role, &self.launch.kind, &self.tool]
            .into_iter()
            .find(|s| !s.is_empty())
            .map(String::as_str)
            .unwrap_or(&self.tool)
    }

    /// 返回角色与阶段的单行摘要（适配中文/英文语义风格），供正文卡片使用。
    ///
    /// 参数:
    /// - `style`: 当前语义语言风格
    ///
    /// 返回:
    /// - 格式化后的 `<阶段> · <角色>` 单行摘要
    pub fn headline_styled(&self, style: crate::transcript::ToolLabelStyle) -> String {
        format!("{} · {}", self.phase.label_styled(style), self.role_label())
    }

    /// 返回可确认的模型、会话、工具及用量，不展示日志步骤或思考正文。
    pub fn details(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let model = if self.observed_model.is_empty() {
            &self.launch.model
        } else {
            &self.observed_model
        };
        if !model.is_empty() {
            lines.push(format!("模型：{model}"));
        }
        if !self.launch.kind.is_empty() {
            lines.push(format!("类型：{}", self.launch.kind));
        }
        if let Some(id) = &self.id {
            lines.push(format!("会话：#{}", short_id(id)));
        }
        if !self.launch.task.is_empty() {
            lines.push(format!("任务：{}", self.launch.task));
        }
        if !self.current_tool.is_empty() && self.phase == Phase::Running {
            lines.push(format!("当前工具：{}", self.current_tool));
        }
        if self.tokens > 0 {
            lines.push(format!("累计输出：{} token", self.tokens));
        }
        if !self.reply.is_empty() {
            lines.push(format!("回复：{}", self.reply));
        }
        lines
    }

    /// 返回观察到的运行时间；未收到运行证据时不显示估算耗时。
    pub fn elapsed_label(&self) -> String {
        if self.phase.finished() && self.first_stamp.is_some() {
            format_duration(self.observed_duration)
        } else if self.phase == Phase::Running {
            format_duration(if self.first_stamp.is_some() {
                self.observed_duration + self.last_activity.elapsed()
            } else {
                self.started.elapsed()
            })
        } else {
            String::new()
        }
    }

    /// 归纳 `row` 的模型、工具与终态；`parent_id` 用于区分向父会话和其他代理发送的消息。
    fn observe(&mut self, row: &Value, parent_id: &str) {
        let kind = row["type"].as_str().unwrap_or("");
        if self.phase.finished() {
            return;
        }
        // 1. 日志重写或回放时按步骤编号去重，耗时取日志时间而非打开历史会话的时间
        if let Some(step) = row["step_index"].as_u64() {
            if self.last_step.is_some_and(|previous| step <= previous) {
                return;
            }
            self.last_step = Some(step);
        }
        if let Some(stamp) = row["created_at"]
            .as_str()
            .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
        {
            let first = *self.first_stamp.get_or_insert(stamp);
            self.last_stamp = Some(stamp);
            self.observed_duration = (stamp - first).to_std().unwrap_or_default();
        }
        if matches!(kind, "SESSION_FAILED" | "CONVERSATION_FAILED" | "CANCELLED") {
            self.phase = Phase::Failed;
            return;
        }
        if kind != "PLANNER_RESPONSE" {
            return;
        }
        self.phase = Phase::Running;
        // 2. 仅摘录明确发往父会话的回复，不展示思考、参数清单或逐步日志
        self.last_activity = Instant::now();
        if let Some(model) = row["model"].as_str() {
            self.observed_model = model.into();
        }
        self.tokens = self
            .tokens
            .saturating_add(row["output_tokens"].as_u64().unwrap_or(0));
        self.current_tool.clear();
        if let Some(calls) = row["tool_calls"]
            .as_array()
            .filter(|calls| !calls.is_empty())
        {
            for call in calls {
                let name = call["name"].as_str().unwrap_or("");
                self.current_tool = name.to_string();
                if name == "send_message"
                    && field(&call["args"], &["Recipient", "recipient"]) == parent_id
                {
                    self.reported_to_parent = true;
                    self.reply = field(&call["args"], &["Message", "message"])
                        .chars()
                        .take(160)
                        .collect();
                }
            }
        } else if self.reported_to_parent
            && row["status"] == "DONE"
            && row["error"].is_null()
            && row["content"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty())
        {
            self.phase = Phase::Completed;
        }
    }
}

/// 本地可读子日志探测缓存有效期（避免绘制帧重复触盘 `stat`/`read_dir`）。
const INSPECT_PROBE_TTL: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Tracker {
    root: Option<PathBuf>,
    parent: ParentLog,
    pub agents: Vec<Agent>,
    last_poll: Option<Instant>,
    next_agent: usize,
    /// `child_id -> (是否具备可读本地日志, 最近探测时间)`，彻底消除每帧重复磁盘探测
    inspectable_cache: Mutex<HashMap<String, (bool, Instant)>>,
}

impl Tracker {
    /// 返回当前已启用的本地 `agy` 子会话日志根目录（未启用本地模式时返回 `None`）。
    pub fn local_root(&self) -> Option<&std::path::Path> {
        self.root.as_deref()
    }

    /// 判断指定子代理是否具备本地可读日志，可在 GUI 中切换至独立子视图渲染其工作过程。
    ///
    /// 参数:
    /// - `agent`: 待探测的子代理记录
    ///
    /// 返回:
    /// - 存在可读本地 `agy` 子日志或内置 `sai` 会话日志时返回 `true`
    pub fn can_inspect_agent(&self, agent: &Agent) -> bool {
        let Some(id) = agent.id.as_deref() else {
            return false;
        };
        if let Ok(guard) = self.inspectable_cache.lock()
            && let Some(&(cached, at)) = guard.get(id)
            && ((cached && agent.phase.finished()) || at.elapsed() < INSPECT_PROBE_TTL)
        {
            return cached;
        }
        let ok = self
            .root
            .as_deref()
            .is_some_and(|root| transcript_view::can_load_local_agy_transcript(root, id))
            || transcript_view::can_load_builtin_session_transcript(id);
        if let Ok(mut guard) = self.inspectable_cache.lock() {
            if guard.len() >= 256 {
                guard.clear();
            }
            guard.insert(id.to_owned(), (ok, Instant::now()));
        }
        ok
    }

    /// 按需读取指定子代理的本地只读 [`crate::transcript::Transcript`] 快照。
    ///
    /// 参数:
    /// - `agent`: 目标子代理记录
    ///
    /// 返回:
    /// - 具备可读本地日志且包含有效条目时返回 `Some(Transcript)`
    pub fn load_agent_transcript(&self, agent: &Agent) -> Option<crate::transcript::Transcript> {
        let id = agent.id.as_deref()?;
        if let Some(root) = self.root.as_deref()
            && let Some(tr) = transcript_view::load_local_agy_transcript(
                root,
                id,
                transcript_view::SUBAGENT_TRANSCRIPT_READ_CAP,
            )
        {
            return Some(tr);
        }
        transcript_view::load_builtin_session_transcript(id)
    }

    /// 仅为明确启动的本地 agy 设置 `root`；解析失败时保留纯协议显示。
    pub fn enable_local(&mut self, root: PathBuf) {
        self.root = crate::paths::canonicalize_clean(&root).ok();
    }

    /// 会话切换或断连时清除展示记录与所有日志偏移，但保留后端设置。
    pub fn clear(&mut self) {
        *self = Self {
            root: self.root.take(),
            ..Self::default()
        };
    }

    /// 创建一个共享相同本地日志根目录的全新空子代理追踪器（供新建并行会话使用）。
    ///
    /// 返回:
    /// - 保留 `root` 配置的空 `Tracker`
    pub fn fresh_with_same_root(&self) -> Self {
        Self {
            root: self.root.clone(),
            ..Self::default()
        }
    }

    /// 【子代理】【接收启动事件】合并 `tool` 的更新；过滤非派生控制调用，并同步 `wait=true` 与 `close`/`cancel` 状态。
    pub fn update(&mut self, tool: ToolSnapshot<'_>) {
        if !is_subagent_family_tool(tool.name) {
            return;
        }
        let lower_name = tool.name.to_ascii_lowercase();
        let raw_args = tool.raw_input.unwrap_or(&Value::Null);

        // 1. 内置 `worker` 工具仅 `spawn` 创建记录；`close`/`cancel` 收敛已有记录；其余管理动作（sessions/status/send/attach 等）不新建子代理
        if lower_name == "worker" {
            let action = resolve_worker_action(&tool, raw_args);
            match action.as_deref() {
                Some("close" | "cancel") => {
                    if matches!(tool.status, "completed" | "succeeded" | "done") {
                        self.mark_worker_stopped_from_tool(&tool, raw_args);
                    }
                    return;
                }
                Some("spawn") => {}
                _ => return,
            }
        } else if lower_name == "swarm" {
            let action = field(raw_args, &["action", "Action"]).to_ascii_lowercase();
            if !action.is_empty() && action != "add" {
                return;
            }
        }

        let mut launch = Launch::from_args(raw_args);
        if launch.role.is_empty() && launch.kind.is_empty() && tool.title != tool.name {
            launch.role = tool.title.into();
        }
        let ids = child_ids(tool.output);
        let is_sync_worker_wait = matches!(
            lower_name.as_str(),
            "worker" | "spawn_worker" | "agy_worker"
        ) && raw_args
            .get("wait")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // 2. 将临时启动记录绑定到返回的会话或 Worker ID，多代理调用允许一个条目关联多个会话
        if !self
            .agents
            .iter()
            .any(|agent| agent.entry_id == tool.entry_id)
        {
            self.agents.push(Agent::new(&tool, launch.clone(), None));
        }
        for id in ids {
            if let Ok(mut guard) = self.inspectable_cache.lock() {
                guard.remove(&id);
            }
            if self
                .agents
                .iter()
                .any(|agent| agent.entry_id == tool.entry_id && agent.id.as_ref() == Some(&id))
            {
                continue;
            }
            if let Some(agent) = self
                .agents
                .iter_mut()
                .find(|agent| agent.entry_id == tool.entry_id && agent.id.is_none())
            {
                agent.id = Some(id);
            } else {
                self.agents
                    .push(Agent::new(&tool, launch.clone(), Some(id)));
            }
        }
        // 3. 不用启动工具的迟到通知覆盖子日志或权威运行时已经确认的终态
        for agent in self
            .agents
            .iter_mut()
            .filter(|agent| agent.entry_id == tool.entry_id)
        {
            agent.launch = launch.clone();
            if matches!(agent.phase, Phase::Launching | Phase::Launched) {
                agent.phase = match tool.status {
                    "failed" | "error" | "cancelled" | "canceled" => Phase::Failed,
                    "completed" | "succeeded" | "done" => {
                        if is_sync_worker_wait {
                            Phase::Completed
                        } else {
                            Phase::Launched
                        }
                    }
                    _ => agent.phase,
                };
            }
        }
    }

    /// 【子代理】【权威 Worker 快照对账】依据 `WorkerRuntime` / `sai daemon` 权威快照同步所有
    /// 内置 `worker` 派生记录的实时状态，并将已不在权威列表中的历史记录收敛为已结束，避免永驻「已启动」。
    ///
    /// 参数:
    /// - `workers`: 权威托管 Worker 详情快照列表
    pub fn reconcile_managed_workers(
        &mut self,
        workers: &[crate::worker::runtime::WorkerDetailSnapshot],
    ) {
        for agent in &mut self.agents {
            if !is_managed_worker_tool(&agent.tool) {
                continue;
            }
            let matched = workers.iter().find(|w| {
                agent.id.as_deref().is_some_and(|id| {
                    id.eq_ignore_ascii_case(&w.summary.worker_id)
                        || w.summary
                            .session_id
                            .as_deref()
                            .is_some_and(|s| s.eq_ignore_ascii_case(id))
                }) || (!agent.launch.role.is_empty()
                    && agent.launch.role.eq_ignore_ascii_case(&w.summary.name))
            });
            if let Some(w) = matched {
                agent.id = Some(w.summary.worker_id.clone());
                agent.phase = match w.summary.status.as_str() {
                    "starting" => Phase::Launching,
                    "running" | "waiting_permission" => Phase::Running,
                    "completed" | "idle" => Phase::Completed,
                    "cancelled" | "closed" | "disconnected" => Phase::Stopped,
                    "error" => Phase::Failed,
                    _ if w.busy => Phase::Running,
                    _ => Phase::Completed,
                };
            } else if matches!(agent.phase, Phase::Launched | Phase::Running) {
                agent.phase = Phase::Stopped;
            }
        }
    }

    /// 根据 `worker close` / `worker cancel` 工具回执将对应已登记的 Worker 记录收敛为 `Stopped`。
    fn mark_worker_stopped_from_tool(&mut self, tool: &ToolSnapshot<'_>, raw_args: &Value) {
        let stop_all = raw_args
            .get("all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let target = field(raw_args, &["target", "worker_id", "name"]);
        let title_target = if target.is_empty() {
            tool.title
                .split_whitespace()
                .nth(2)
                .unwrap_or("")
                .to_owned()
        } else {
            target
        };
        let out_ids = child_ids(tool.output);
        for agent in &mut self.agents {
            if !is_managed_worker_tool(&agent.tool) || agent.phase.finished() {
                continue;
            }
            let hit = stop_all
                || (!title_target.is_empty()
                    && (agent
                        .id
                        .as_deref()
                        .is_some_and(|id| id.eq_ignore_ascii_case(&title_target))
                        || agent.launch.role.eq_ignore_ascii_case(&title_target)))
                || agent
                    .id
                    .as_deref()
                    .is_some_and(|id| out_ids.iter().any(|o| o.eq_ignore_ascii_case(id)));
            if hit {
                agent.phase = Phase::Stopped;
            }
        }
    }

    /// 返回是否还有需要观察的本地日志；缺失的日志不会永久唤醒终端。
    pub fn watching(&self) -> bool {
        self.root.is_some() && self.agents.iter().any(Self::watch_agent)
    }

    /// 返回 `agent` 是否需要轮询；已知正在运行的任务不受启动等待时限影响。
    fn watch_agent(agent: &Agent) -> bool {
        !agent.phase.finished()
            && (agent.phase == Phase::Running
                || agent.last_activity.elapsed() < Duration::from_secs(90))
    }

    /// 【子代理】【恢复会话结算】历史会话加载完成后一次性追平父/子日志，并将无实时运行证据的历史子代理收敛为终态，
    /// 彻底避免恢复旧会话时将已停止的子代理误判为「启动中 / 已启动 / 运行中」。
    ///
    /// 参数:
    /// - `parent_id`: 当前恢复的父会话 ID
    pub fn on_session_loaded(&mut self, parent_id: Option<&str>) {
        const LOAD_READ_CAP: u64 = 16 * 1024 * 1024;
        // 1. 若具备本地日志目录与父会话 ID，立即追平父日志与全部已关联子日志以恢复真实的已完成/失败状态
        if let Some((root, pid)) = self.root.as_deref().zip(parent_id) {
            self.parent
                .reconcile_with_cap(root, pid, &mut self.agents, LOAD_READ_CAP);
            for agent in &mut self.agents {
                if agent.phase.finished() {
                    continue;
                }
                if let Some(id) = agent.id.clone()
                    && id != pid
                {
                    for record in agent.cursor.read_bounded(root, &id, LOAD_READ_CAP) {
                        agent.observe(&record, pid);
                    }
                }
            }
            self.last_poll = Some(Instant::now());
        }

        // 2. 追平后仍未落定终态的历史子代理：仅保留 60 秒内仍有日志写入的活跃任务，其余全部收敛为已停止/已完成
        let now_utc = chrono::Utc::now();
        let saw_restart_stop = self.parent.saw_restart_stop;
        for agent in &mut self.agents {
            if agent.phase.finished() {
                continue;
            }
            match agent.phase {
                Phase::Launching | Phase::Launched => {
                    agent.phase = Phase::Stopped;
                }
                Phase::Running => {
                    let is_stale = saw_restart_stop
                        || agent.id.is_none()
                        || agent.last_stamp.is_none_or(|ts| {
                            now_utc.signed_duration_since(ts.with_timezone(&chrono::Utc))
                                > chrono::Duration::seconds(60)
                        });
                    if is_stale {
                        agent.phase = if agent.reported_to_parent {
                            Phase::Completed
                        } else {
                            Phase::Stopped
                        };
                    }
                }
                Phase::Completed | Phase::Stopped | Phase::Failed => {}
            }
        }
    }

    /// 【子代理】【刷新摘要】按 250 毫秒节拍观察 `parent_id` 及其已识别的子日志，返回是否需要重绘。
    pub fn poll(&mut self, parent_id: Option<&str>) -> bool {
        let Some((root, parent_id)) = self.root.as_deref().zip(parent_id) else {
            return false;
        };
        if self.agents.is_empty()
            || self
                .last_poll
                .is_some_and(|last| last.elapsed() < Duration::from_millis(250))
        {
            return false;
        }
        self.last_poll = Some(Instant::now());
        let mut changed = false;
        // 1. ACP 回放可能只有入参；仅在能唯一对应启动请求时才从父日志补齐标识
        if self
            .agents
            .iter()
            .any(|agent| agent.id.is_none() && Self::watch_agent(agent))
        {
            changed |= self.parent.reconcile(root, parent_id, &mut self.agents);
        }
        // 2. 每个节拍最多读取八个子日志，避免大量并发任务阻塞输入
        let count = self.agents.len();
        for _ in 0..count.min(8) {
            let agent = &mut self.agents[self.next_agent % count];
            self.next_agent = (self.next_agent + 1) % count;
            if !Self::watch_agent(agent) {
                continue;
            }
            if let Some(id) = &agent.id
                && id != parent_id
            {
                for record in agent.cursor.read(root, id) {
                    agent.observe(&record, parent_id);
                    changed = true;
                }
            }
        }
        changed
    }
}

/// 判断工具名是否属于内置 `WorkerRuntime` 管理的 Worker 派生工具。
fn is_managed_worker_tool(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "worker" | "spawn_worker" | "agy_worker"
    )
}

/// 从 `worker` 工具的入参或标题中解析具体子动作（`spawn` / `sessions` / `status` / `send` / `close` 等）。
fn resolve_worker_action(tool: &ToolSnapshot<'_>, raw_args: &Value) -> Option<String> {
    let from_args = field(raw_args, &["action", "Action"]).to_ascii_lowercase();
    if !from_args.is_empty() {
        return Some(from_args);
    }
    let mut parts = tool.title.split_whitespace();
    let first = parts.next()?.to_ascii_lowercase();
    if first == "worker" {
        return parts.next().map(|s| s.to_ascii_lowercase());
    }
    None
}
