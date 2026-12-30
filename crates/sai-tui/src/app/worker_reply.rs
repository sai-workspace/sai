//! 【Worker 编排】【回传、Artifact 落盘与状态聚合】负责 Worker Turn 结束提取正文、
//! 采集 Worktree 变更摘要、落盘 Artifact 与协作树时间线、合批/去重回传创建者以及侧边栏快照聚合。

use crate::transcript::short_id;
use crate::worker::artifacts::{
    WorkerTimelineEvent, WorkerTurnArtifactMeta, append_timeline_event, format_compact_reply,
    save_turn_artifact,
};
use crate::worker::worktree::{WorktreeHandle, collect_git_diff_summary};
use crate::worker::{WorkerRpcResponse, WorkerSummary, parse_worker_slot_key};

use super::acp_pool::PendingCallbackEntry;
use super::session_slot::{
    SessionLiveStatus, SidebarWorkerItem, has_active_command_tool, last_turn_assistant_text,
};
use super::worker_callback_fmt::format_human_takeover_block;
use super::{App, QueuedMessage};

impl App {
    /// 【Worker 编排】【Turn 结束自动回传创建者】记录本轮耗时/改动/Artifact，唤醒 `--wait` 与 Fan-in 屏障或合批回传创建者。
    ///
    /// 参数:
    /// - `slot_key`: 完成本轮的 Worker 槽位键
    /// - `stop_reason`: ACP 结束原因（`end_turn` / `timeout` / `rejected` / `cancelled` 等）
    /// - `error_msg`: 失败时的错误信息（成功时为 `None`）
    pub(super) fn on_worker_turn_finished(
        &mut self,
        slot_key: &str,
        stop_reason: &str,
        error_msg: Option<&str>,
    ) {
        let lower_stop = stop_reason.trim().to_ascii_lowercase();
        if matches!(lower_stop.as_str(), "cancelled" | "canceled") {
            if let Some(wid) = self.slot_worker_id(slot_key) {
                self.workers.resolve_waiters(
                    &wid,
                    WorkerRpcResponse::Err {
                        message: format!("Worker {wid} 本轮任务已中断"),
                    },
                );
            }
            self.check_barrier_waiters();
            return;
        }

        let exit_reason = if lower_stop == "timeout" {
            "timeout".to_string()
        } else if lower_stop == "rejected" {
            "rejected".to_string()
        } else if error_msg.is_some() {
            "error".to_string()
        } else {
            "completed".to_string()
        };

        // 1. 提取正文、更新轮次指标、采集 Worktree diff 摘要
        let is_fg = self.active_slot_key().as_deref() == Some(slot_key);
        let extracted = if is_fg {
            let text = last_turn_assistant_text(&self.transcript);
            let model_label = self.model_label();
            let wt = self.active_worktree.as_ref();
            let Some(w) = self.active_worker.as_mut() else {
                return;
            };
            finalize_worker_meta(w, wt, text, model_label, &exit_reason, error_msg)
        } else {
            let Some(slot) = self.parallel_sessions.get_mut(slot_key) else {
                return;
            };
            let text = last_turn_assistant_text(&slot.transcript);
            let model_label = slot.model_label();
            let wt = slot.worktree.as_ref();
            let Some(w) = slot.worker.as_mut() else {
                return;
            };
            finalize_worker_meta(w, wt, text, model_label, &exit_reason, error_msg)
        };

        let body = if let Some(err) = error_msg {
            format!("执行失败: {err}")
        } else {
            extracted
                .reply_text
                .clone()
                .unwrap_or_else(|| "（本轮未产生助手正文回复）".into())
        };

        // 2. Artifact-first：将本轮完整正文与结构化元数据落盘并追加协作树时间线
        let meta_artifact = WorkerTurnArtifactMeta {
            run_id: self.workers.run_id.clone(),
            worker_id: extracted.worker_id.clone(),
            name: extracted.name.clone(),
            turn: extracted.turn,
            acp: extracted.acp_label.clone(),
            model: extracted.model_label.clone(),
            role: extracted.role.clone(),
            group: extracted.group.clone(),
            exit_reason: exit_reason.clone(),
            duration_ms: extracted.duration_ms.unwrap_or(0),
            tool_calls_count: extracted.tool_calls_count,
            changed_files: extracted.changed_files.clone(),
            diff_stat: extracted.diff_stat.clone(),
            worktree_branch: extracted.worktree_branch.clone(),
            reply_chars: body.chars().count(),
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        let artifact_path = save_turn_artifact(&self.workers.runs_root, &meta_artifact, &body);
        let artifact_path_str = artifact_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        if let Some(path_str) = &artifact_path_str {
            if is_fg {
                if let Some(w) = &mut self.active_worker {
                    w.last_artifact_path = Some(path_str.clone());
                }
            } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key)
                && let Some(w) = &mut slot.worker
            {
                w.last_artifact_path = Some(path_str.clone());
            }
        }
        append_timeline_event(
            &self.workers.runs_root,
            &WorkerTimelineEvent {
                ts: chrono::Utc::now().to_rfc3339(),
                run_id: self.workers.run_id.clone(),
                event: "turn_finished".into(),
                worker_id: extracted.worker_id.clone(),
                name: extracted.name.clone(),
                parent_session_id: extracted.parent_key.clone(),
                group: extracted.group.clone(),
                role: extracted.role.clone(),
                duration_ms: extracted.duration_ms,
                exit_reason: Some(exit_reason.clone()),
                detail: artifact_path_str.clone(),
            },
        );

        // 3. 若有 `--wait` 同步等待者，直接返回完整正文结果并标记已消费，抑制重复推送
        let summary = self.worker_summary_for_key(slot_key, true).map(Box::new);
        let wait_reply = match format_human_takeover_block(&extracted.recent_user_messages) {
            Some(block) => format!("{block}\n\n[Worker 输出]\n{body}"),
            None => body.clone(),
        };
        let wait_resp = if let Some(err) = error_msg {
            WorkerRpcResponse::Err {
                message: format!(
                    "Worker {} ({}) 执行失败: {err}",
                    extracted.worker_id, extracted.name
                ),
            }
        } else {
            WorkerRpcResponse::Ok {
                message: format!("Worker {} ({}) 已完成", extracted.worker_id, extracted.name),
                worker: summary,
                workers: Vec::new(),
                reply: Some(wait_reply),
                capabilities: None,
            }
        };
        let consumed_by_waiter = self
            .workers
            .resolve_waiters(&extracted.worker_id, wait_resp);
        if consumed_by_waiter {
            self.mark_worker_turn_consumed(slot_key);
        }

        // 4. 优先检查 Fan-in 屏障等待者（若所有目标已就绪则当场唤醒并标记已消费）
        let waiting_in_barrier = self.has_barrier_waiting_for(&extracted.worker_id);
        let _ = self.check_barrier_waiters();

        // 5. 异步模式：按 Artifact-first 折叠超长正文，并走分组/去抖合批通道投递给创建者
        if !consumed_by_waiter && !waiting_in_barrier && !extracted.parent_key.is_empty() {
            let compact_body = format_compact_reply(&body, artifact_path.as_deref());
            let entry = PendingCallbackEntry {
                worker_id: extracted.worker_id.clone(),
                turn: extracted.turn,
                name: extracted.name.clone(),
                acp_label: extracted.acp_label.clone(),
                model_label: extracted.model_label.clone(),
                status_word: exit_reason,
                duration_ms: extracted.duration_ms,
                changed_files: extracted.changed_files,
                artifact_path: artifact_path_str,
                body: compact_body,
                recent_user_messages: extracted.recent_user_messages,
            };
            self.enqueue_or_deliver_async_callback(&extracted.parent_key, extracted.group, entry);
        }

        // 6. 若标记了 `--oneshot`，释放子进程但保留只读记录供侧栏点击复盘
        if extracted.oneshot {
            self.close_single_worker(slot_key, false);
        }
    }

