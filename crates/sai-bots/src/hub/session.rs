//! 【远程网关】【单会话实时状态机】维护单个活跃会话的 `Transcript`、挂起权限审批与 `ask_user` 队列、
//! 多订阅者广播通道以及实时事件投影，同时支撑独立守护进程模式与桌面端内嵌同屏模式。

use chrono::Utc;
use tokio::sync::broadcast;

use sai_core::acp::{
    AcpEvent, ConfigOption, ElicitationRequest, ModeInfo, PermissionRequest, SessionUpdate,
    ToolDiff,
};
use sai_core::session_discovery::backend_display_badge;
use sai_core::transcript::{EntryKind, Transcript};

use crate::protocol::dto::{SessionActivityState, SessionChangesResponse, SessionOverviewDto};
use crate::protocol::stream::{ServerSessionEvent, SessionSnapshotDto};

use super::bridge::{
    convert_config_options, convert_diffs, convert_elicitation, convert_permission,
    convert_plan_items, convert_turn_metrics, convert_usage, project_transcript_timeline,
    stable_request_id,
};
use super::workspace::summarize_tool_diffs;

/// 单个会话在内存中的实时镜像与广播通道。
pub struct LiveSessionState {
    pub session_id: String,
    pub backend: String,
    pub cwd: String,
    pub title: String,
    pub updated_at: String,
    pub desktop_attached: bool,
    /// 若该会话镜像自外部宿主（如 `winc` / `sai-tui`），记录宿主唯一连接标识
    pub host_id: Option<String>,
    /// 外部宿主类别标签（如 `"winc"` / `"sai-tui"` / `"desktop"`）
    pub host_kind: Option<String>,
    pub(super) shared_sink: Option<super::shared::SharedSink>,
    pub running: bool,
    pub last_error: Option<String>,
    pub transcript: Transcript,
    pub config_options: Vec<ConfigOption>,
    /// 当前内核在 `SessionReady` 中声明的可用模式集合
    pub declared_modes: Vec<ModeInfo>,
    pub current_mode: Option<String>,
    pub current_model: Option<String>,
    /// 若该会话由父会话或常驻 Bot 派生，记录其归属父会话 ID
    pub parent_session_id: Option<String>,
    pub pending_permissions: Vec<(String, PermissionRequest)>,
    pub pending_elicitations: Vec<(String, ElicitationRequest)>,
    pub events_tx: broadcast::Sender<ServerSessionEvent>,
}

impl LiveSessionState {
    /// 创建新的实时会话状态实例。
    ///
    /// 参数:
    /// - `session_id`: 会话唯一 ID
    /// - `backend`: 所属后端规范标识
    /// - `cwd`: 工作区绝对路径
    /// - `desktop_attached`: 是否桥接自桌面端（Winc）活跃标签页
    ///
    /// 返回:
    /// - 初始化完成的 `LiveSessionState`
    pub fn new(session_id: String, backend: String, cwd: String, desktop_attached: bool) -> Self {
        let (events_tx, _) = broadcast::channel(512);
        let mut transcript = Transcript::new();
        transcript.session_id = Some(session_id.clone());
        Self {
            session_id,
            backend,
            cwd,
            title: String::new(),
            updated_at: Utc::now().to_rfc3339(),
            desktop_attached,
            host_id: desktop_attached.then(|| "desktop".to_owned()),
            host_kind: desktop_attached.then(|| "desktop".to_owned()),
            shared_sink: None,
            running: false,
            last_error: None,
            transcript,
            config_options: Vec::new(),
            declared_modes: Vec::new(),
            current_mode: None,
            current_model: None,
            parent_session_id: None,
            pending_permissions: Vec::new(),
            pending_elicitations: Vec::new(),
            events_tx,
        }
    }

