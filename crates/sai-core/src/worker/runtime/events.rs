//! 【Worker 编排】【后台事件与屏障唤醒】处理来自各托管 Worker 后端的 `AcpEvent` 流、
//! 权限策略自动/人工裁决、超时强制取消、Artifact 归档及单/多目标 Wait 屏障唤醒。

use std::time::Instant;

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::worker::artifacts::{
    WorkerTimelineEvent, WorkerTurnArtifactMeta, append_timeline_event, format_compact_reply,
    save_turn_artifact,
};
use crate::worker::policy::{PermissionDecision, evaluate_permission};
use crate::worker::worktree::remove_worktree;
use crate::worker::{WorkerRpcResponse, WorkerSummary};

use super::WorkerRuntimeEvent;
use super::actor::WorkerActorState;

impl WorkerActorState {
    /// 【Worker 编排】【分发单条后端事件】更新指定 Worker 状态、对话流、权限裁决与等待器。
    ///
    /// 参数:
    /// - `worker_id`: 事件来源 Worker 短 ID
    /// - `event`: 底层后端发来的 `AcpEvent`
    pub(super) fn handle_backend_event(&mut self, worker_id: &str, event: AcpEvent) {
        if !self.workers.contains_key(worker_id) {
            // 若该 Worker 已通过 detach 转为宿主独立会话，持续将其底层事件转发给宿主会话池
            if let Some(detached_sid) = self.detached_event_routes.get(worker_id).cloned() {
                if let Some(bridge) = &self.session_bridge {
                    bridge.forward_detached_event(&detached_sid, &event);
                }
                if matches!(event, AcpEvent::Disconnected(_)) {
                    self.detached_event_routes.remove(worker_id);
                }
            }
            return;
        }
        // 【Worker 编排】【过滤迟到事件】后端关闭后忽略退出通知，避免重复结算最后一轮
        if self
            .workers
            .get(worker_id)
            .is_some_and(|w| w.handle.is_none())
        {
            return;
        }
        let is_streaming_delta = matches!(
            &event,
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(_)
                    | SessionUpdate::AgentThoughtChunk(_)
                    | SessionUpdate::ToolCallUpdate { .. },
                ..
            }
        );
        match event {
            AcpEvent::Initialized { .. } => {
                // 1. 握手完成后立即发起新建会话请求
                if let Some(w) = self.workers.get_mut(worker_id) {
                    w.status = "starting".into();
                    let cwd = w.cwd.clone();
                    if let Some(handle) = &w.handle {
                        handle.send(AcpCommand::NewSession { cwd });
                    }
                }
            }
            AcpEvent::SessionReady {
                session_id,
                current_model_name,
                config_options,
                ..
            } => {
                // 2. 绑定会话 ID、应用角色指定的 model/effort/mode 并派发首轮任务指令
                if let Some(w) = self.workers.get_mut(worker_id) {
                    w.config_options = config_options;
                    w.connecting = false;
                    w.session_id = Some(session_id.clone());
                    w.transcript.session_id = Some(session_id.clone());
                    if let Some(model) = current_model_name.filter(|s| !s.trim().is_empty()) {
                        w.model = model;
                    }
                    if let Some(handle) = &w.handle {
                        if let Some(model) = w.pending_model.take() {
                            handle.send(AcpCommand::SetConfigOption {
                                session_id: session_id.clone(),
                                config_id: "model".into(),
                                value: model,
                            });
                        }
                        if let Some(effort) = w.pending_effort.take() {
                            handle.send(AcpCommand::SetConfigOption {
                                session_id: session_id.clone(),
                                config_id: "thought_level".into(),
                                value: effort,
                            });
                        }
                        if let Some(mode) = w.pending_mode.take() {
                            handle.send(AcpCommand::SetMode {
                                session_id: session_id.clone(),
                                mode_id: mode,
                            });
                        }
                        if let Some(prompt) = w.pending_prompt.take() {
                            self.next_prompt_id = self.next_prompt_id.wrapping_add(1).max(1);
                            let prompt_id = self.next_prompt_id;
                            w.active_prompt_id = Some(prompt_id);
                            w.busy = true;
                            w.status = "running".into();
                            w.turn_started_at = Some(Instant::now());
                            w.transcript.begin_turn();
                            w.transcript.push_user(prompt.clone(), Vec::new());
                            handle.send(AcpCommand::Prompt {
                                prompt_id,
                                session_id,
                                text: prompt,
                                images: Vec::new(),
                            });
                        } else {
                            w.busy = false;
                            w.status = "idle".into();
                        }
                    }
                }
            }
            AcpEvent::Update { update, .. } => {
                self.apply_session_update(worker_id, update);
            }
            AcpEvent::PermissionResolved { session_id, rpc_id } => {
                if let Some(w) = self.workers.get_mut(worker_id)
                    && w.permission_source.as_ref() == Some(&rpc_id)
                    && w.pending_permission
                        .as_ref()
                        .is_some_and(|p| p.session_id == session_id)
                {
                    w.permission_source = None;
                    w.pending_permission = None;
                }
            }
            AcpEvent::PermissionRequested(req) => {
                // 3. 按策略档位与 `--scope` 目录护栏裁决：自动放行/拒绝，或挂起通知 GUI 人工审批
                let decision = match self.workers.get(worker_id) {
                    Some(w) => evaluate_permission(w.permission, w.scope.as_deref(), &w.cwd, &req),
                    None => return,
                };
                match decision {
                    PermissionDecision::Allow(option_id) => {
                        if let Some(w) = self.workers.get_mut(worker_id)
                            && let Some(handle) = &w.handle
                        {
                            handle.send(AcpCommand::AnswerPermission {
                                rpc_id: req.rpc_id,
                                option_id,
                            });
                        }
                    }
                    PermissionDecision::Deny(reason) => {
                        if let Some(w) = self.workers.get_mut(worker_id) {
                            w.transcript
                                .push_notice(format!("权限已拒绝: {reason}"), true);
                            if let Some(handle) = &w.handle {
                                handle.send(AcpCommand::AnswerPermission {
                                    rpc_id: req.rpc_id,
                                    option_id: None,
                                });
                            }
                        }
                    }
                    PermissionDecision::Ask => {
                        let mut req = req;
                        if let Some(w) = self.workers.get_mut(worker_id) {
                            // 1. 【子任务】【审批认领】禁止迟到的裁决命中复用相同调用编号的下一项申请
                            let id = format!("worker_req_{:032x}", rand::random::<u128>());
                            w.permission_source =
                                Some(std::mem::replace(&mut req.rpc_id, id.into()));
                            w.status = "waiting_permission".into();
                            w.pending_permission = Some(req.clone());
                            w.transcript
                                .push_notice(format!("等待人工审批: {}", req.title), false);
                        }
                        self.emit_event(WorkerRuntimeEvent::PermissionRequested {
                            worker_id: worker_id.to_string(),
                            request: Box::new(req),
                        });
                    }
                }
            }
            AcpEvent::ElicitationRequested(req) => {
                // Worker 后台运行不允许无限阻塞等待交互表单，直接优雅取消并告知模型
                if let Some(w) = self.workers.get_mut(worker_id) {
                    w.transcript.push_notice(
                        format!("后台 Worker 自动取消交互提问: {}", req.message),
                        false,
                    );
                    if let Some(handle) = &w.handle {
                        handle.send(AcpCommand::AnswerElicitation {
                            rpc_id: req.rpc_id,
                            action: "cancel".into(),
                            content: None,
                        });
                    }
                }
            }
            // 【子代理】【回合匹配】旧回合的结束事件不能释放新任务占用的名额
            AcpEvent::PromptFinished { prompt_id, .. }
            | AcpEvent::PromptRejected { prompt_id, .. }
                if self
                    .workers
                    .get(worker_id)
                    .is_none_or(|w| w.active_prompt_id != Some(prompt_id)) =>
            {
                return;
            }
            AcpEvent::PromptFinished {
                stop_reason, usage, ..
            } => {
                self.finish_worker_turn(worker_id, &stop_reason, usage.as_ref(), None);
            }
            AcpEvent::PromptRejected { message, .. } => {
                self.finish_worker_turn(worker_id, "error", None, Some(message));
            }
            AcpEvent::Error(message) => {
                if let Some(w) = self.workers.get_mut(worker_id) {
                    w.last_error = Some(message.clone());
                    w.transcript.push_notice(message, true);
                }
            }
            AcpEvent::Disconnected(reason) => {
                let err = if reason.trim().is_empty() {
                    "Worker 后端连接断开".to_string()
                } else {
                    format!("Worker 后端断开: {reason}")
                };
                self.finish_worker_turn(worker_id, "disconnected", None, Some(err));
                if let Some(w) = self.workers.get_mut(worker_id) {
                    w.handle = None;
                }
            }
            AcpEvent::ConfigUpdated(opts) => {
                self.apply_session_update(worker_id, SessionUpdate::ConfigOptions(opts));
            }
            AcpEvent::TurnJoined { .. }
            | AcpEvent::WorkerSnapshots { .. }
            | AcpEvent::SessionsListed(_)
            | AcpEvent::HostConfigReloaded
            | AcpEvent::SystemPromptSnapshot(_)
            | AcpEvent::RequestExported { .. }
            | AcpEvent::SessionTreeSnapshot(_)
            | AcpEvent::SessionTreeNavigated(_)
            | AcpEvent::BtwDelta { .. }
            | AcpEvent::BtwFinished { .. } => {}
        }

