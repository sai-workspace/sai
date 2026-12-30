//! 【Worker 编排】【独立后端 ACP 事件路由】处理来自 Worker 独立 `AcpClient` 的初始化握手、
//! 会话就绪、模型/思考等级/模式自动配置、权限分级/范围护栏判定、心跳动作采集以及 Turn 完成回传触发。

use std::time::Instant;

use crate::acp::{AcpCommand, AcpEvent, PermissionRequest, SessionUpdate};
use crate::worker::policy::{PermissionDecision, evaluate_permission};
use crate::worker::{WorkerPermissionPolicy, WorkerRpcResponse};

use super::App;

mod session;
mod shared;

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
            AcpEvent::PermissionResolved { session_id, rpc_id } => {
                self.on_worker_permission_resolved(&slot_key, is_fg, &session_id, &rpc_id);
            }
            AcpEvent::TurnJoined {
                session_id,
                prompt_id,
            } => {
                self.on_worker_turn_joined(&slot_key, is_fg, &session_id, prompt_id);
            }
            AcpEvent::WorkerSnapshots {
                session_id,
                workers,
            } => {
                self.on_worker_worker_snapshots(session_id, workers);
            }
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
            AcpEvent::SessionsListed(mut list) => {
                if is_fg && self.active_bot.is_some() {
                    list.sort_by(|a, b| {
                        let ta =
                            crate::ui::overlay::parse_timestamp_secs(&a.updated_at).unwrap_or(0);
                        let tb =
                            crate::ui::overlay::parse_timestamp_secs(&b.updated_at).unwrap_or(0);
                        tb.cmp(&ta)
                    });
                    self.recent_sessions = list;
                    self.refresh_resume_picker_items();
                }
            }
            AcpEvent::Update { session_id, update } => {
                if matches!(update, SessionUpdate::CompactionProgress { .. })
                    && !self.accepts_compaction_progress(backend_id, &slot_key, &session_id)
                {
                    return;
                }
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
                if req.tool_call_id.starts_with("bot_review_") {
                    self.refresh_review_count();
                }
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
                        if !req_for_wechat.tool_call_id.starts_with("bot_review_") {
                            self.notify_wechat_permission_for_slot(None, None, &req_for_wechat);
                        }
                    } else if let Some(slot) = self.parallel_sessions.get_mut(&slot_key) {
                        let title = slot.display_title();
                        slot.permission = Some((req, 0));
                        slot.last_activity_at = Instant::now();
                        self.toast(
                            format!("后台会话「{title}」等待权限确认（点击右侧切换）"),
                            false,
                        );
                        if !req_for_wechat.tool_call_id.starts_with("bot_review_") {
                            self.notify_wechat_permission_for_slot(
                                Some(&slot_key),
                                Some(&format!("后台会话「{title}」")),
                                &req_for_wechat,
                            );
                        }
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
                        self.toast(
                            format!("Worker [{name}] 等待提问回复，点击右侧栏处理"),
                            false,
                        );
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
                    if !self.take_foreground_joined_rejected(prompt_id) {
                        self.handle_prompt_rejected(prompt_id, message.clone());
                    }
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
            AcpEvent::RequestExported { session_id, result } => {
                self.request_exported(backend_id, session_id, result);
            }
            AcpEvent::SystemPromptSnapshot(snapshot) => {
                self.route_prompt_snapshot(backend_id, snapshot);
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
            self.transcript.clear_compaction_preview();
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
            slot.transcript.clear_compaction_preview();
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
