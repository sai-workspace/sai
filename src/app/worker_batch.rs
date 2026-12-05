//! 【Worker 编排】【Fan-in 屏障、合批去重与超时治理】提供 `worker wait` 聚合等待、
//! 分组/短窗口合批唤醒（防多轮唤醒风暴）、已读去重标记（`consumed_turn`）、
//! 单轮硬超时熔断与审批阻塞超时告警。

use std::time::{Duration, Instant};

use tokio::sync::oneshot;

use crate::acp::AcpCommand;
use crate::worker::artifacts::{WorkerTimelineEvent, append_timeline_event};
use crate::worker::{WorkerRpcResponse, WorkerSummary};

use super::App;
use super::acp_pool::{
    BarrierWaiter, CallbackBatchKey, PendingCallbackBatch, PendingCallbackEntry,
};

/// 未分组并行 Worker 完成时的短窗口合批去抖时长（毫秒）。
const UNGROUPED_DEBOUNCE_MS: u64 = 1200;
/// Worker 阻塞在权限审批或提问表单超过该秒数时触发一次主动告警提示。
const APPROVAL_ALERT_THRESHOLD_SECS: u64 = 30;

impl App {
    /// 【Worker 编排】【处理 Fan-in 屏障等待】解析目标列表或分组，全部完成时立即返回，否则挂起等待。
    ///
    /// 参数:
    /// - `targets`: 显式指定的 Worker ID 或名称列表
    /// - `group`: 可选批次分组名称
    /// - `timeout_secs`: 可选屏障等待超时秒数
    /// - `reply`: 阻塞请求的 `oneshot` 回复通道
    pub(super) fn handle_worker_wait(
        &mut self,
        targets: Vec<String>,
        group: Option<String>,
        timeout_secs: Option<u64>,
        reply: oneshot::Sender<WorkerRpcResponse>,
    ) {
        let mut target_ids: Vec<String> = Vec::new();
        // 1. 解析显式目标列表
        for t in targets {
            let Some(slot_key) = self.find_worker_slot_key(&t) else {
                let _ = reply.send(WorkerRpcResponse::Err {
                    message: format!("未找到 Worker: {t}"),
                });
                return;
            };
            if let Some(wid) = self.slot_worker_id(&slot_key)
                && !target_ids.iter().any(|x| x == &wid)
            {
                target_ids.push(wid);
            }
        }
        // 2. 按分组补充同组全部 Worker
        let clean_group = group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if let Some(g) = clean_group.as_deref() {
            for wid in self.worker_ids_in_group(g) {
                if !target_ids.iter().any(|x| x == &wid) {
                    target_ids.push(wid);
                }
            }
        }
        if target_ids.is_empty() {
            let msg = match clean_group {
                Some(g) => format!("未找到属于分组 `{g}` 的 Worker"),
                None => "未找到可等待的目标 Worker".into(),
            };
            let _ = reply.send(WorkerRpcResponse::Err { message: msg });
            return;
        }

        // 3. 若全部目标已处于完成/空闲/关闭态，立即标记已消费并汇总返回
        if target_ids.iter().all(|wid| self.is_worker_settled(wid)) {
            let resp = self.build_barrier_response(&target_ids, clean_group.as_deref(), false);
            let _ = reply.send(resp);
            return;
        }

        // 4. 挂起屏障等待，待所有目标完成或到达超时截止时间时统一唤醒
        let deadline = timeout_secs.map(|s| Instant::now() + Duration::from_secs(s));
        self.workers.barrier_waiters.push(BarrierWaiter {
            target_ids,
            group: clean_group,
            deadline,
            reply,
        });
    }

    /// 检查所有挂起的 Fan-in 屏障等待者，唤醒已完成或已超时的屏障。
    ///
    /// 返回:
    /// - 若至少唤醒了一个屏障则返回 `true`
    pub(super) fn check_barrier_waiters(&mut self) -> bool {
        if self.workers.barrier_waiters.is_empty() {
            return false;
        }
        let now = Instant::now();
        let mut remaining = Vec::with_capacity(self.workers.barrier_waiters.len());
        let mut resolved_any = false;
        let waiters = std::mem::take(&mut self.workers.barrier_waiters);
        for waiter in waiters {
            let all_settled = waiter
                .target_ids
                .iter()
                .all(|wid| self.is_worker_settled(wid));
            let timed_out = waiter.deadline.is_some_and(|d| now >= d);
            if all_settled || timed_out {
                let resp = self.build_barrier_response(
                    &waiter.target_ids,
                    waiter.group.as_deref(),
                    timed_out && !all_settled,
                );
                let _ = waiter.reply.send(resp);
                resolved_any = true;
            } else {
                remaining.push(waiter);
            }
        }
        self.workers.barrier_waiters = remaining;
        resolved_any
    }