        self.mark_worker_snapshot_dirty(worker_id, !is_streaming_delta);
        self.flush_waiters();
    }

    /// 【子任务】【回报父会话】按完成事件中的父会话编号发送一次结果，保留原有界面通知。
    fn deliver_parent_reply(&self, event: &WorkerRuntimeEvent) {
        let WorkerRuntimeEvent::TurnFinished {
            worker_id,
            parent_session_id,
            name,
            status,
            summary,
            error,
            changed_files,
            diff_stat,
            artifact_path,
            recent_user_messages,
        } = event
        else {
            return;
        };
        let Some(route) = self.parent_routes.get(parent_session_id) else {
            return;
        };
        if status == "cancelled" {
            return;
        }
        let text = crate::kernel::personal::format_worker_event_wakeup(
            worker_id,
            name,
            if status == "idle" {
                "completed"
            } else {
                status
            },
            error.as_deref().unwrap_or(summary),
            changed_files,
            diff_stat.as_deref(),
            artifact_path.as_deref(),
            recent_user_messages,
        );
        let _ = route.send((parent_session_id.clone(), text));
    }

    /// 将增量 `SessionUpdate` 投影到指定 Worker 的 `Transcript` 与工具统计中。
    fn apply_session_update(&mut self, worker_id: &str, update: SessionUpdate) {
        let Some(w) = self.workers.get_mut(worker_id) else {
            return;
        };
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => w.transcript.append_assistant(&chunk),
            SessionUpdate::AgentThoughtChunk(chunk) => w.transcript.append_thought(&chunk),
            SessionUpdate::ToolCall {
                call_id,
                name,
                title,
                kind,
                status,
                raw_input,
                output,
                diffs,
                ..
            } => {
                if w.seen_tool_calls.insert(call_id.clone()) {
                    w.tool_calls_count += 1;
                }
                w.transcript.upsert_tool(
                    call_id,
                    Some(name),
                    Some(title),
                    Some(kind),
                    Some(status),
                    raw_input,
                    output,
                    diffs,
                );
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
                ..
            } => {
                if w.seen_tool_calls.insert(call_id.clone()) {
                    w.tool_calls_count += 1;
                }
                w.transcript
                    .upsert_tool(call_id, name, title, kind, status, raw_input, output, diffs);
            }
            SessionUpdate::ToolCallOutputDelta { call_id, chunk } => {
                w.transcript.append_tool_output_delta(&call_id, &chunk);
            }
            SessionUpdate::ToolCallPreparing { call_id, name } => {
                w.transcript.mark_tool_call_preparing(&call_id, &name);
            }
            SessionUpdate::ToolCallArgumentDelta { call_id, chunk } => {
                w.transcript.append_tool_argument_delta(&call_id, &chunk);
            }
            SessionUpdate::Plan(items) => w.transcript.update_plan(items),
            SessionUpdate::ContextCompacted | SessionUpdate::CompactionReport(_) => {
                w.transcript.push_context_compaction();
            }
            SessionUpdate::GoalTurnStarted {
                round,
                objective,
                tokens_used,
                token_budget,
                time_used_seconds,
            } => {
                w.transcript.push_goal_turn(
                    round,
                    objective,
                    tokens_used,
                    token_budget,
                    time_used_seconds,
                );
            }
            SessionUpdate::RequestUsage(usage) => w.transcript.apply_request_usage(&usage),
            SessionUpdate::TurnMetrics(metrics) => w.transcript.apply_turn_metrics(metrics),
            SessionUpdate::ConfigOptions(opts) => {
                if let Some(model) = opts
                    .iter()
                    .find(|o| o.id == "model" || o.category == "model")
                    && !model.current_value.is_empty()
                {
                    w.model.clone_from(&model.current_value);
                }
                w.config_options = opts;
            }
            SessionUpdate::UserMessageChunk { .. }
            | SessionUpdate::AvailableCommands(_)
            | SessionUpdate::CurrentMode(_)
            | SessionUpdate::SessionTitle(_)
            | SessionUpdate::InputPrediction { .. }
            | SessionUpdate::Usage { .. }
            | SessionUpdate::GoalUpdated(_)
            | SessionUpdate::CompactionProgress { .. } => {}
        }
    }

    /// 【Worker 编排】【收尾单轮执行】刷新耗时、Worktree Diff、落盘 Artifact 并处理 `oneshot` 清理。
    fn finish_worker_turn(
        &mut self,
        worker_id: &str,
        stop_reason: &str,
        usage: Option<&crate::acp::TurnUsage>,
        error: Option<String>,
    ) {
        let runs_root = self.runs_root.clone();
        let run_id = self.run_id.clone();
        // 【子任务】【回报去重】同步等待者直接收到结果，超时后迟到的完成事件不再向父会话投递
        let notify_parent = self
            .workers
            .get(worker_id)
            .is_some_and(|w| w.is_in_flight())
            && !self.waiters.iter().any(|waiter| {
                !waiter.reply.is_closed() && waiter.targets.iter().any(|id| id == worker_id)
            });

        let (should_close_oneshot, timeline_ev, finished_ev) = {
            let Some(w) = self.workers.get_mut(worker_id) else {
                return;
            };
            w.connecting = false;
            w.busy = false;
            w.active_prompt_id = None;
            w.pending_permission = None;
            w.permission_source = None;
            let elapsed_ms = w
                .turn_started_at
                .take()
                .map(|t| t.elapsed().as_millis().min(u64::MAX as u128) as u64)
                .unwrap_or(0);
            w.last_duration_ms = Some(elapsed_ms);

            let model_label = if w.model.is_empty() {
                w.acp.clone()
            } else {
                w.model.clone()
            };
            w.transcript.finish_turn(&model_label, stop_reason, usage);
            w.turns_completed += 1;
            w.refresh_worktree_diff();

            let full_reply = w
                .transcript
                .last_turn_final_assistant_text()
                .map(|(_, t)| t)
                .unwrap_or_default();

            let exit_reason = if stop_reason.eq_ignore_ascii_case("disconnected") {
                "disconnected".to_string()
            } else if error.is_some() {
                "error".to_string()
            } else if stop_reason.eq_ignore_ascii_case("cancelled") {
                "cancelled".to_string()
            } else {
                "completed".to_string()
            };
            w.exit_reason = Some(exit_reason.clone());
            w.status = if exit_reason == "disconnected" {
                "disconnected".into()
            } else if error.is_some() {
                "error".into()
            } else if exit_reason == "cancelled" {
                "cancelled".into()
            } else if w.oneshot {
                "completed".into()
            } else {
                "idle".into()
            };
            if let Some(err_msg) = error {
                w.last_error = Some(err_msg);
            }

            // 1. 落盘本轮完整输出 Artifact 并生成上下文友好的紧凑回复
            let meta = WorkerTurnArtifactMeta {
                run_id: run_id.clone(),
                worker_id: w.worker_id.clone(),
                name: w.name.clone(),
                turn: w.turns_completed,
                acp: w.acp.clone(),
                model: model_label,
                role: w.role.clone(),
                group: w.group.clone(),
                exit_reason: exit_reason.clone(),
                duration_ms: elapsed_ms,
                tool_calls_count: w.tool_calls_count,
                changed_files: w.changed_files.clone(),
                diff_stat: w.diff_stat.clone(),
                worktree_branch: w.worktree.as_ref().map(|wt| wt.branch.clone()),
                reply_chars: full_reply.chars().count(),
                created_at: chrono::Utc::now().to_rfc3339(),
            };
            let saved_path = save_turn_artifact(&runs_root, &meta, &full_reply);
            let compact = format_compact_reply(&full_reply, saved_path.as_deref());
            w.artifact_path = saved_path;
            w.last_reply = (!compact.is_empty()).then_some(compact);

            let ev = WorkerTimelineEvent {
                ts: chrono::Utc::now().to_rfc3339(),
                run_id,
                event: "turn_finished".into(),
                worker_id: w.worker_id.clone(),
                name: w.name.clone(),
                parent_session_id: w.parent_session_id.clone(),
                group: w.group.clone(),
                role: w.role.clone(),
                duration_ms: Some(elapsed_ms),
                exit_reason: Some(exit_reason),
                detail: w.last_error.clone(),
            };
            let finished_ev = WorkerRuntimeEvent::TurnFinished {
                worker_id: w.worker_id.clone(),
                parent_session_id: w.parent_session_id.clone(),
                name: w.name.clone(),
                status: w.status.clone(),
                summary: w.last_reply.clone().unwrap_or_default(),
                error: w.last_error.clone(),
                changed_files: w.changed_files.clone(),
                diff_stat: w.diff_stat.clone(),
                artifact_path: w
                    .artifact_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
                recent_user_messages: Vec::new(),
            };
            // 2. 【Worker 编排】【保留会话】仅一次性任务释放后端，多轮任务复用当前句柄和会话
            (w.oneshot, ev, finished_ev)
        };

        append_timeline_event(&runs_root, &timeline_ev);
        if notify_parent {
            self.deliver_parent_reply(&finished_ev);
        }
        self.emit_event(finished_ev);

        if should_close_oneshot
            && let Some(w) = self.workers.get_mut(worker_id)
            && let Some(handle) = w.handle.take()
        {
            tokio::spawn(async move {
                handle.shutdown().await;
            });
            // 无代码改动的一次性只读 worktree 顺手清理，有改动的保留待用户/模型 merge
            if w.changed_files.is_empty()
                && let Some(wt) = w.worktree.take()
            {
                remove_worktree(&wt);
            }
        }
    }

    /// 【Worker 编排】【巡检超时与唤醒等待器】取消已超时的活跃 Worker，并唤醒已满足条件的屏障等待器。
    pub(super) fn tick_timeouts_and_waiters(&mut self) {
        let now = Instant::now();
        let mut timed_out_ids = Vec::new();
        for (id, w) in &self.workers {
            if w.is_in_flight()
                && let (Some(started), Some(limit)) = (w.turn_started_at, w.timeout_secs)
                && started.elapsed().as_secs() >= limit
            {
                timed_out_ids.push(id.clone());
            }
        }
        let any_timed_out = !timed_out_ids.is_empty();
        for wid in timed_out_ids {
            if let Some(w) = self.workers.get_mut(&wid) {
                if let (Some(handle), Some(sid)) = (&w.handle, &w.session_id) {
                    handle.send(AcpCommand::Cancel {
                        session_id: sid.clone(),
                    });
                }
                w.last_error = Some(format!(
                    "执行超时（{}s），已自动取消",
                    w.timeout_secs.unwrap_or(0)
                ));
                w.transcript
                    .push_notice(w.last_error.clone().unwrap_or_default(), true);
                w.snapshot_dirty = true;
            }
            self.finish_worker_turn(
                &wid,
                "cancelled",
                None,
                Some("Worker 执行超过 timeout_secs 上限".into()),
            );
        }
        if any_timed_out {
            self.publish_snapshots();
        }

        self.flush_waiters_at(now);
    }

    /// 按当前时刻检查全部挂起等待器并向已就绪或已超时的调用方发送结果。
    pub(super) fn flush_waiters(&mut self) {
        self.flush_waiters_at(Instant::now());
    }

    fn flush_waiters_at(&mut self, now: Instant) {
        let mut remaining = Vec::with_capacity(self.waiters.len());
        for waiter in std::mem::take(&mut self.waiters) {
            let all_done = waiter
                .targets
                .iter()
                .all(|id| self.workers.get(id).is_none_or(|w| !w.is_in_flight()));
            let expired = now >= waiter.deadline;
            if !all_done && !expired {
                remaining.push(waiter);
                continue;
            }

            if let Some(single_id) = waiter.single_target {
                let resp = match self.workers.get(&single_id) {
                    Some(w) if expired && w.is_in_flight() => WorkerRpcResponse::Err {
                        message: format!("等待 Worker `{}` ({}) 完成超时", w.name, w.worker_id),
                    },
                    Some(w) => {
                        let summary = w.to_summary(true);
                        let reply = summary.last_reply.clone();
                        let message = format!(
                            "Worker `{}` ({}) 回合结束（状态: {}）",
                            summary.name, summary.worker_id, summary.status
                        );
                        WorkerRpcResponse::Ok {
                            message,
                            worker: Some(Box::new(summary)),
                            workers: Vec::new(),
                            reply,
                            capabilities: None,
                        }
                    }
                    None => WorkerRpcResponse::Err {
                        message: format!("目标 Worker `{single_id}` 已被移除"),
                    },
                };
                let _ = waiter.reply.send(resp);
            } else {
                let summaries: Vec<WorkerSummary> = waiter
                    .targets
                    .iter()
                    .filter_map(|id| self.workers.get(id).map(|w| w.to_summary(true)))
                    .collect();
                let resp = if expired && !all_done {
                    let pending: Vec<String> = waiter
                        .targets
                        .iter()
                        .filter(|id| self.workers.get(*id).is_some_and(|w| w.is_in_flight()))
                        .cloned()
                        .collect();
                    WorkerRpcResponse::Err {
                        message: format!(
                            "等待 Worker 组完成超时，仍在运行: {}",
                            pending.join(", ")
                        ),
                    }
                } else {
                    WorkerRpcResponse::Ok {
                        message: format!("已等待 {} 个 Worker 完成", summaries.len()),
                        worker: None,
                        workers: summaries,
                        reply: None,
                        capabilities: None,
                    }
                };
                let _ = waiter.reply.send(resp);
            }
        }
        self.waiters = remaining;
    }
}