    /// 【远程网关】【离线历史回放水合】将持久化 `SessionTree::replay_updates()` 还原至内存 `Transcript`，
    /// 不触发实时广播与推送，确保守护进程重启后新附着客户端立即可见完整历史上下文。
    ///
    /// 参数:
    /// - `updates`: 从 JSONL 会话树还原出的历史 `SessionUpdate` 序列
    pub fn hydrate_updates(&mut self, updates: &[SessionUpdate]) {
        if updates.is_empty() {
            return;
        }
        // 1. 仅还原可见对话与工具调用时间线至内存 Transcript，避免误将运行状态置为 true
        self.transcript.entries.clear();
        for update in updates {
            match update {
                SessionUpdate::UserMessageChunk {
                    text,
                    images,
                    sent_at_ms,
                } => {
                    self.transcript.begin_turn();
                    self.transcript
                        .append_user_chunk_at(text, images.clone(), *sent_at_ms);
                }
                SessionUpdate::ContextCompacted | SessionUpdate::CompactionReport(_) => {
                    self.transcript.push_context_compaction();
                }
                SessionUpdate::TurnMetrics(metrics) => {
                    self.transcript.apply_turn_metrics(metrics.clone());
                    let _ = self.events_tx.send(ServerSessionEvent::TurnMetrics {
                        metrics: convert_turn_metrics(metrics),
                    });
                }
                SessionUpdate::AgentMessageChunk(chunk) => {
                    self.transcript.append_assistant(chunk);
                }
                SessionUpdate::AgentThoughtChunk(chunk) => {
                    self.transcript.append_thought(chunk);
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
                    let entry_id = self.transcript.upsert_tool(
                        call_id.clone(),
                        Some(name.clone()),
                        Some(title.clone()),
                        Some(kind.clone()),
                        Some(status.clone()),
                        raw_input.clone(),
                        output.clone(),
                        diffs.clone(),
                    );
                    self.transcript.attach_tool_images(entry_id, images.clone());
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
                    let entry_id = self.transcript.upsert_tool(
                        call_id.clone(),
                        name.clone(),
                        title.clone(),
                        kind.clone(),
                        status.clone(),
                        raw_input.clone(),
                        output.clone(),
                        diffs.clone(),
                    );
                    self.transcript.attach_tool_images(entry_id, images.clone());
                }
                SessionUpdate::Plan(items) => {
                    self.transcript.update_plan(items.clone());
                }
                SessionUpdate::Usage { used, size } => {
                    self.transcript.context_used = *used;
                    self.transcript.context_window = *size;
                }
                _ => {}
            }
        }
        // 2. 历史回合全部收口为已完成态，确保初始 Snapshot 不会误报“运行中”
        self.transcript.mark_loaded_turns_finished();
        self.running = false;
    }

    /// 订阅该会话的实时业务事件流。
    pub fn subscribe(&self) -> broadcast::Receiver<ServerSessionEvent> {
        self.events_tx.subscribe()
    }

    /// 【个人助手】【运行状态】无参数，仅在工具需要同步回复时标记等待，异步审批单独计数。
    fn waiting_for_reply(&self) -> bool {
        !self.pending_permissions.is_empty()
            || self
                .pending_elicitations
                .iter()
                .any(|(id, _)| !id.starts_with(super::bot_hooks::BOT_REVIEW_PREFIX))
    }

    /// 计算该会话在手机首页的聚合状态分类。
    pub fn activity_state(&self) -> SessionActivityState {
        if self.waiting_for_reply() {
            SessionActivityState::WaitingDecision
        } else if self.running {
            SessionActivityState::Running
        } else if self.last_error.is_some() {
            SessionActivityState::Error
        } else {
            SessionActivityState::Idle
        }
    }