    /// 构造 Fan-in 屏障聚合响应，并将已完成的 Worker 轮次标记为已消费，抑制重复异步回调。
    fn build_barrier_response(
        &mut self,
        target_ids: &[String],
        group: Option<&str>,
        timed_out: bool,
    ) -> WorkerRpcResponse {
        let mut summaries: Vec<WorkerSummary> = Vec::with_capacity(target_ids.len());
        let mut settled_count = 0usize;
        let mut missing_count = 0usize;
        for wid in target_ids {
            if let Some(key) = self.find_worker_slot_key(wid) {
                if self.is_worker_settled(wid) {
                    settled_count += 1;
                    self.mark_worker_turn_consumed(&key);
                }
                if let Some(s) = self.worker_summary_for_key(&key, true) {
                    summaries.push(s);
                }
            } else {
                settled_count += 1;
                missing_count += 1;
            }
        }
        let group_note = group
            .map(|g| format!("（分组 {g}）"))
            .unwrap_or_default();
        let detached_note = if missing_count > 0 {
            format!("（其中 {missing_count} 个已脱离或关闭）")
        } else {
            String::new()
        };
        let message = if timed_out {
            format!(
                "等待超时{group_note}：已完成 {settled_count}/{} 个 Worker{detached_note}",
                target_ids.len()
            )
        } else {
            format!(
                "全部 {} 个 Worker 已完成{group_note}{detached_note}",
                summaries.len()
            )
        };
        WorkerRpcResponse::Ok {
            message,
            worker: None,
            workers: summaries,
            reply: None,
            capabilities: None,
        }
    }

    /// 标记指定 Worker 的当前已完成轮次已被消费（如 `--wait`、`worker wait` 或 `status --last`），
    /// 并移除合批缓冲区中对应的未投递回执，避免重复唤醒父会话。
    ///
    /// 参数:
    /// - `slot_key`: Worker 槽位键（`worker:<id>`）
    pub(super) fn mark_worker_turn_consumed(&mut self, slot_key: &str) {
        let mut consumed_wid: Option<(String, usize)> = None;
        if self.active_slot_key().as_deref() == Some(slot_key) {
            if let Some(w) = &mut self.active_worker {
                w.consumed_turn = w.consumed_turn.max(w.turns_completed);
                consumed_wid = Some((w.worker_id.clone(), w.consumed_turn));
            }
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key)
            && let Some(w) = &mut slot.worker
        {
            w.consumed_turn = w.consumed_turn.max(w.turns_completed);
            consumed_wid = Some((w.worker_id.clone(), w.consumed_turn));
        }

        if let Some((wid, turn)) = consumed_wid {
            self.workers.pending_batches.retain(|_, batch| {
                batch
                    .entries
                    .retain(|e| !(e.worker_id == wid && e.turn <= turn));
                !batch.entries.is_empty()
            });
        }
    }

    /// 判断是否存在挂起的 Fan-in 屏障正在等待指定 `worker_id`。
    pub(super) fn has_barrier_waiting_for(&self, worker_id: &str) -> bool {
        self.workers
            .barrier_waiters
            .iter()
            .any(|b| b.target_ids.iter().any(|id| id == worker_id))
    }

