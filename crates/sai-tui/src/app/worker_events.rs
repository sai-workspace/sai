//! 【Worker 编排】【独立后端 ACP 事件路由】处理来自 Worker 独立 `AcpClient` 的初始化握手、
//! 会话就绪、模型/思考等级/模式自动配置、权限分级/范围护栏判定、心跳动作采集以及 Turn 完成回传触发。

use std::time::Instant;

use crate::acp::{
    AcpCommand, AcpEvent, ConfigOption, ModeInfo, PermissionRequest, SessionUpdate,
};
use crate::worker::policy::{PermissionDecision, evaluate_permission};
use crate::worker::{WorkerPermissionPolicy, WorkerRpcResponse};

use super::App;

impl App {
    /// 【Worker 编排】【路由 Worker ACP 事件】按 `backend_id` 分发独立后端的 ACP 事件到前台或后台槽位。
    ///
    /// 参数:
    /// - `backend_id`: 产生该事件的 Worker ACP 后端编号（`>= 1`）
    /// - `ev`: 收到的 ACP 事件
    pub fn handle_worker_acp_event(&mut self, backend_id: u64, ev: AcpEvent) {
        let Some(slot_key) = self.workers.backend_to_slot.get(&backend_id).cloned() else {
            return;
        };
        let is_fg = self.active_backend_id == backend_id
            && self.active_slot_key().as_deref() == Some(slot_key.as_str());
        let is_worker = if is_fg {
            self.active_worker.is_some()
        } else {
            self.parallel_sessions
                .get(&slot_key)
                .is_some_and(|s| s.worker.is_some())
        };

        match ev {
            AcpEvent::Initialized { .. } => {
                let (cwd, resume_sid) = if is_fg {
                    (self.cwd.clone(), self.pending_resume.clone())
                } else if let Some(slot) = self.parallel_sessions.get(&slot_key) {
                    (slot.cwd.clone(), slot.pending_resume.clone())
                } else {
                    return;
                };
                if let Some(client) = self.client_for_backend(backend_id) {
                    if let Some(sid) = resume_sid {
                        client.send(AcpCommand::LoadSession {
                            session_id: sid,
                            cwd,
                        });
                    } else {
                        client.send(AcpCommand::NewSession { cwd });
                    }
                }
            }
            AcpEvent::SessionReady {
                session_id,
                config_options,
                modes,
                current_mode,
                current_model_name,
                is_load,
                ..
            } => {
                self.on_worker_session_ready(
                    backend_id,
                    &slot_key,
                    is_fg,
                    session_id,
                    config_options,
                    modes,
                    current_mode,
                    current_model_name,
                    is_load,
                );
            }
            AcpEvent::SessionsListed(_) => {}
            AcpEvent::Update { update, .. } => {
                if is_worker {
                    self.record_worker_update_telemetry(&slot_key, is_fg, &update);
                }
                if is_fg {
                    self.handle_session_update(update);
                } else if let Some(slot) = self.parallel_sessions.get_mut(&slot_key) {
                    slot.apply_update(update);
                }
            }
            AcpEvent::PermissionRequested(req) => {
                if is_worker {
                    self.on_worker_permission_requested(backend_id, &slot_key, is_fg, req);
                } else {
                    let req_for_wechat = req.clone();
                    if is_fg {
                        self.selection = None;
                        self.dragging = false;
                        self.dragging_scrollbar = false;
                        self.permission = Some((req, 0));
                        self.permission_detail_scroll = 0;
                        self.notify_wechat_permission_for_slot(None, None, &req_for_wechat);
                    } else if let Some(slot) = self.parallel_sessions.get_mut(&slot_key) {
                        let title = slot.display_title();
                        slot.permission = Some((req, 0));
                        slot.last_activity_at = Instant::now();
                        self.toast(
                            format!("后台会话「{title}」等待权限确认（点击右侧切换）"),
                            false,
                        );
                        self.notify_wechat_permission_for_slot(
                            Some(&slot_key),
                            Some(&format!("后台会话「{title}」")),
                            &req_for_wechat,
                        );
                    }
                }
            }
            AcpEvent::ElicitationRequested(req) => {
                let pending_record = crate::transcript::QuestionRecord::pending_from_request(&req);
                if is_fg {
                    self.selection = None;
                    self.dragging = false;
                    self.dragging_scrollbar = false;
                    self.transcript.attach_pending_question(pending_record);
                    self.elicitation = Some(super::ElicitationState::new(req));
                    if let Some(w) = &mut self.active_worker {
                        w.waiting_approval_since = Some(Instant::now());
                        w.approval_alerted = false;
                        w.current_action = Some("等待提问回复".into());
                    } else {
                        self.sync_wechat_state();
                        if let Some(state) = &self.elicitation {
                            self.notify_wechat_elicitation(state);
                        }
                    }
                } else if let Some(slot) = self.parallel_sessions.get_mut(&slot_key) {
                    let name = slot.display_title();
                    slot.transcript.attach_pending_question(pending_record);
                    slot.elicitation = Some(super::ElicitationState::new(req));
                    slot.last_activity_at = Instant::now();
                    if let Some(w) = &mut slot.worker {
                        w.waiting_approval_since = Some(Instant::now());
                        w.approval_alerted = false;
                        w.current_action = Some("等待提问回复".into());
                        self.toast(format!("Worker [{name}] 等待提问回复，点击右侧栏处理"), false);
                    } else {
                        self.toast(
                            format!("后台会话「{name}」等待提问回复（点击右侧切换）"),
                            false,
                        );
                    }
                }
            }
            AcpEvent::PromptFinished {
                prompt_id,
                stop_reason,
                usage,
            } => {
                if is_fg {
                    self.handle_prompt_finished(prompt_id, stop_reason.clone(), usage);
                    if is_worker && !self.busy {
                        self.on_worker_turn_finished(&slot_key, &stop_reason, None);
                    }
                } else if let Some((title, still_busy, next_msg)) =
                    self.parallel_sessions.get_mut(&slot_key).map(|slot| {
                        let next = slot.finish_prompt(prompt_id, &stop_reason, usage.as_ref());
                        (slot.display_title(), slot.busy, next)
                    })
                {
                    if is_worker && !still_busy {
                        self.on_worker_turn_finished(&slot_key, &stop_reason, None);
                    }
                    if let Some(msg) = next_msg {
                        let can_dispatch = self
                            .parallel_sessions
                            .get(&slot_key)
                            .is_some_and(|s| s.worker.as_ref().is_none_or(|w| !w.closed));
                        if can_dispatch {
                            self.dispatch_background_prompt(&slot_key, msg);
                        }
                    } else if !is_worker && !still_busy && stop_reason != "cancelled" {
                        self.toast(format!("后台会话「{title}」已完成回复"), false);
                    }
                }
                self.dispatch_background_queued_prompts();
            }
            AcpEvent::PromptRejected { prompt_id, message } => {
                let mut still_busy = false;
                if is_fg {
                    self.handle_prompt_rejected(prompt_id, message.clone());
                    still_busy = self.busy;
                } else if let Some(slot) = self.parallel_sessions.get_mut(&slot_key) {
                    slot.reject_prompt(prompt_id, message.clone());
                    still_busy = slot.busy;
                }
                if is_worker && !still_busy {
                    self.on_worker_turn_finished(&slot_key, "rejected", Some(&message));
                }
                self.dispatch_background_queued_prompts();
            }
            AcpEvent::ConfigUpdated(opts) => {
                self.on_worker_config_updated(&slot_key, is_fg, opts);
            }
            AcpEvent::HostConfigReloaded => {
                self.completion_cache.invalidate();
            }
            AcpEvent::SystemPromptSnapshot(snapshot) => {
                if is_fg {
                    self.open_system_prompt_viewer(snapshot);
                }
            }
            AcpEvent::SessionTreeSnapshot(snapshot) => {
                if is_fg {
                    self.open_session_tree_viewer(snapshot);
                }
            }
            AcpEvent::SessionTreeNavigated(nav) => {
                if is_fg {
                    self.apply_session_tree_navigated(nav);
                }
            }
            AcpEvent::BtwDelta {
                btw_id,
                text,
                is_thought,
                ..
            } => {
                if is_fg {
                    self.handle_btw_delta(btw_id, text, is_thought);
                }
            }
            AcpEvent::BtwFinished {
                btw_id,
                usage,
                error,
                cancelled,
                ..
            } => {
                if is_fg {
                    self.handle_btw_finished(btw_id, usage, error, cancelled);
                }
            }
            AcpEvent::Error(msg) => {
                self.on_worker_error(&slot_key, is_fg, msg);
            }
            AcpEvent::Disconnected(reason) => {
                self.on_worker_disconnected(backend_id, &slot_key, is_fg, reason);
            }
        }
    }

