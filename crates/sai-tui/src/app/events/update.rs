//! ACP `session/update` 前台状态分发：用户气泡、助手/思考流、工具卡片、任务清单与配置能力更新。

use crate::acp::SessionUpdate;

use super::super::App;

impl App {
    /// 将前台会话收到的单条 `session/update` 增量合入时间线、后台任务追踪器与界面状态。
    ///
    /// 参数:
    /// - `update`: ACP 会话流式更新事件
    pub(in crate::app) fn handle_session_update(&mut self, update: SessionUpdate) {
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
                    if !self.using_shared_worker_service() {
                        self.restore_backend_choices();
                    }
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
            SessionUpdate::InputPrediction { prompt_id, text } => {
                self.receive_prediction(prompt_id, text);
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
                self.current_goal = goal.map(super::super::GoalViewState::new);
            }
            SessionUpdate::RequestUsage(usage) => {
                self.transcript.apply_request_usage(&usage);
            }
            SessionUpdate::ContextCompacted | SessionUpdate::CompactionReport(_) => {
                self.transcript.push_context_compaction();
            }
            SessionUpdate::CompactionProgress { id, progress } => {
                self.transcript.apply_compaction_progress(id, progress);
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
}