    /// 【Worker 编排】【入队或立即投递异步回执】实现分组 Fan-in 合批、未分组短窗口去抖与已读去重。
    ///
    /// 参数:
    /// - `parent_key`: 创建者会话键
    /// - `group`: 可选批次分组名
    /// - `entry`: 本轮完成的回执条目
    pub(super) fn enqueue_or_deliver_async_callback(
        &mut self,
        parent_key: &str,
        group: Option<String>,
        entry: PendingCallbackEntry,
    ) {
        if parent_key.is_empty() {
            return;
        }
        // 1. 若已有屏障等待者或该轮次已被消费，不推送重复异步回调
        if self.has_barrier_waiting_for(&entry.worker_id)
            || self.is_worker_turn_consumed(&entry.worker_id, entry.turn)
        {
            return;
        }

        let key = CallbackBatchKey {
            parent_session_id: parent_key.to_string(),
            group: group.clone(),
        };

        // 2. 分组模式：蓄积到同组批次，待组内全部未完成 Worker 结束后一次性合并投递
        if let Some(g) = group.as_deref() {
            let batch = self
                .workers
                .pending_batches
                .entry(key.clone())
                .or_insert_with(|| PendingCallbackBatch {
                    entries: Vec::new(),
                    flush_at: Instant::now() + Duration::from_secs(3600),
                });
            batch.entries.retain(|e| e.worker_id != entry.worker_id);
            batch.entries.push(entry);

            let still_running = self.has_other_running_workers_in_group(parent_key, g);
            if !still_running {
                self.flush_callback_batch(&key);
            }
            return;
        }

        // 3. 未分组模式：若无其他并行兄弟且无已有合批缓冲，零延迟直接单条投递；否则进入短窗口合批
        let has_peers = self.has_other_running_ungrouped_workers(parent_key, &entry.worker_id);
        let has_existing_batch = self.workers.pending_batches.contains_key(&key);
        if !has_peers && !has_existing_batch {
            let wid = entry.worker_id.clone();
            let name = entry.name.clone();
            let envelope = format_callback_envelope(&[entry], None);
            if let Some(slot_key) = self.find_worker_slot_key(&wid) {
                self.mark_worker_turn_consumed(&slot_key);
            }
            if self.deliver_reply_to_parent(parent_key, envelope) {
                self.toast(format!("Worker [{name}] 已完成并回复创建者"), false);
            }
            return;
        }

        let batch = self
            .workers
            .pending_batches
            .entry(key.clone())
            .or_insert_with(|| PendingCallbackBatch {
                entries: Vec::new(),
                flush_at: Instant::now() + Duration::from_millis(UNGROUPED_DEBOUNCE_MS),
            });
        batch.entries.retain(|e| e.worker_id != entry.worker_id);
        batch.entries.push(entry);
        batch.flush_at = Instant::now() + Duration::from_millis(UNGROUPED_DEBOUNCE_MS);

        if !has_peers {
            self.flush_callback_batch(&key);
        }
    }

    /// 冲刷指定批次的合批回调：剔除已被消费的条目后合并为单条消息投递给父会话。
    pub(super) fn flush_callback_batch(&mut self, key: &CallbackBatchKey) -> bool {
        let Some(mut batch) = self.workers.pending_batches.remove(key) else {
            return false;
        };
        batch
            .entries
            .retain(|e| !self.is_worker_turn_consumed(&e.worker_id, e.turn));
        if batch.entries.is_empty() {
            return false;
        }
        for e in &batch.entries {
            if let Some(slot_key) = self.find_worker_slot_key(&e.worker_id) {
                self.mark_worker_turn_consumed(&slot_key);
            }
        }
        let count = batch.entries.len();
        let envelope = format_callback_envelope(&batch.entries, key.group.as_deref());
        let delivered = self.deliver_reply_to_parent(&key.parent_session_id, envelope);
        if delivered {
            let notice = if count == 1 {
                format!("Worker [{}] 已完成并回复创建者", batch.entries[0].name)
            } else if let Some(g) = &key.group {
                format!("分组 [{g}] 的 {count} 个 Worker 已汇总回复创建者")
            } else {
                format!("{count} 个并行 Worker 已合并回复创建者")
            };
            self.toast(notice, false);
        }
        delivered
    }