    /// 【子任务】【定位父会话】根据父会话键返回正在运行的内置后端和实际会话编号。
    pub(super) fn busy_parent_target(
        &self,
        key: &str,
    ) -> Option<(&crate::backend::BackendHandle, &str)> {
        let (backend, sid, ready) = if self.active_slot_key().as_deref() == Some(key)
            || self.transcript.session_id.as_deref() == Some(key)
        {
            (
                self.active_backend_id,
                self.transcript.session_id.as_deref()?,
                self.is_generating()
                    && !self.connecting
                    && self.active_worker.as_ref().is_none_or(|w| !w.closed),
            )
        } else {
            let slot = self.parallel_sessions.get(key)?;
            (
                slot.backend_id,
                slot.session_id.as_str(),
                slot.is_generating()
                    && !slot.connecting
                    && slot.worker.as_ref().is_none_or(|w| !w.closed),
            )
        };
        if !ready || sid.is_empty() {
            return None;
        }
        let client = self.client_for_backend(backend)?;
        let builtin = if backend == 0 {
            self.primary_host.is_builtin
        } else {
            client.is_builtin()
        };
        builtin.then_some((client, sid))
    }

    /// 将 Worker 完成回执投递到创建者会话（支持创建者在前台、后台并行池或本身也是父 Worker）。
    ///
    /// 参数:
    /// - `parent_key`: 创建者会话 ID 或槽位键
    /// - `message`: 封装后的 Worker 回复文本
    ///
    /// 返回:
    /// - 成功投递或入队返回 `true`
    pub(super) fn deliver_reply_to_parent(&mut self, parent_key: &str, message: String) -> bool {
        // 【子任务】【回合内回报】内部编号不会触发真人插话信号，也无需等待独立的回合结束事件
        if let Some((client, session_id)) = self.busy_parent_target(parent_key) {
            client.send(crate::acp::AcpCommand::Prompt {
                prompt_id: 0,
                session_id: session_id.to_owned(),
                text: message,
                images: Vec::new(),
            });
            return true;
        }
        // 1. 创建者当前位于前台
        if self.active_slot_key().as_deref() == Some(parent_key)
            || self.transcript.session_id.as_deref() == Some(parent_key)
        {
            if self.is_generating() || self.connecting {
                self.queued_messages.push_back(QueuedMessage {
                    text: message,
                    images: Vec::new(),
                    already_displayed: false,
                    from_user: false,
                });
            } else {
                self.dispatch_prompt(QueuedMessage {
                    text: message,
                    images: Vec::new(),
                    already_displayed: false,
                    from_user: false,
                });
            }
            return true;
        }
        // 2. 创建者停泊在后台并行池中
        if let Some(slot) = self.parallel_sessions.get_mut(parent_key) {
            slot.queued_messages.push_back(QueuedMessage {
                text: message,
                images: Vec::new(),
                already_displayed: false,
                from_user: false,
            });
            self.dispatch_background_queued_prompts();
            return true;
        }
        false
    }

