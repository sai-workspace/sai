//! ACP 异步事件与流式 `session/update` 状态分发。

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::transcript::short_id;
use crate::ui::overlay::parse_timestamp_secs;

use super::App;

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
                    || (!self.connecting
                        && !local_fallback
                        && self.transcript.session_id.as_deref() != Some(session_id.as_str()))
                {
                    return;
                }
                self.parallel_sessions.remove(&session_id);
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
                self.preserve_session_config = is_load;
                self.tier = tier;
                self.restore_model = !is_load && self.preferred_model.is_some();
                if is_load {
                    self.transcript.collapse_completed_turns();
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
                // 2. 【会话切换】【恢复偏好】历史会话以自身配置为准
                if is_load {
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
            AcpEvent::PermissionResolved { session_id, rpc_id } => {
                self.refresh_review_count();
                // 【子会话】【关闭审批】迟到的回执不能关闭下一张卡或其他会话的请求
                if self
                    .permission
                    .as_ref()
                    .is_some_and(|(req, _)| req.session_id == session_id && req.rpc_id == rpc_id)
                {
                    self.permission = None;
                    self.permission_detail_scroll = 0;
                    self.sync_wechat_state();
                }
                for slot in self.parallel_sessions.values_mut() {
                    if slot.permission.as_ref().is_some_and(|(req, _)| {
                        req.session_id == session_id && req.rpc_id == rpc_id
                    }) {
                        slot.permission = None;
                    }
                }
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
                self.handle_prompt_rejected(prompt_id, message);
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
                    } else {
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
                    let failed_resume = self.connecting && self.pending_resume.take().is_some();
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
                self.parallel_sessions.retain(|_, s| s.backend_id != 0);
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

    pub(super) fn handle_session_update(&mut self, update: SessionUpdate) {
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
                // 【任务清单】【拦截工具调用】将 agy `update_steps` 及同类 Todo 工具转为结构化任务清单，避免生成空白工具行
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
                        | "escalated"
                        | "degraded"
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
                if !self.connecting
                    && let Some(done) = self.background.on_tool_event(
                        &call_id,
                        entry_id,
                        Some(&name),
                        Some(&title),
                        Some(&kind),
                        Some(&status),
                        raw_input.as_ref(),
                    )
                    && !self.busy
                {
                    let en = crate::i18n::is_en(self.tool_labels);
                    let msg = match (done.failed, en) {
                        (true, true) => format!("Background task failed: {}", done.label),
                        (true, false) => format!("后台任务失败：{}", done.label),
                        (false, true) => format!("Background task completed: {}", done.label),
                        (false, false) => format!("后台任务已完成：{}", done.label),
                    };
                    self.toast(msg, done.failed);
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
                            | "escalated"
                            | "degraded"
                    )
                });
                // 【任务清单】【拦截增量更新】处理延迟回传 `rawInput` 的 Todo 工具更新事件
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
                if !is_terminal {
                    self.mark_async_turn_activity();
                } else {
                    if !self.busy && self.async_turn_last_event.is_some() {
                        // 工具刚返回终态时刷新异步计时并清除旧 usage 标记，防止等待模型下一轮 TTFT 时过早收尾
                        self.async_turn_last_event = Some(std::time::Instant::now());
                        self.async_turn_saw_usage = false;
                    }
                    self.request_git_changes_refresh(false);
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
                if !self.connecting
                    && let Some(done) = self.background.on_tool_event(
                        &call_id,
                        entry_id,
                        name.as_deref(),
                        title.as_deref(),
                        kind.as_deref(),
                        status.as_deref(),
                        raw_input.as_ref(),
                    )
                    && !self.busy
                {
                    let en = crate::i18n::is_en(self.tool_labels);
                    let msg = match (done.failed, en) {
                        (true, true) => format!("Background task failed: {}", done.label),
                        (true, false) => format!("后台任务失败：{}", done.label),
                        (false, true) => format!("Background task completed: {}", done.label),
                        (false, false) => format!("后台任务已完成：{}", done.label),
                    };
                    self.toast(msg, done.failed);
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
            SessionUpdate::AvailableCommands(cmds) => {
                self.available_commands = cmds;
            }
            SessionUpdate::ConfigOptions(opts) => {
                if !opts.is_empty() {
                    self.replace_primary_options(opts);
                    self.restore_backend_choices();
                    self.sync_wechat_state();
                }
            }
            SessionUpdate::CurrentMode(mode) => {
                if let Some(opt) = self
                    .config_options
                    .iter_mut()
                    .find(|opt| opt.id == "mode" || opt.category == "mode")
                {
                    opt.current_value = mode.clone();
                }
                self.current_mode = mode;
            }
            SessionUpdate::SessionTitle(title) => {
                if !title.trim().is_empty() {
                    if let Some(sid) = self.transcript.session_id.clone() {
                        self.sync_session_title_in_recent(&sid, &title);
                    }
                    self.transcript.title = Some(title);
                    self.sync_wechat_state();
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
                    self.async_turn_last_event = Some(std::time::Instant::now());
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
                // 1. 实时连续推进时若上一轮异步回合尚未到达静默结算窗口，立即封口上一轮，避免相邻两轮混并
                if !self.connecting && !self.busy && self.async_turn_last_event.is_some() {
                    self.finish_async_turn();
                }
                self.transcript.push_goal_turn(
                    round,
                    objective,
                    tokens_used,
                    token_budget,
                    time_used_seconds,
                );
                // 2. 立即点亮本轮活动计时与状态行，在首字返回前即给出明确的推进反馈
                if !self.connecting {
                    self.mark_async_turn_activity();
                }
            }
        }
    }

    /// 【配置热重载】【刷新前端宿主状态】响应内核 `reload_config` 事件，原地重新加载
    /// `prefs.json`、自定义主题、微信桥接凭证与补全索引缓存。
    pub(super) fn reload_host_config_from_disk(&mut self) {
        if !cfg!(test) {
            let prefs = super::UserPrefs::load();
            self.apply_reloaded_user_prefs(prefs);
        } else {
            self.completion_cache.invalidate();
        }
        self.toast(
            crate::i18n::t(
                self.tool_labels,
                "已重载配置（models / prefs / themes）",
                "Reloaded config (models / prefs / themes)",
            ),
            false,
        );
    }

    /// 将重新加载的 `UserPrefs` 应用到当前 TUI 宿主状态（不写回磁盘，便于单测独立验证）。
    ///
    /// 参数:
    /// - `prefs`: 刚从 `prefs.json` 读取并解析完成的偏好快照
    pub(crate) fn apply_reloaded_user_prefs(&mut self, prefs: super::UserPrefs) {
        // 1. 热重载自定义主题目录并切换至目标主题与铺底色开关
        crate::theme::init_by_id(&prefs.theme, prefs.paint_bg);

        // 2. 同步侧边栏、排队模式、工具标签风格、思考/Todo 折叠与默认思考等级偏好
        self.show_sidebar = prefs.show_sidebar;
        self.sidebar_ratio = prefs.sidebar_ratio.filter(|r| r.is_finite());
        self.show_message_overview = prefs.show_message_overview;
        self.display_width = prefs.display_width;
        self.queued_mode = prefs.queued_mode;
        self.tool_labels = prefs.tool_labels;
        self.apply_display_prefs(prefs.thought_compact, prefs.todos_compact);
        let selected = super::backend_prefs::BackendPrefs::load(&self.backend_key, &prefs);
        self.preferred_model = selected.model;
        self.preferred_thought_level = selected.thought_level;
        self.preferred_mode = selected.execution_mode;
        self.instruction_file = prefs.instruction_file;
        self.editor.set_history(prefs.input_history);

        // 3. 同步微信接入状态（已运行桥接时同步热刷登录凭证，开关变化时按需启停）
        self.wechat.persisted_enabled = prefs.wechat_enabled;
        if prefs.wechat_enabled {
            if self.wechat.enabled {
                if let Some(bridge) = &self.wechat.bridge {
                    let _ = bridge.reload_account();
                }
            } else if self.wechat.event_tx.is_some() {
                self.wechat.enabled = true;
                self.start_wechat_bridge();
            }
        } else if self.wechat.enabled {
            self.stop_wechat_bridge();
            self.wechat.enabled = false;
            self.wechat.state = crate::wechat::WechatBridgeState::Disabled;
        }

        // 4. 失效补全缓存以即时反映新增/修改的 SKILL.md 与工作区文件
        self.completion_cache.invalidate();
        self.sync_wechat_state();
    }
}