    /// 【Worker 编排】【推进定时治理】执行单轮硬超时熔断、审批阻塞超时告警、屏障超时与合批冲刷。
    ///
    /// 返回:
    /// - 若有状态变化（需要刷新画面）则返回 `true`
    pub(super) fn tick_worker_timers(&mut self) -> bool {
        let mut changed = false;
        let now = Instant::now();

        // 1. 扫描所有运行中 Worker 的硬超时与审批阻塞超时
        let mut timed_out_keys: Vec<(String, u64)> = Vec::new();
        let mut approval_alerts: Vec<(String, String, String)> = Vec::new();

        for key in self.all_worker_slot_keys() {
            let is_fg = self.active_slot_key().as_deref() == Some(key.as_str());
            let (
                is_running,
                has_pending_approval,
                timeout_secs,
                started_at,
                wait_since,
                alerted,
                name,
                wid,
                parent,
            ) = if is_fg {
                let Some(w) = &self.active_worker else {
                    continue;
                };
                (
                    !w.closed && (self.is_generating() || self.connecting),
                    self.permission.is_some() || self.elicitation.is_some(),
                    w.timeout_secs,
                    w.turn_started_at,
                    w.waiting_approval_since,
                    w.approval_alerted,
                    w.name.clone(),
                    w.worker_id.clone(),
                    w.parent_session_id.clone(),
                )
            } else if let Some(slot) = self.parallel_sessions.get(&key)
                && let Some(w) = &slot.worker
            {
                (
                    !w.closed && (slot.is_generating() || slot.connecting),
                    slot.permission.is_some() || slot.elicitation.is_some(),
                    w.timeout_secs,
                    w.turn_started_at,
                    w.waiting_approval_since,
                    w.approval_alerted,
                    w.name.clone(),
                    w.worker_id.clone(),
                    w.parent_session_id.clone(),
                )
            } else {
                continue;
            };

            if is_running
                && let Some(limit) = timeout_secs
                && let Some(start) = started_at
                && now.duration_since(start) >= Duration::from_secs(limit)
            {
                timed_out_keys.push((key.clone(), limit));
            }

            if has_pending_approval
                && !alerted
                && let Some(since) = wait_since
                && now.duration_since(since) >= Duration::from_secs(APPROVAL_ALERT_THRESHOLD_SECS)
            {
                approval_alerts.push((key, wid, format!("{name}|{parent}")));
            } else if !has_pending_approval && wait_since.is_some() {
                if is_fg {
                    if let Some(w) = &mut self.active_worker {
                        w.waiting_approval_since = None;
                        w.approval_alerted = false;
                    }
                } else if let Some(slot) = self.parallel_sessions.get_mut(&key)
                    && let Some(w) = &mut slot.worker
                {
                    w.waiting_approval_since = None;
                    w.approval_alerted = false;
                }
            }
        }

        // 2. 触发硬超时熔断：发送 Cancel 并走统一 Turn 结束链路（标记 exit_reason=timeout）
        for (slot_key, limit) in timed_out_keys {
            self.trigger_worker_timeout(&slot_key, limit);
            changed = true;
        }

        // 3. 触发审批阻塞超时告警（每个审批仅提示一次，避免刷屏）
        for (slot_key, wid, meta) in approval_alerts {
            let mut parts = meta.splitn(2, '|');
            let name = parts.next().unwrap_or(&wid).to_string();
            let parent = parts.next().unwrap_or("").to_string();
            if self.active_slot_key().as_deref() == Some(slot_key.as_str()) {
                if let Some(w) = &mut self.active_worker {
                    w.approval_alerted = true;
                }
            } else if let Some(slot) = self.parallel_sessions.get_mut(&slot_key)
                && let Some(w) = &mut slot.worker
            {
                w.approval_alerted = true;
            }
            self.toast(
                format!(
                    "Worker [{name}] 等待审批已超过 {APPROVAL_ALERT_THRESHOLD_SECS}s，按 Alt+1..9 或点击右侧栏处理"
                ),
                true,
            );
            append_timeline_event(
                &self.workers.runs_root,
                &WorkerTimelineEvent {
                    ts: chrono::Utc::now().to_rfc3339(),
                    run_id: self.workers.run_id.clone(),
                    event: "approval_blocked_alert".into(),
                    worker_id: wid,
                    name,
                    parent_session_id: parent,
                    group: None,
                    role: None,
                    duration_ms: Some(APPROVAL_ALERT_THRESHOLD_SECS * 1000),
                    exit_reason: None,
                    detail: Some("waiting_approval_timeout_alert".into()),
                },
            );
            changed = true;
        }

        // 4. 检查到期的 Fan-in 屏障等待者
        changed |= self.check_barrier_waiters();

        // 5. 冲刷已到达去抖截止时间（或组内全部完成）的合批回调
        let due_keys: Vec<CallbackBatchKey> = self
            .workers
            .pending_batches
            .iter()
            .filter(|(k, batch)| {
                now >= batch.flush_at
                    || k.group
                        .as_deref()
                        .is_some_and(|g| !self.has_other_running_workers_in_group(&k.parent_session_id, g))
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in due_keys {
            changed |= self.flush_callback_batch(&key);
        }

        changed
    }

    /// 计算下一次 Worker 定时事件（硬超时、阻塞告警、屏障超时、合批去抖）的最近等待时长。
    ///
    /// 返回:
    /// - 存在挂起定时器时返回 `Some(Duration)`
    pub(super) fn next_worker_timer_delay(&self) -> Option<Duration> {
        let now = Instant::now();
        let mut min_delay: Option<Duration> = None;
        let mut consider = |d: Duration| {
            min_delay = Some(match min_delay {
                Some(cur) => cur.min(d),
                None => d,
            });
        };

        for batch in self.workers.pending_batches.values() {
            consider(batch.flush_at.saturating_duration_since(now));
        }
        for waiter in &self.workers.barrier_waiters {
            if let Some(deadline) = waiter.deadline {
                consider(deadline.saturating_duration_since(now));
            }
        }
        for key in self.all_worker_slot_keys() {
            let is_fg = self.active_slot_key().as_deref() == Some(key.as_str());
            let (is_running, timeout_secs, started_at, wait_since, alerted) = if is_fg {
                let Some(w) = &self.active_worker else {
                    continue;
                };
                (
                    !w.closed && (self.is_generating() || self.connecting),
                    w.timeout_secs,
                    w.turn_started_at,
                    w.waiting_approval_since,
                    w.approval_alerted,
                )
            } else if let Some(slot) = self.parallel_sessions.get(&key)
                && let Some(w) = &slot.worker
            {
                (
                    !w.closed && (slot.is_generating() || slot.connecting),
                    w.timeout_secs,
                    w.turn_started_at,
                    w.waiting_approval_since,
                    w.approval_alerted,
                )
            } else {
                continue;
            };
            if is_running
                && let Some(limit) = timeout_secs
                && let Some(start) = started_at
            {
                let rem = Duration::from_secs(limit).saturating_sub(now.duration_since(start));
                consider(rem);
            }
            if !alerted && let Some(since) = wait_since {
                let rem = Duration::from_secs(APPROVAL_ALERT_THRESHOLD_SECS)
                    .saturating_sub(now.duration_since(since));
                consider(rem);
            }
        }
        min_delay
    }

    fn trigger_worker_timeout(&mut self, slot_key: &str, limit_secs: u64) {
        let is_fg = self.active_slot_key().as_deref() == Some(slot_key);
        let msg = format!("执行超时（超过 {limit_secs}s 硬超时限制，已自动中断）");
        if is_fg {
            self.cancel_turn();
            self.busy = false;
            self.connecting = false;
            self.in_flight_prompts.clear();
            self.queued_messages.clear();
            self.permission = None;
            self.elicitation = None;
            if let Some(w) = &mut self.active_worker {
                w.waiting_approval_since = None;
                w.approval_alerted = false;
            }
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
            let backend_id = slot.backend_id;
            let sid = slot.session_id.clone();
            slot.busy = false;
            slot.connecting = false;
            slot.in_flight_prompts.clear();
            slot.queued_messages.clear();
            slot.permission = None;
            slot.elicitation = None;
            if let Some(w) = &mut slot.worker {
                w.waiting_approval_since = None;
                w.approval_alerted = false;
            }
            if !sid.is_empty()
                && let Some(client) = self.client_for_backend(backend_id)
            {
                client.send(AcpCommand::Cancel { session_id: sid });
            }
        }
        self.on_worker_turn_finished(slot_key, "timeout", Some(&msg));
    }

    fn worker_ids_in_group(&self, group: &str) -> Vec<String> {
        let mut ids = Vec::new();
        if let Some(w) = &self.active_worker
            && w.group.as_deref().is_some_and(|g| g.eq_ignore_ascii_case(group))
        {
            ids.push(w.worker_id.clone());
        }
        for slot in self.parallel_sessions.values() {
            if let Some(w) = &slot.worker
                && w.group.as_deref().is_some_and(|g| g.eq_ignore_ascii_case(group))
            {
                ids.push(w.worker_id.clone());
            }
        }
        ids.sort();
        ids
    }

    /// 判断某个 Worker 是否已处于非运行稳态（已关闭、已脱离、或无连接/无生成/无排队任务）。
    pub(super) fn is_worker_settled(&self, worker_id: &str) -> bool {
        let Some(key) = self.find_worker_slot_key(worker_id) else {
            return true;
        };
        if self.active_slot_key().as_deref() == Some(key.as_str()) {
            let Some(w) = &self.active_worker else {
                return true;
            };
            if w.closed {
                return true;
            }
            return !self.is_generating()
                && !self.connecting
                && self.queued_messages.is_empty()
                && w.pending_config_acks == 0;
        }
        let Some(slot) = self.parallel_sessions.get(&key) else {
            return true;
        };
        let Some(w) = &slot.worker else {
            return true;
        };
        if w.closed {
            return true;
        }
        !slot.is_generating()
            && !slot.connecting
            && slot.queued_messages.is_empty()
            && w.pending_config_acks == 0
    }

    fn is_worker_turn_consumed(&self, worker_id: &str, turn: usize) -> bool {
        let Some(key) = self.find_worker_slot_key(worker_id) else {
            return true;
        };
        if self.active_slot_key().as_deref() == Some(key.as_str()) {
            return self
                .active_worker
                .as_ref()
                .is_some_and(|w| w.consumed_turn >= turn);
        }
        self.parallel_sessions
            .get(&key)
            .and_then(|s| s.worker.as_ref())
            .is_some_and(|w| w.consumed_turn >= turn)
    }

    fn has_other_running_workers_in_group(&self, parent_key: &str, group: &str) -> bool {
        for key in self.all_worker_slot_keys() {
            let Some(wid) = self.slot_worker_id(&key) else {
                continue;
            };
            let matches_group = if self.active_slot_key().as_deref() == Some(key.as_str()) {
                self.active_worker.as_ref().is_some_and(|w| {
                    w.parent_session_id == parent_key
                        && w.group
                            .as_deref()
                            .is_some_and(|g| g.eq_ignore_ascii_case(group))
                })
            } else {
                self.parallel_sessions
                    .get(&key)
                    .and_then(|s| s.worker.as_ref())
                    .is_some_and(|w| {
                        w.parent_session_id == parent_key
                            && w.group
                                .as_deref()
                                .is_some_and(|g| g.eq_ignore_ascii_case(group))
                    })
            };
            if matches_group && !self.is_worker_settled(&wid) {
                return true;
            }
        }
        false
    }

    fn has_other_running_ungrouped_workers(&self, parent_key: &str, exclude_wid: &str) -> bool {
        for key in self.all_worker_slot_keys() {
            let Some(wid) = self.slot_worker_id(&key) else {
                continue;
            };
            if wid == exclude_wid {
                continue;
            }
            let matches_parent = if self.active_slot_key().as_deref() == Some(key.as_str()) {
                self.active_worker
                    .as_ref()
                    .is_some_and(|w| w.parent_session_id == parent_key && w.group.is_none())
            } else {
                self.parallel_sessions
                    .get(&key)
                    .and_then(|s| s.worker.as_ref())
                    .is_some_and(|w| w.parent_session_id == parent_key && w.group.is_none())
            };
            if matches_parent && !self.is_worker_settled(&wid) {
                return true;
            }
        }
        false
    }
}

/// 将单条或多条 Worker 回执格式化为送达父会话的统一信封文本。
fn format_callback_envelope(entries: &[PendingCallbackEntry], group: Option<&str>) -> String {
    if entries.len() == 1 {
        let e = &entries[0];
        let mut header = format!(
            "[Worker 回复] name={} id={} acp={} model={} status={}",
            e.name, e.worker_id, e.acp_label, e.model_label, e.status_word
        );
        if let Some(ms) = e.duration_ms {
            header.push_str(&format!(" duration={ms}ms"));
        }
        if !e.changed_files.is_empty() {
            header.push_str(&format!(" changed={}", e.changed_files.join(",")));
        }
        if let Some(art) = &e.artifact_path {
            header.push_str(&format!(" artifact={art}"));
        }
        return format!("{header}\n{}", e.body);
    }

    let group_tag = group
        .map(|g| format!(" group={g}"))
        .unwrap_or_default();
    let mut out = format!("[Worker 汇总] count={}{group_tag}", entries.len());
    for e in entries {
        out.push_str(&format!(
            "\n\n--- {} ({}) [acp={} model={} status={}",
            e.name, e.worker_id, e.acp_label, e.model_label, e.status_word
        ));
        if let Some(ms) = e.duration_ms {
            out.push_str(&format!(" duration={ms}ms"));
        }
        if !e.changed_files.is_empty() {
            out.push_str(&format!(" changed={}", e.changed_files.join(",")));
        }
        if let Some(art) = &e.artifact_path {
            out.push_str(&format!(" artifact={art}"));
        }
        out.push_str("] ---\n");
        out.push_str(&e.body);
    }
    out
}