    /// 采集 Worker 流式工具调用次数与最近动作摘要，供侧栏单行心跳与结构化契约使用。
    pub(super) fn record_worker_update_telemetry(
        &mut self,
        slot_key: &str,
        is_fg: bool,
        update: &SessionUpdate,
    ) {
        let (inc_tool, action_label) = match update {
            SessionUpdate::ToolCall { title, name, .. } => {
                let label = if !title.trim().is_empty() {
                    title.trim().to_string()
                } else {
                    name.trim().to_string()
                };
                (true, (!label.is_empty()).then_some(label))
            }
            SessionUpdate::ToolCallUpdate { title, .. } => (
                false,
                title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
            ),
            SessionUpdate::AgentMessageChunk(_) => (false, Some("生成回复".into())),
            SessionUpdate::AgentThoughtChunk(_) => (false, Some("思考中".into())),
            _ => return,
        };

        let meta = if is_fg {
            self.active_worker.as_mut()
        } else {
            self.parallel_sessions
                .get_mut(slot_key)
                .and_then(|s| s.worker.as_mut())
        };
        if let Some(w) = meta {
            if inc_tool {
                w.tool_calls_count = w.tool_calls_count.saturating_add(1);
            }
            if let Some(act) = action_label {
                w.current_action = Some(act);
            }
            if w.turn_started_at.is_none() && !w.closed {
                w.turn_started_at = Some(Instant::now());
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_worker_session_ready(
        &mut self,
        backend_id: u64,
        slot_key: &str,
        is_fg: bool,
        session_id: String,
        config_options: Vec<ConfigOption>,
        modes: Vec<ModeInfo>,
        current_mode: Option<String>,
        current_model_name: Option<String>,
        is_load: bool,
    ) {
        // 1. 将会话 ID 与能力列表写入前台或后台 Worker/独立后端槽位
        let (req_model, req_effort, req_mode, opts_ref, modes_ref) = if is_fg {
            self.connecting = false;
            self.pending_resume = None;
            self.transcript.session_id = Some(session_id.clone());
            if !config_options.is_empty() {
                self.config_options = config_options;
            }
            if !modes.is_empty() {
                self.modes = modes;
            }
            if let Some(m) = current_mode {
                self.current_mode = m;
            }
            if let Some(name) = current_model_name {
                self.fallback_model_name = name;
            }
            if is_load {
                self.transcript.collapse_completed_turns();
                self.auto_follow = true;
            }
            let w = self.active_worker.as_ref();
            (
                w.and_then(|x| x.requested_model.clone()),
                w.and_then(|x| x.requested_effort.clone()),
                w.and_then(|x| x.requested_mode.clone()),
                self.config_options.clone(),
                self.modes.clone(),
            )
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
            slot.connecting = false;
            slot.pending_resume = None;
            slot.session_id = session_id.clone();
            slot.transcript.session_id = Some(session_id.clone());
            if !config_options.is_empty() {
                slot.config_options = config_options;
            }
            if !modes.is_empty() {
                slot.modes = modes;
            }
            if let Some(m) = current_mode {
                slot.current_mode = m;
            }
            if let Some(name) = current_model_name {
                slot.fallback_model_name = name;
            }
            if is_load {
                slot.transcript.collapse_completed_turns();
            }
            let w = slot.worker.as_ref();
            (
                w.and_then(|x| x.requested_model.clone()),
                w.and_then(|x| x.requested_effort.clone()),
                w.and_then(|x| x.requested_mode.clone()),
                slot.config_options.clone(),
                slot.modes.clone(),
            )
        } else {
            return;
        };

        // 2. 匹配并下发 `--model` / `--effort` / `--mode` 配置
        let mut acks: usize = 0;
        let mut config_error: Option<String> = None;

        if let Some(query) = req_model.as_deref() {
            match resolve_config_value(&opts_ref, "model", query) {
                Ok((config_id, value, already_set)) => {
                    if !already_set
                        && let Some(client) = self.client_for_backend(backend_id)
                    {
                        client.send(AcpCommand::SetConfigOption {
                            session_id: session_id.clone(),
                            config_id,
                            value,
                        });
                        acks += 1;
                    }
                }
                Err(err) => {
                    config_error = Some(err);
                }
            }
        }

        if config_error.is_none()
            && let Some(query) = req_effort.as_deref()
        {
            match resolve_config_value(&opts_ref, "thought_level", query) {
                Ok((config_id, value, already_set)) => {
                    if !already_set
                        && let Some(client) = self.client_for_backend(backend_id)
                    {
                        client.send(AcpCommand::SetConfigOption {
                            session_id: session_id.clone(),
                            config_id,
                            value,
                        });
                        acks += 1;
                    }
                }
                Err(err) => {
                    config_error = Some(err);
                }
            }
        }

        if config_error.is_none()
            && let Some(query) = req_mode.as_deref()
            && let Some(mode_id) = resolve_mode_id(&modes_ref, query)
            && let Some(client) = self.client_for_backend(backend_id)
        {
            client.send(AcpCommand::SetMode {
                session_id: session_id.clone(),
                mode_id,
            });
        }

        // 3. 若模型/思考等级匹配失败，明确报错并通知等待者或创建者，避免用错模型静默执行
        if let Some(err) = config_error {
            self.record_worker_notice(slot_key, is_fg, err.clone(), true);
            if is_fg {
                self.queued_messages.clear();
            } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
                slot.queued_messages.clear();
            }
            self.on_worker_turn_finished(slot_key, "config_error", Some(&err));
            return;
        }

        if is_fg {
            if let Some(w) = &mut self.active_worker {
                w.pending_config_acks = acks;
            }
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key)
            && let Some(w) = &mut slot.worker
        {
            w.pending_config_acks = acks;
        }

        // 4. 无需等待配置回执时立即派发排队中的首条任务
        if acks == 0 {
            self.dispatch_worker_queued_if_ready(slot_key, is_fg);
        }
    }

    fn on_worker_config_updated(
        &mut self,
        slot_key: &str,
        is_fg: bool,
        opts: Vec<ConfigOption>,
    ) {
        let ready_now = if is_fg {
            let had_opts = !opts.is_empty();
            if had_opts {
                self.config_options = opts;
            }
            if had_opts && let Some(followup) = self.pending_model_config_followup.take() {
                let label = if followup.model_label.trim().is_empty() {
                    followup.target_model
                } else {
                    followup.model_label
                };
                self.open_post_model_config(&label);
            }
            if let Some(w) = &mut self.active_worker {
                w.pending_config_acks = w.pending_config_acks.saturating_sub(1);
                w.pending_config_acks == 0
            } else {
                false
            }
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
            if !opts.is_empty() {
                slot.config_options = opts;
            }
            if let Some(w) = &mut slot.worker {
                w.pending_config_acks = w.pending_config_acks.saturating_sub(1);
                w.pending_config_acks == 0
            } else {
                false
            }
        } else {
            false
        };
        if ready_now {
            self.dispatch_worker_queued_if_ready(slot_key, is_fg);
        }
    }

    pub(super) fn on_worker_permission_requested(
        &mut self,
        backend_id: u64,
        slot_key: &str,
        is_fg: bool,
        req: PermissionRequest,
    ) {
        let (policy, scope, cwd) = if is_fg {
            (
                self.active_worker
                    .as_ref()
                    .map(|w| w.permission_policy)
                    .unwrap_or(WorkerPermissionPolicy::Ask),
                self.active_worker.as_ref().and_then(|w| w.scope.clone()),
                self.cwd.clone(),
            )
        } else {
            self.parallel_sessions
                .get(slot_key)
                .map(|s| {
                    (
                        s.worker
                            .as_ref()
                            .map(|w| w.permission_policy)
                            .unwrap_or(WorkerPermissionPolicy::Ask),
                        s.worker.as_ref().and_then(|w| w.scope.clone()),
                        s.cwd.clone(),
                    )
                })
                .unwrap_or((WorkerPermissionPolicy::Ask, None, self.cwd.clone()))
        };

        match evaluate_permission(policy, scope.as_deref(), &cwd, &req) {
            PermissionDecision::Allow(option_id) => {
                if let Some(client) = self.client_for_backend(backend_id) {
                    client.send(AcpCommand::AnswerPermission {
                        rpc_id: req.rpc_id,
                        option_id,
                    });
                }
            }
            PermissionDecision::Deny(reason) => {
                if let Some(client) = self.client_for_backend(backend_id) {
                    client.send(AcpCommand::AnswerPermission {
                        rpc_id: req.rpc_id,
                        option_id: None,
                    });
                }
                if policy != WorkerPermissionPolicy::Deny {
                    self.record_worker_notice(slot_key, is_fg, reason, true);
                }
            }
            PermissionDecision::Ask => {
                let req_title = req.title.clone();
                let req_for_wechat = req.clone();
                if is_fg {
                    let worker_label = self
                        .active_worker
                        .as_ref()
                        .map(|w| format!("Worker [{}]", w.name));
                    self.permission = Some((req, 0));
                    self.permission_detail_scroll = 0;
                    if let Some(w) = &mut self.active_worker {
                        w.waiting_approval_since = Some(Instant::now());
                        w.approval_alerted = false;
                        w.current_action = Some(format!("待审: {req_title}"));
                    }
                    self.notify_wechat_permission_for_slot(
                        None,
                        worker_label.as_deref(),
                        &req_for_wechat,
                    );
                } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
                    let name = slot.display_title();
                    slot.permission = Some((req, 0));
                    if let Some(w) = &mut slot.worker {
                        w.waiting_approval_since = Some(Instant::now());
                        w.approval_alerted = false;
                        w.current_action = Some(format!("待审: {req_title}"));
                    }
                    self.toast(
                        format!("Worker [{name}] 等待权限审批，按 Alt+1..9 或点击右侧栏处理"),
                        false,
                    );
                    self.notify_wechat_permission_for_slot(
                        Some(slot_key),
                        Some(&format!("Worker [{name}]")),
                        &req_for_wechat,
                    );
                }
            }
        }
    }

    fn on_worker_error(&mut self, slot_key: &str, is_fg: bool, msg: String) {
        self.record_worker_notice(slot_key, is_fg, msg.clone(), true);
        let was_configuring = if is_fg {
            self.connecting = false;
            if let Some(w) = &mut self.active_worker {
                let pending = w.pending_config_acks > 0;
                w.pending_config_acks = 0;
                w.last_error = Some(msg.clone());
                w.exit_reason = Some("error".into());
                pending
            } else {
                false
            }
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
            slot.connecting = false;
            if let Some(w) = &mut slot.worker {
                let pending = w.pending_config_acks > 0;
                w.pending_config_acks = 0;
                w.last_error = Some(msg.clone());
                w.exit_reason = Some("error".into());
                pending
            } else {
                false
            }
        } else {
            false
        };
        if was_configuring {
            self.on_worker_turn_finished(slot_key, "config_error", Some(&msg));
        }
    }

    fn on_worker_disconnected(
        &mut self,
        backend_id: u64,
        slot_key: &str,
        is_fg: bool,
        reason: String,
    ) {
        self.workers.backend_to_slot.remove(&backend_id);
        self.workers.backend_info.remove(&backend_id);
        self.workers.clients.remove(&backend_id);
        let wid = self.slot_worker_id(slot_key);
        let already_closed = if is_fg {
            self.active_worker.as_ref().is_some_and(|w| w.closed)
        } else {
            self.parallel_sessions
                .get(slot_key)
                .and_then(|s| s.worker.as_ref())
                .is_some_and(|w| w.closed)
        };
        if already_closed {
            return;
        }
        self.record_worker_notice(slot_key, is_fg, reason.clone(), true);
        if is_fg {
            self.connecting = false;
            self.busy = false;
            self.in_flight_prompts.clear();
            self.queued_messages.clear();
            self.permission = None;
            self.elicitation = None;
            if let Some(w) = &mut self.active_worker {
                w.closed = true;
                w.turn_started_at = None;
                w.waiting_approval_since = None;
                w.exit_reason = Some("disconnected".into());
                w.last_error = Some(reason.clone());
            }
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
            slot.connecting = false;
            slot.busy = false;
            slot.in_flight_prompts.clear();
            slot.queued_messages.clear();
            slot.permission = None;
            slot.elicitation = None;
            if let Some(w) = &mut slot.worker {
                w.closed = true;
                w.turn_started_at = None;
                w.waiting_approval_since = None;
                w.exit_reason = Some("disconnected".into());
                w.last_error = Some(reason.clone());
            }
        }
        if let Some(wid) = wid {
            self.workers.resolve_waiters(
                &wid,
                WorkerRpcResponse::Err {
                    message: format!("Worker {wid} 后端断开连接: {reason}"),
                },
            );
            self.check_barrier_waiters();
        }
    }

    fn record_worker_notice(&mut self, slot_key: &str, is_fg: bool, msg: String, is_error: bool) {
        if is_fg {
            self.transcript.push_notice(msg.clone(), is_error);
            self.toast(msg, is_error);
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
            slot.transcript.push_notice(msg, is_error);
        }
    }

    fn dispatch_worker_queued_if_ready(&mut self, slot_key: &str, is_fg: bool) {
        if is_fg {
            if !self.is_generating()
                && !self.connecting
                && self
                    .active_worker
                    .as_ref()
                    .is_none_or(|w| w.pending_config_acks == 0 && !w.closed)
                && let Some(msg) = self.queued_messages.pop_front()
            {
                if let Some(w) = &mut self.active_worker {
                    w.turn_started_at = Some(Instant::now());
                }
                self.dispatch_prompt(msg);
            }
        } else {
            let _ = slot_key;
            self.dispatch_background_queued_prompts();
        }
    }
}

/// 在 ACP `config_options` 中按精确或子串匹配目标配置值（如 `model` 或 `thought_level`）。
///
/// 参数:
/// - `opts`: ACP 返回的配置项列表
/// - `target_kind`: 目标配置类别/ID（`"model"` 或 `"thought_level"`）
/// - `query`: 用户输入的 ID 或名称关键词
///
/// 返回:
/// - `Ok((config_id, resolved_value, already_active))` 或带可选值列表的 `Err`
fn resolve_config_value(
    opts: &[ConfigOption],
    target_kind: &str,
    query: &str,
) -> Result<(String, String, bool), String> {
    let q = query.trim();
    let q_lower = q.to_ascii_lowercase();
    let Some(opt) = opts.iter().find(|c| {
        c.id == target_kind
            || c.category == target_kind
            || (target_kind == "thought_level" && c.id == "reasoning_effort")
    }) else {
        return Ok((target_kind.to_string(), q.to_string(), false));
    };

    if opt.options.is_empty() {
        let same = opt.current_value.eq_ignore_ascii_case(q);
        return Ok((opt.id.clone(), q.to_string(), same));
    }
    // 1. 优先精确匹配 value 或 name
    if let Some(c) = opt
        .options
        .iter()
        .find(|o| o.value.eq_ignore_ascii_case(q) || o.name.eq_ignore_ascii_case(q))
    {
        return Ok((
            opt.id.clone(),
            c.value.clone(),
            opt.current_value == c.value,
        ));
    }
    // 2. 其次按子串模糊匹配 value 或 name
    if let Some(c) = opt.options.iter().find(|o| {
        o.value.to_ascii_lowercase().contains(&q_lower)
            || o.name.to_ascii_lowercase().contains(&q_lower)
    }) {
        return Ok((
            opt.id.clone(),
            c.value.clone(),
            opt.current_value == c.value,
        ));
    }
    let choices: Vec<String> = opt
        .options
        .iter()
        .map(|o| {
            if o.name.is_empty() || o.name == o.value {
                o.value.clone()
            } else {
                format!("{} ({})", o.value, o.name)
            }
        })
        .collect();
    Err(format!(
        "目标 ACP 后端未找到 {target_kind}='{q}'，可选项: {}",
        choices.join(", ")
    ))
}

fn resolve_mode_id(modes: &[ModeInfo], query: &str) -> Option<String> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    let q_lower = q.to_ascii_lowercase();
    modes
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(q) || m.name.eq_ignore_ascii_case(q))
        .or_else(|| {
            modes.iter().find(|m| {
                m.id.to_ascii_lowercase().contains(&q_lower)
                    || m.name.to_ascii_lowercase().contains(&q_lower)
            })
        })
        .map(|m| m.id.clone())
        .or_else(|| Some(q.to_string()))
}