    /// 返回用于 Bot 协调器与 Worker 发现的细粒度活动态标签（`running` / `waiting_decision` / `waiting_input` / `error`）。
    pub fn activity_label(&self) -> &'static str {
        if self.waiting_for_reply() {
            "waiting_decision"
        } else if self.running {
            "running"
        } else if self.last_error.is_some() {
            "error"
        } else {
            "waiting_input"
        }
    }

    /// 提取当前内存对话流中最近一条非空助手正文（供纳管后即时查询状态使用）。
    pub fn latest_reply_text(&self) -> Option<String> {
        for entry in self.transcript.entries.iter().rev() {
            if matches!(entry.kind, EntryKind::Assistant { .. }) {
                let trimmed = entry.text.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
        }
        None
    }

    /// 提取当前内存对话流中最近一条非空用户消息（供纳管进行中人工回合时补采上下文）。
    pub fn latest_user_prompt_text(&self) -> Option<String> {
        for entry in self.transcript.entries.iter().rev() {
            if matches!(entry.kind, EntryKind::User { .. }) {
                let trimmed = entry.text.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
        }
        None
    }

    /// 返回该会话当前待处理人工决策数（权限审批 + `ask_user`）。
    pub fn pending_decision_count(&self) -> usize {
        self.pending_permissions.len() + self.pending_elicitations.len()
    }

    /// 记录用户刚提交的新消息并标记回合进入运行态。
    pub fn record_user_prompt(&mut self, text: String, image_labels: Vec<String>) {
        self.updated_at = Utc::now().to_rfc3339();
        self.running = true;
        self.last_error = None;
        if self.title.trim().is_empty() && !text.trim().is_empty() {
            self.title = text.chars().take(60).collect();
        }
        self.transcript.begin_turn();
        let chips = image_labels
            .iter()
            .map(|label| sai_core::transcript::ImageChip {
                label: label.clone(),
                path: None,
                mime_type: None,
                base64_data: None,
                expanded: false,
            })
            .collect();
        self.transcript.push_user(text.clone(), chips);
        let _ = self
            .events_tx
            .send(ServerSessionEvent::UserMessage { text, image_labels });
    }

    /// 应用来自 `sai-core` 后端或 Winc 宿主的一条 `AcpEvent`，更新本地镜像并广播实时帧。
    ///
    /// 参数:
    /// - `event`: 收到的 ACP 事件
    ///
    pub fn apply_acp_event(&mut self, event: &AcpEvent) {
        self.updated_at = Utc::now().to_rfc3339();

        match event {
            AcpEvent::SessionReady {
                config_options,
                modes,
                current_mode,
                current_model_name,
                ..
            } => {
                self.config_options = config_options.clone();
                self.declared_modes = modes.clone();
                if let Some(m) = current_mode {
                    self.current_mode = Some(m.clone());
                }
                if let Some(model) = current_model_name {
                    self.current_model = Some(model.clone());
                }
                let _ = self.events_tx.send(ServerSessionEvent::ConfigOptions {
                    options: convert_config_options(&self.config_options),
                });
                if let Some(mode) = &self.current_mode {
                    let _ = self
                        .events_tx
                        .send(ServerSessionEvent::CurrentMode { mode: mode.clone() });
                }
            }
            AcpEvent::Update { update, .. } => {
                self.apply_session_update(update);
            }
            AcpEvent::TurnJoined { .. } => {
                self.running = true;
            }
            AcpEvent::WorkerSnapshots { .. } => {}
            AcpEvent::SessionTreeNavigated(nav) => {
                self.hydrate_updates(&nav.updates);
                self.current_mode = Some(nav.current_mode.clone());
                self.current_model.clone_from(&nav.model_name);
                self.config_options.clone_from(&nav.config_options);
                let _ = self.events_tx.send(ServerSessionEvent::Snapshot {
                    snapshot: self.to_snapshot(),
                });
            }
            AcpEvent::PermissionResolved { rpc_id, .. } => {
                if let Some(pos) = self
                    .pending_permissions
                    .iter()
                    .position(|(_, req)| &req.rpc_id == rpc_id)
                {
                    let (request_id, _) = self.pending_permissions.remove(pos);
                    let _ = self
                        .events_tx
                        .send(ServerSessionEvent::PermissionResolved { request_id });
                }
            }
            AcpEvent::PermissionRequested(req) => {
                let req_id = stable_request_id(&req.rpc_id, &req.tool_call_id);
                self.pending_permissions.retain(|(id, _)| id != &req_id);
                self.pending_permissions.push((req_id.clone(), req.clone()));
                let dto = convert_permission(req_id.clone(), req);
                let _ = self
                    .events_tx
                    .send(ServerSessionEvent::PermissionRequested { request: dto });
            }
            AcpEvent::ElicitationRequested(req) => {
                let req_id = stable_request_id(&req.rpc_id, &req.elicitation_id);
                self.pending_elicitations.retain(|(id, _)| id != &req_id);
                self.pending_elicitations
                    .push((req_id.clone(), req.clone()));
                let dto = convert_elicitation(req_id.clone(), req);
                let _ = self
                    .events_tx
                    .send(ServerSessionEvent::ElicitationRequested { request: dto });
            }
            AcpEvent::PromptFinished {
                prompt_id,
                stop_reason,
                usage,
            } => {
                self.running = false;
                let model_label = self.current_model.clone().unwrap_or_default();
                self.transcript
                    .finish_turn(&model_label, stop_reason, usage.as_ref());
                let _ = self.events_tx.send(ServerSessionEvent::PromptFinished {
                    prompt_id: *prompt_id,
                    stop_reason: stop_reason.clone(),
                    usage: usage.as_ref().map(convert_usage),
                });
            }
            AcpEvent::PromptRejected { prompt_id, message } => {
                self.running = false;
                self.last_error = Some(message.clone());
                self.transcript.push_notice(message.clone(), true);
                let _ = self.events_tx.send(ServerSessionEvent::PromptRejected {
                    prompt_id: *prompt_id,
                    message: message.clone(),
                });
            }
            AcpEvent::ConfigUpdated(opts) => {
                self.config_options = opts.clone();
                let _ = self.events_tx.send(ServerSessionEvent::ConfigOptions {
                    options: convert_config_options(&self.config_options),
                });
            }
            AcpEvent::Error(msg) | AcpEvent::Disconnected(msg) => {
                self.running = false;
                self.last_error = Some(msg.clone());
                self.transcript.push_notice(msg.clone(), true);
                let _ = self.events_tx.send(ServerSessionEvent::Error {
                    message: msg.clone(),
                });
            }
            _ => {}
        }
    }

    /// 消费并移除一条待审批权限请求，同时广播已解决事件给所有已连接客户端。
    pub fn take_permission(&mut self, request_id: &str) -> Option<PermissionRequest> {
        let pos = self
            .pending_permissions
            .iter()
            .position(|(id, _)| id == request_id)?;
        let (_, req) = self.pending_permissions.remove(pos);
        let _ = self.events_tx.send(ServerSessionEvent::PermissionResolved {
            request_id: request_id.to_owned(),
        });
        Some(req)
    }

    /// 消费并移除一条待回答 `ask_user` 请求，同时广播已解决事件给所有已连接客户端。
    pub fn take_elicitation(&mut self, request_id: &str) -> Option<ElicitationRequest> {
        let pos = self
            .pending_elicitations
            .iter()
            .position(|(id, _)| id == request_id)?;
        let (_, req) = self.pending_elicitations.remove(pos);
        let _ = self
            .events_tx
            .send(ServerSessionEvent::ElicitationResolved {
                request_id: request_id.to_owned(),
            });
        Some(req)
    }

    /// 生成面向手机首页的摘要条目。
    pub fn to_overview(&self) -> SessionOverviewDto {
        SessionOverviewDto {
            session_id: self.session_id.clone(),
            title: if self.title.trim().is_empty() {
                "未命名会话".to_owned()
            } else {
                self.title.clone()
            },
            cwd: self.cwd.clone(),
            backend: self.backend.clone(),
            backend_badge: backend_display_badge(&self.backend),
            updated_at: self.updated_at.clone(),
            state: self.activity_state(),
            live: true,
            desktop_attached: self.desktop_attached,
            host_kind: self.host_kind.clone(),
            pending_decisions: self.pending_decision_count(),
            current_model: self.current_model.clone(),
            current_mode: self.current_mode.clone(),
            parent_session_id: self.parent_session_id.clone(),
        }
    }

    /// 生成完整历史与挂起决策快照（冷同步专用）。
    pub fn to_snapshot(&self) -> SessionSnapshotDto {
        self.snapshot_with_timeline(project_transcript_timeline(&self.transcript))
    }

    /// 【网页对话】【会话快照】接收限定范围的时间线，附加当前配置与待处理请求并返回。
    pub(super) fn snapshot_with_timeline(
        &self,
        timeline: Vec<crate::protocol::dto::TimelineItemDto>,
    ) -> SessionSnapshotDto {
        SessionSnapshotDto {
            session_id: self.session_id.clone(),
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            backend: self.backend.clone(),
            state: self.activity_state(),
            timeline,
            pending_permissions: self
                .pending_permissions
                .iter()
                .map(|(id, r)| convert_permission(id.clone(), r))
                .collect(),
            pending_elicitations: self
                .pending_elicitations
                .iter()
                .map(|(id, r)| convert_elicitation(id.clone(), r))
                .collect(),
            config_options: convert_config_options(&self.config_options),
            current_mode: self.current_mode.clone(),
            current_model: self.current_model.clone(),
            context_used: self.transcript.context_used,
            context_window: self.transcript.context_window,
        }
    }

    /// 提取当前会话全部文件改动统一 Diff 列表。
    pub fn to_changes(&self) -> SessionChangesResponse {
        let mut all_diffs: Vec<ToolDiff> = Vec::new();
        for entry in &self.transcript.entries {
            if let EntryKind::Tool { diffs, .. } = &entry.kind {
                all_diffs.extend(diffs.iter().cloned());
            }
        }
        SessionChangesResponse {
            session_id: self.session_id.clone(),
            changes: summarize_tool_diffs(&all_diffs),
        }
    }

    fn apply_session_update(&mut self, update: &SessionUpdate) {
        match update {
            SessionUpdate::UserMessageChunk {
                text,
                images,
                sent_at_ms,
            } => {
                self.transcript
                    .append_user_chunk_at(text, images.clone(), *sent_at_ms);
                let labels = images
                    .iter()
                    .filter_map(|i| i.path.clone().or_else(|| i.mime_type.clone()))
                    .collect();
                let _ = self.events_tx.send(ServerSessionEvent::UserMessage {
                    text: text.clone(),
                    image_labels: labels,
                });
            }
            SessionUpdate::AgentMessageChunk(chunk) => {
                self.running = true;
                self.transcript.append_assistant(chunk);
                let _ = self.events_tx.send(ServerSessionEvent::AgentMessageChunk {
                    text: chunk.clone(),
                });
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                self.running = true;
                self.transcript.append_thought(chunk);
                let _ = self.events_tx.send(ServerSessionEvent::AgentThoughtChunk {
                    text: chunk.clone(),
                });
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
                self.running = true;
                let entry_id = self.transcript.upsert_tool(
                    call_id.clone(),
                    Some(name.clone()),
                    Some(title.clone()),
                    Some(kind.clone()),
                    Some(status.clone()),
                    raw_input.clone(),
                    output.clone(),
                    diffs.clone(),
                );
                self.transcript.attach_tool_images(entry_id, images.clone());
                let _ = self.events_tx.send(ServerSessionEvent::ToolCall {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    title: title.clone(),
                    kind: kind.clone(),
                    status: status.clone(),
                    raw_input: raw_input.clone(),
                    output: output.clone(),
                    diffs: convert_diffs(diffs),
                });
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
                let entry_id = self.transcript.upsert_tool(
                    call_id.clone(),
                    name.clone(),
                    title.clone(),
                    kind.clone(),
                    status.clone(),
                    raw_input.clone(),
                    output.clone(),
                    diffs.clone(),
                );
                self.transcript.attach_tool_images(entry_id, images.clone());
                let _ = self.events_tx.send(ServerSessionEvent::ToolCallUpdate {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    title: title.clone(),
                    kind: kind.clone(),
                    status: status.clone(),
                    raw_input: raw_input.clone(),
                    output: output.clone(),
                    diffs: convert_diffs(diffs),
                });
            }
            SessionUpdate::ToolCallOutputDelta { call_id, chunk } => {
                self.transcript.append_tool_output_delta(call_id, chunk);
                let _ = self
                    .events_tx
                    .send(ServerSessionEvent::ToolCallOutputDelta {
                        call_id: call_id.clone(),
                        chunk: chunk.clone(),
                    });
            }
            SessionUpdate::Plan(items) => {
                self.transcript.update_plan(items.clone());
                let _ = self.events_tx.send(ServerSessionEvent::Plan {
                    items: convert_plan_items(items),
                });
            }
            SessionUpdate::ConfigOptions(opts) => {
                self.config_options = opts.clone();
                let _ = self.events_tx.send(ServerSessionEvent::ConfigOptions {
                    options: convert_config_options(&self.config_options),
                });
            }
            SessionUpdate::CurrentMode(mode) => {
                self.current_mode = Some(mode.clone());
                let _ = self
                    .events_tx
                    .send(ServerSessionEvent::CurrentMode { mode: mode.clone() });
            }
            SessionUpdate::SessionTitle(title) => {
                if !title.trim().is_empty() {
                    self.title = title.clone();
                    self.transcript.title = Some(title.clone());
                    let _ = self.events_tx.send(ServerSessionEvent::SessionTitle {
                        title: title.clone(),
                    });
                }
            }
            SessionUpdate::ToolCallPreparing { call_id, name } => {
                self.transcript.mark_tool_call_preparing(call_id, name);
            }
            SessionUpdate::ToolCallArgumentDelta { call_id, chunk } => {
                self.transcript.append_tool_argument_delta(call_id, chunk);
                let _ = self
                    .events_tx
                    .send(ServerSessionEvent::ToolCallArgumentDelta {
                        call_id: call_id.clone(),
                        chunk: chunk.clone(),
                    });
            }
            // 【上下文压缩】【网关同步】内嵌网关可能继承桌面端的详情配置，仅广播压缩完成标记
            SessionUpdate::ContextCompacted | SessionUpdate::CompactionReport(_) => {
                self.transcript.push_context_compaction();
                let _ = self.events_tx.send(ServerSessionEvent::ContextCompacted);
            }
            SessionUpdate::Usage { used, size } => {
                self.transcript.context_used = *used;
                self.transcript.context_window = *size;
                let _ = self.events_tx.send(ServerSessionEvent::Usage {
                    used: *used,
                    size: *size,
                });
            }
            SessionUpdate::TurnMetrics(metrics) => {
                self.transcript.apply_turn_metrics(metrics.clone());
                let _ = self.events_tx.send(ServerSessionEvent::TurnMetrics {
                    metrics: convert_turn_metrics(metrics),
                });
            }
            _ => {}
        }
    }
}