    /// 结合显式 `--parent` / 环境变量与进行中的命令工具调用，精确解析创建者会话键。
    ///
    /// 参数:
    /// - `explicit`: 显式传入的父会话 ID 或 `AGY_TUI_SESSION_ID`
    ///
    /// 返回:
    /// - 创建者的唯一会话键
    pub(super) fn resolve_parent_session_key(&self, explicit: Option<&str>) -> String {
        if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            return raw.to_string();
        }
        // 1. 在所有共享主后端（backend_id == 0）会话中查找正在执行命令类工具的会话，唯一命中即精准归属
        let mut active_exec: Vec<String> = Vec::new();
        if self.active_backend_id == 0
            && has_active_command_tool(&self.transcript)
            && let Some(key) = self.active_slot_key()
        {
            active_exec.push(key);
        }
        for (key, slot) in &self.parallel_sessions {
            if slot.backend_id == 0
                && slot
                    .transcript
                    .for_tool_status()
                    .is_some_and(has_active_command_tool)
            {
                active_exec.push(key.clone());
            }
        }
        if active_exec.len() == 1 {
            return active_exec.remove(0);
        }
        // 2. 其次回退至当前前台会话，或池中首个普通会话
        if let Some(key) = self.active_slot_key() {
            return key;
        }
        self.parallel_sessions
            .iter()
            .find(|(_, s)| s.worker.is_none())
            .map(|(k, _)| k.clone())
            .unwrap_or_default()
    }

    /// 按 `worker_id`、名称或槽位键查找对应槽位键（覆盖前台与后台并行池）。
    pub(super) fn find_worker_slot_key(&self, target: &str) -> Option<String> {
        let needle = target.trim();
        if needle.is_empty() {
            return None;
        }
        if let Some(w) = &self.active_worker
            && (w.worker_id.eq_ignore_ascii_case(needle)
                || w.name.eq_ignore_ascii_case(needle)
                || w.slot_key.eq_ignore_ascii_case(needle))
        {
            return Some(w.slot_key.clone());
        }
        for (key, slot) in &self.parallel_sessions {
            if let Some(w) = &slot.worker
                && (w.worker_id.eq_ignore_ascii_case(needle)
                    || w.name.eq_ignore_ascii_case(needle)
                    || key.eq_ignore_ascii_case(needle))
            {
                return Some(key.clone());
            }
        }
        None
    }

    pub(super) fn all_worker_slot_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        if let Some(w) = &self.active_worker {
            keys.push(w.slot_key.clone());
        }
        for (key, slot) in &self.parallel_sessions {
            if slot.worker.is_some() {
                keys.push(key.clone());
            }
        }
        keys
    }

    /// 【子代理】【并行计数】返回前后台正在启动、执行或等待首条消息派发的子代理数，空闲会话不占名额。
    pub(super) fn running_workers(&self) -> usize {
        let active = self.active_worker.as_ref().is_some_and(|w| !w.closed)
            && (self.connecting || self.is_generating() || !self.queued_messages.is_empty());
        usize::from(active)
            + self
                .parallel_sessions
                .values()
                .filter(|slot| {
                    slot.worker.as_ref().is_some_and(|w| !w.closed)
                        && (slot.connecting
                            || slot.is_generating()
                            || !slot.queued_messages.is_empty())
                })
                .count()
    }

    pub(super) fn count_alive_workers(&self) -> usize {
        let fg = usize::from(self.active_worker.as_ref().is_some_and(|w| !w.closed));
        let bg = self
            .parallel_sessions
            .values()
            .filter(|s| s.worker.as_ref().is_some_and(|w| !w.closed))
            .count();
        fg + bg
    }

    pub(super) fn collect_worker_summaries(&self, include_last: bool) -> Vec<WorkerSummary> {
        let mut out: Vec<WorkerSummary> = self
            .all_worker_slot_keys()
            .into_iter()
            .filter_map(|k| self.worker_summary_for_key(&k, include_last))
            .collect();
        out.sort_by(|a, b| a.worker_id.cmp(&b.worker_id));
        out
    }

    pub(super) fn worker_summary_for_key(
        &self,
        slot_key: &str,
        include_last: bool,
    ) -> Option<WorkerSummary> {
        if self.active_slot_key().as_deref() == Some(slot_key) {
            let w = self.active_worker.as_ref()?;
            let status = if w.closed {
                "closed"
            } else {
                live_status_code(self.current_session_live_status())
            };
            return Some(build_summary_from_meta(
                w,
                &self.transcript.latest_plan,
                self.active_worktree.as_ref(),
                status,
                self.model_label(),
                self.cwd.clone(),
                self.transcript.session_id.clone(),
                include_last,
            ));
        }
        let slot = self.parallel_sessions.get(slot_key)?;
        let w = slot.worker.as_ref()?;
        let status = if w.closed {
            "closed"
        } else {
            live_status_code(slot.live_status())
        };
        Some(build_summary_from_meta(
            w,
            &slot.transcript.latest_plan,
            slot.worktree.as_ref(),
            status,
            slot.model_label(),
            slot.cwd.clone(),
            (!slot.session_id.is_empty()).then(|| slot.session_id.clone()),
            include_last,
        ))
    }

    /// 构造右侧边栏「Workers」独立分区的实时展示列表（阻塞待审与报错自动置顶）。
    ///
    /// 返回:
    /// - 按 `待审(0) > 报错/超时(1) > 运行中(2) > 未读完成(3) > 空闲(4) > 已关闭(5)` 排序后的列表
    pub fn build_sidebar_workers(&self) -> Vec<SidebarWorkerItem> {
        let mut items: Vec<(u8, String, SidebarWorkerItem)> = Vec::new();
        let mut local_slot_keys: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut local_session_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        if let Some(w) = &self.active_worker {
            local_slot_keys.insert(w.slot_key.clone());
            if let Some(sid) = self
                .transcript
                .session_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                local_session_ids.insert(sid.to_owned());
            }
            let status = if w.closed {
                SessionLiveStatus::Inactive
            } else {
                self.current_session_live_status()
            };
            let has_error = w.last_error.is_some()
                || matches!(
                    w.exit_reason.as_deref(),
                    Some("timeout" | "error" | "rejected" | "disconnected")
                );
            let elapsed_secs = w
                .turn_started_at
                .map(|t| t.elapsed().as_secs())
                .or_else(|| w.last_duration_ms.map(|ms| ms / 1000));
            let key = w.slot_key.clone();
            items.push((
                sidebar_worker_rank(status, w.closed, has_error),
                w.worker_id.clone(),
                SidebarWorkerItem {
                    slot_key: key,
                    name: w.name.clone(),
                    acp_label: w.acp_label.clone(),
                    model_label: self.model_label(),
                    role: w.role.clone(),
                    group: w.group.clone(),
                    is_current: true,
                    closed: w.closed,
                    has_error,
                    elapsed_secs,
                    current_action: w.current_action.clone(),
                    status,
                },
            ));
        }
        for (key, slot) in &self.parallel_sessions {
            let Some(w) = &slot.worker else {
                continue;
            };
            local_slot_keys.insert(key.clone());
            if !slot.session_id.trim().is_empty() {
                local_session_ids.insert(slot.session_id.clone());
            }
            let status = slot.live_status();
            let has_error = w.last_error.is_some()
                || matches!(
                    w.exit_reason.as_deref(),
                    Some("timeout" | "error" | "rejected" | "disconnected")
                );
            let elapsed_secs = w
                .turn_started_at
                .map(|t| t.elapsed().as_secs())
                .or_else(|| w.last_duration_ms.map(|ms| ms / 1000));
            items.push((
                sidebar_worker_rank(status, w.closed, has_error),
                w.worker_id.clone(),
                SidebarWorkerItem {
                    slot_key: key.clone(),
                    name: w.name.clone(),
                    acp_label: w.acp_label.clone(),
                    model_label: slot.model_label(),
                    role: w.role.clone(),
                    group: w.group.clone(),
                    is_current: false,
                    closed: w.closed,
                    has_error,
                    elapsed_secs,
                    current_action: w.current_action.clone(),
                    status,
                },
            ));
        }
        items.extend(self.shared_sidebar_workers(&local_slot_keys, &local_session_ids));
        items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        items.into_iter().map(|(_, _, item)| item).collect()
    }

    /// 按侧栏排序序号（1-based，`Alt+1..9`）一键切换聚焦到对应 Worker。
    ///
    /// 参数:
    /// - `one_based_index`: 1..=9 快捷序号
    ///
    /// 返回:
    /// - 命中并触发切换返回 `true`
    pub(super) fn switch_to_worker_by_hotkey(&mut self, one_based_index: usize) -> bool {
        let Some(idx) = one_based_index.checked_sub(1) else {
            return false;
        };
        let list = self.build_sidebar_workers();
        let Some(target) = list.get(idx) else {
            return false;
        };
        self.switch_or_load_session(target.slot_key.clone());
        true
    }

    /// 返回前台若正在查看 Worker 时的顶部提示元信息 `(name, acp_label, parent_short_id, closed)`。
    pub fn active_worker_header_info(&self) -> Option<(String, String, String, bool)> {
        let w = self.active_worker.as_ref()?;
        let parent_short = if let Some(pwid) = self.slot_worker_id(&w.parent_session_id) {
            pwid
        } else if let Some(pwid) = parse_worker_slot_key(&w.parent_session_id) {
            pwid.to_string()
        } else if w.parent_session_id.is_empty() {
            "-".into()
        } else {
            format!("#{}", short_id(&w.parent_session_id))
        };
        Some((w.name.clone(), w.acp_label.clone(), parent_short, w.closed))
    }
}

