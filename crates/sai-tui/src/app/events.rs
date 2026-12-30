//! ACP 异步事件与流式 `session/update` 状态分发。

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::transcript::short_id;
use crate::ui::overlay::parse_timestamp_secs;

use super::App;

mod disconnect;
pub(crate) mod shared;
#[cfg(test)]
mod shared_tests;
mod update;

impl App {
    /// 【主后端】【同步选项】用 opts 替换当前连接的能力列表，缓存该连接已经确认的模式和模型。
    fn replace_primary_options(&mut self, opts: Vec<crate::acp::ConfigOption>) {
        self.config_options = opts;
        if let Some(mode) = self
            .config_options
            .iter()
            .find(|o| o.id == "mode" || o.category == "mode")
        {
            self.current_mode = mode.current_value.clone();
        }
        if self
            .config_options
            .iter()
            .any(|o| (o.id == "model" || o.category == "model") && !o.current_value.is_empty())
        {
            self.primary_model_label = Some(self.model_label());
        }
    }

    pub fn handle_acp_event(&mut self, ev: AcpEvent) {
        match ev {
            AcpEvent::Initialized {
                agent_name,
                agent_version,
            } => {
                self.agent_banner = if agent_version.is_empty() {
                    agent_name
                } else {
                    format!("{agent_name} v{agent_version}")
                };
                if let Some(client) = &self.client {
                    // 1. 【终端启动】【会话优先】内置内核等会话就绪再刷新历史，外部后端沿用原有顺序
                    if !self.primary_host.is_builtin {
                        client.send(AcpCommand::ListSessions { cwd: None });
                    }
                    if let Some(sid) = self.pending_resume.clone() {
                        client.send(AcpCommand::LoadSession {
                            session_id: sid,
                            cwd: self.cwd.clone(),
                        });
                    } else {
                        client.send(AcpCommand::NewSession {
                            cwd: self.cwd.clone(),
                        });
                    }
                }
            }
            AcpEvent::SessionReady {
                session_id,
                config_options,
                modes,
                current_mode,
                current_model_name,
                tier,
                is_load,
            } => {
                // 【终端启动】【本地助手】默认 Bot 绑定报错后仍会新建普通会话，只允许填入空白主会话
                let local_fallback = !is_load
                    && self.primary_host.is_builtin
                    && self.primary_host.builtin_launch.default_bot_id.is_some()
                    && self.transcript.session_id.is_none();
                if self.active_backend_id != 0
                    || (self.connecting
                        && self.using_shared_worker_service()
                        && self.pending_resume.as_deref().is_some_and(|target| {
                            target != session_id
                                && !(self.primary_host.is_builtin
                                    && !self.primary_host.detached.contains_key(target)
                                    && session_id.starts_with(target))
                        }))
                    || (!self.connecting
                        && !local_fallback
                        && self.transcript.session_id.as_deref() != Some(session_id.as_str()))
                {
                    return;
                }
                self.restore_pending_input(&session_id, true);
                self.connecting = false;
                // 历史回放完成后重置后台任务与异步续答状态，避免将旧会话记录误判为运行中
                self.pending_resume = None;
                self.background.clear();
                self.todo_call_ids.clear();
                self.async_turn_last_event = None;
                self.async_turn_saw_usage = false;
                self.transcript.session_id = Some(session_id.clone());
                // 1. 【会话切换】【替换能力】空列表也属于目标会话，不能复用前一后端的选择
                self.current_mode = "default".into();
                self.replace_primary_options(config_options);
                self.modes = modes;
                if let Some(mode) = current_mode {
                    self.current_mode = mode;
                }
                if let Some(name) = current_model_name {
                    self.primary_model_label = Some(name);
                }
                self.fallback_model_name = self
                    .primary_model_label
                    .clone()
                    .unwrap_or_else(|| "—".into());
                let shared_backend = self.using_shared_worker_service();
                self.preserve_session_config = is_load || shared_backend;
                self.tier = tier;
                self.restore_model = !is_load && !shared_backend && self.preferred_model.is_some();
                if is_load {
                    self.transcript.collapse_completed_turns();
                    if self.primary_host.is_builtin {
                        self.md_cache.request_resume(&self.transcript);
                    }
                    self.subagents.on_session_loaded(Some(&session_id));
                    let msg = if crate::i18n::is_en(self.tool_labels) {
                        format!("Resumed session #{}", short_id(&session_id))
                    } else {
                        format!("已恢复会话 #{}", short_id(&session_id))
                    };
                    self.toast(msg, false);
                    self.auto_follow = true;
                    self.maybe_prompt_resume_paused_goal();
                } else {
                    self.current_goal = None;
                }
                // 2. 【会话切换】【恢复偏好】历史会话与共享服务接管均以服务端配置为准，禁止重置共享模式与模型
                if is_load || shared_backend {
                    self.last_auto_applied_mode = Some(session_id.clone());
                    self.last_auto_applied_thought = self.current_session_model_key();
                } else {
                    self.restore_backend_choices();
                }
                self.flush_pending_bot_bind();
                if let Some(client) = &self.client {
                    client.send(AcpCommand::ListSessions { cwd: None });
                }
                self.sync_wechat_state();
                self.on_wechat_session_ready(&session_id, is_load);
            }
            AcpEvent::SessionsListed(mut list) => {
                list.sort_by(|a, b| {
                    let ta = parse_timestamp_secs(&a.updated_at).unwrap_or(0);
                    let tb = parse_timestamp_secs(&b.updated_at).unwrap_or(0);
                    tb.cmp(&ta)
                });
                self.recent_sessions = list;
                self.refresh_resume_picker_items();
                self.on_wechat_sessions_listed();
            }
            AcpEvent::Update { session_id, update } => {
                if session_id.is_empty() && matches!(update, SessionUpdate::InputPrediction { .. })
                {
                    return;
                }
                if matches!(update, SessionUpdate::CompactionProgress { .. })
                    && !self.accepts_compaction_progress(0, &session_id, &session_id)
                {
                    return;
                }
                // 1. 若属于后台并行会话池中的会话，原地推进其独立状态，不污染当前前台
                if !session_id.is_empty()
                    && self.transcript.session_id.as_deref() != Some(session_id.as_str())
                    && self.pending_resume.as_deref() != Some(session_id.as_str())
                    && self.route_background_update(&session_id, update.clone())
                {
                    return;
                }
                // 2. 前台正查看独立 Worker 时，主后端未命中的迟到推送直接忽略
                if self.active_backend_id != 0 {
                    return;
                }
                // 3. 【终端启动】【历史回放】内置内核按前缀加载后用完整 ID 回放，首条匹配后锁定该会话
                if self.connecting
                    && self.primary_host.is_builtin
                    && self.transcript.session_id.is_none()
                    && let Some(target) = &mut self.pending_resume
                    && !self.primary_host.detached.contains_key(target)
                    && target != &session_id
                    && !target.trim().is_empty()
                    && session_id.starts_with(target.trim())
                {
                    target.clone_from(&session_id);
                }
                // 4. 忽略未在池中且不属于当前会话的迟到推送
                let current = self.transcript.session_id.as_deref();
                let stale = if self.connecting {
                    self.pending_resume
                        .as_deref()
                        .map_or(current == Some(session_id.as_str()), |target| {
                            target != session_id
                        })
                } else {
                    current.is_some_and(|active| active != session_id)
                };
                if !session_id.is_empty() && stale {
                    return;
                }
                if self.active_worker.is_some()
                    && let Some(slot_key) = self.active_slot_key()
                {
                    self.record_worker_update_telemetry(&slot_key, true, &update);
                }
                self.handle_session_update(update);
            }
            AcpEvent::TurnJoined {
                session_id,
                prompt_id,
            } => {
                self.handle_turn_joined(session_id, prompt_id);
            }
            AcpEvent::WorkerSnapshots {
                session_id,
                workers,
            } => {
                self.handle_worker_snapshots(session_id, workers);
            }
            AcpEvent::PermissionResolved { session_id, rpc_id } => {
                // 【子会话】【关闭审批】迟到的回执不能关闭下一张卡或其他会话的请求，并同步清理已决表单
                self.handle_primary_permission_resolved(&session_id, &rpc_id);
            }
            AcpEvent::PermissionRequested(req) => {
                if req.tool_call_id.starts_with("bot_review_") {
                    self.refresh_review_count();
                }
                let is_fg = req.session_id.is_empty()
                    || (self.active_backend_id == 0
                        && self.transcript.session_id.as_deref() == Some(req.session_id.as_str()));
                if is_fg {
                    if self.active_worker.is_some()
                        && let Some(slot_key) = self.active_slot_key()
                    {
                        self.on_worker_permission_requested(0, &slot_key, true, req);
                        return;
                    }
                } else if self
                    .parallel_sessions
                    .get(&req.session_id)
                    .is_some_and(|s| s.worker.is_some())
                {
                    let slot_key = req.session_id.clone();
                    self.on_worker_permission_requested(0, &slot_key, false, req);
                    return;
                }
                if let Some(fg_req) = self.route_background_permission(req) {
                    self.selection = None;
                    self.dragging = false;
                    self.dragging_scrollbar = false;
                    let req_for_wechat = fg_req.clone();
                    self.permission = Some((fg_req, 0));
                    self.permission_detail_scroll = 0;
                    if !req_for_wechat.tool_call_id.starts_with("bot_review_") {
                        self.notify_wechat_permission_for_slot(None, None, &req_for_wechat);
                    }
                }
            }
            AcpEvent::ElicitationRequested(req) => {
                if let Some(fg_req) = self.route_background_elicitation(req) {
                    self.selection = None;
                    self.dragging = false;
                    self.dragging_scrollbar = false;
                    let pending_record =
                        crate::transcript::QuestionRecord::pending_from_request(&fg_req);
                    self.transcript.attach_pending_question(pending_record);
                    let state = super::ElicitationState::new(fg_req);
                    self.elicitation = Some(state);
                    if let Some(w) = &mut self.active_worker {
                        w.waiting_approval_since = Some(std::time::Instant::now());
                        w.approval_alerted = false;
                        w.current_action = Some("等待提问回复".into());
                    }
                    self.sync_wechat_state();
                    if let Some(state) = &self.elicitation {
                        self.notify_wechat_elicitation(state);
                    }
                }
            }
            AcpEvent::PromptFinished {
                prompt_id,
                stop_reason,
                usage,
            } => {
                if self.route_background_prompt_finished(prompt_id, &stop_reason, usage.as_ref()) {
                    return;
                }
                let stop_for_worker = stop_reason.clone();
                self.handle_prompt_finished(prompt_id, stop_reason, usage);
                self.request_git_changes_refresh(false);
                if self.active_backend_id == 0
                    && !self.busy
                    && self.active_worker.is_some()
                    && let Some(slot_key) = self.active_slot_key()
                {
                    self.on_worker_turn_finished(&slot_key, &stop_for_worker, None);
                    self.dispatch_background_queued_prompts();
                }
            }
            AcpEvent::PromptRejected { prompt_id, message } => {
                if self.route_background_prompt_rejected(prompt_id, &message) {
                    return;
                }
                let err_for_worker = message.clone();
                if !self.take_foreground_joined_rejected(prompt_id) {
                    self.handle_prompt_rejected(prompt_id, message);
                }
                if self.active_backend_id == 0
                    && !self.busy
                    && self.active_worker.is_some()
                    && let Some(slot_key) = self.active_slot_key()
                {
                    self.on_worker_turn_finished(&slot_key, "rejected", Some(&err_for_worker));
                    self.dispatch_background_queued_prompts();
                }
            }
            AcpEvent::ConfigUpdated(opts) => {
                if self.active_backend_id == 0 && !opts.is_empty() {
                    self.replace_primary_options(opts);
                    if let Some(followup) = self.pending_model_config_followup.take() {
                        // 标记已处理本模型思考等级同步，交由随后的交互配置弹窗决定，避免后台并发抢写
                        self.last_auto_applied_thought = self.current_session_model_key();
                        let label = if followup.model_label.trim().is_empty() {
                            followup.target_model
                        } else {
                            followup.model_label
                        };
                        self.open_post_model_config(&label);
                    } else if !self.using_shared_worker_service() {
                        self.restore_backend_choices();
                    }
                }
                self.sync_wechat_state();
                self.on_wechat_config_updated();
            }
            AcpEvent::HostConfigReloaded => {
                if self.active_backend_id == 0 {
                    self.reload_host_config_from_disk();
                } else {
                    self.completion_cache.invalidate();
                }
            }
            AcpEvent::RequestExported { session_id, result } => {
                self.request_exported(0, session_id, result);
            }
            AcpEvent::SystemPromptSnapshot(snapshot) => {
                self.route_prompt_snapshot(0, snapshot);
            }
            AcpEvent::SessionTreeSnapshot(snapshot) => {
                if self.active_backend_id == 0
                    && self.transcript.session_id.as_deref() == Some(snapshot.session_id.as_str())
                {
                    self.open_session_tree_viewer(snapshot);
                }
            }
            AcpEvent::SessionTreeNavigated(nav) => {
                if self.active_backend_id == 0
                    && self.transcript.session_id.as_deref() == Some(nav.session_id.as_str())
                {
                    self.apply_session_tree_navigated(nav);
                }
            }
            AcpEvent::BtwDelta {
                btw_id,
                text,
                is_thought,
                ..
            } => {
                if self.active_backend_id == 0 {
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
                if self.active_backend_id == 0 {
                    self.handle_btw_finished(btw_id, usage, error, cancelled);
                }
            }
            AcpEvent::Error(msg) => {
                if self.active_backend_id == 0 {
                    // 【终端启动】【恢复失败】没有就绪事件时仍提供历史列表，方便重新选择会话
                    let failed_resume = self.fail_pending_resume();
                    self.connecting = false;
                    if failed_resume
                        && self.primary_host.is_builtin
                        && let Some(client) = &self.client
                    {
                        client.send(AcpCommand::ListSessions { cwd: None });
                    }
                    self.transcript.clear_preparing_tool_calls();
                    self.transcript.push_notice(msg.clone(), true);
                }
                self.toast(msg.clone(), true);
                self.on_wechat_acp_error(&msg);
            }
            AcpEvent::Disconnected(reason) => {
                // 仅清理属于主后端（backend_id == 0）的槽位，保留独立运行的 Worker 后端；先唤醒挂起等待者
                let mut lost_worker_ids: Vec<String> = self
                    .parallel_sessions
                    .values()
                    .filter(|s| s.backend_id == 0)
                    .filter_map(|s| s.worker.as_ref().map(|w| w.worker_id.clone()))
                    .collect();
                if self.active_backend_id == 0
                    && let Some(w) = &self.active_worker
                {
                    lost_worker_ids.push(w.worker_id.clone());
                }
                if self.using_shared_worker_service() {
                    self.fail_pending_resume();
                    self.client = None;
                    self.primary_host.offline = true;
                    self.primary_host.epoch = self.primary_host.epoch.saturating_add(1);
                    self.suspend_primary_slots();
                } else {
                    self.parallel_sessions.retain(|_, s| s.backend_id != 0);
                }
                if self.active_backend_id == 0 {
                    self.connecting = false;
                    self.pending_resume = None;
                    self.active_worker = None;
                    self.in_flight_prompts.clear();
                    self.busy = false;
                    self.async_turn_last_event = None;
                    self.async_turn_saw_usage = false;
                    self.permission = None;
                    self.elicitation = None;
                    self.model_config_modal = None;
                    self.pending_model_config_followup = None;
                    self.goal_modal = None;
                    self.current_goal = None;
                    self.background.clear();
                    self.subagents.clear();
                    self.todo_call_ids.clear();
                    self.transcript.clear_preparing_tool_calls();
                    self.transcript.clear_compaction_preview();
                    self.transcript.dismiss_prediction();
                    self.transcript.push_notice(reason.clone(), true);
                }
                for wid in &lost_worker_ids {
                    self.workers.resolve_waiters(
                        wid,
                        crate::worker::WorkerRpcResponse::Err {
                            message: format!("Worker {wid} 宿主主后端断开连接: {reason}"),
                        },
                    );
                }
                if !lost_worker_ids.is_empty() {
                    self.check_barrier_waiters();
                }
                self.toast(reason, true);
                self.sync_wechat_state();
            }
        }
    }
}