struct FinishedTurnSnapshot {
    worker_id: String,
    name: String,
    parent_key: String,
    acp_label: String,
    model_label: String,
    role: Option<String>,
    group: Option<String>,
    worktree_branch: Option<String>,
    oneshot: bool,
    turn: usize,
    duration_ms: Option<u64>,
    tool_calls_count: usize,
    changed_files: Vec<String>,
    diff_stat: Option<String>,
    reply_text: Option<String>,
    recent_user_messages: Vec<String>,
}

fn finalize_worker_meta(
    w: &mut super::session_slot::WorkerMeta,
    worktree: Option<&WorktreeHandle>,
    reply_text: Option<String>,
    model_label: String,
    exit_reason: &str,
    error_msg: Option<&str>,
) -> FinishedTurnSnapshot {
    w.turns_completed = w.turns_completed.saturating_add(1);
    let duration_ms = w
        .turn_started_at
        .take()
        .map(|t| t.elapsed().as_millis() as u64);
    w.last_duration_ms = duration_ms;
    w.waiting_approval_since = None;
    w.approval_alerted = false;
    w.current_action = None;
    w.exit_reason = Some(exit_reason.to_string());
    if let Some(err) = error_msg {
        w.last_error = Some(err.to_string());
    } else {
        w.last_error = None;
        if let Some(t) = &reply_text {
            w.last_reply = Some(t.clone());
        }
    }
    if let Some(wt) = worktree {
        let diff = collect_git_diff_summary(wt);
        w.changed_files = diff.changed_files;
        w.diff_stat = diff.diff_stat;
    }
    let recent_user_messages = std::mem::take(&mut w.recent_human_messages);
    FinishedTurnSnapshot {
        worker_id: w.worker_id.clone(),
        name: w.name.clone(),
        parent_key: w.parent_session_id.clone(),
        acp_label: w.acp_label.clone(),
        model_label,
        role: w.role.clone(),
        group: w.group.clone(),
        worktree_branch: worktree.map(|h| h.branch.clone()),
        oneshot: w.oneshot,
        turn: w.turns_completed,
        duration_ms,
        tool_calls_count: w.tool_calls_count,
        changed_files: w.changed_files.clone(),
        diff_stat: w.diff_stat.clone(),
        reply_text,
        recent_user_messages,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_summary_from_meta(
    w: &super::session_slot::WorkerMeta,
    plan: &[crate::acp::PlanItem],
    worktree: Option<&WorktreeHandle>,
    status: &str,
    model: String,
    cwd: String,
    session_id: Option<String>,
    include_last: bool,
) -> WorkerSummary {
    let duration_ms = w
        .turn_started_at
        .map(|t| t.elapsed().as_millis() as u64)
        .or(w.last_duration_ms);
    WorkerSummary {
        worker_id: w.worker_id.clone(),
        name: w.name.clone(),
        status: status.into(),
        acp: w.acp_label.clone(),
        acp_cmd: w.acp_cmd.clone(),
        model,
        cwd,
        parent_session_id: w.parent_session_id.clone(),
        session_id,
        permission: w.permission_policy,
        oneshot: w.oneshot,
        depth: w.depth,
        turns_completed: w.turns_completed,
        progress: crate::kernel::personal::coordinator::plan_progress(plan),
        role: w.role.clone(),
        group: w.group.clone(),
        scope: w.scope.clone(),
        worktree_branch: worktree.map(|h| h.branch.clone()),
        worktree_path: worktree.map(|h| h.worktree_path.to_string_lossy().into_owned()),
        timeout_secs: w.timeout_secs,
        duration_ms,
        tool_calls_count: w.tool_calls_count,
        changed_files: w.changed_files.clone(),
        diff_stat: w.diff_stat.clone(),
        exit_reason: w.exit_reason.clone(),
        artifact_path: w.last_artifact_path.clone(),
        last_reply: include_last.then(|| w.last_reply.clone()).flatten(),
        last_error: w.last_error.clone(),
    }
}

/// 计算侧栏 Worker 排序权重：待审(0) > 报错/超时(1) > 运行中(2) > 未读完成(3) > 空闲(4) > 已关闭(5)。
pub(super) const fn sidebar_worker_rank(
    status: SessionLiveStatus,
    closed: bool,
    has_error: bool,
) -> u8 {
    if matches!(status, SessionLiveStatus::WaitingInput) {
        return 0;
    }
    if has_error && !closed {
        return 1;
    }
    if closed {
        return if has_error { 4 } else { 5 };
    }
    match status {
        SessionLiveStatus::WaitingInput => 0,
        SessionLiveStatus::Running => 2,
        SessionLiveStatus::ActiveIdle { unread_done: true } => 3,
        SessionLiveStatus::ActiveIdle { unread_done: false } => 4,
        SessionLiveStatus::Inactive => 5,
    }
}

const fn live_status_code(status: SessionLiveStatus) -> &'static str {
    match status {
        SessionLiveStatus::WaitingInput => "waiting_input",
        SessionLiveStatus::Running => "running",
        SessionLiveStatus::ActiveIdle { .. } => "idle",
        SessionLiveStatus::Inactive => "closed",
    }
}
