//! 【Personal Agent】【统一 Worker 与活跃会话互转桥接】将 `sai-core` 的无头 `WorkerRuntime`
//! 与 `sai-server` 的 `SessionHub` 合二为一：
//! 1. 支持 Bot 异步派发异构 Worker（`builtin`/`codex`/`claude`/`agy` + Worktree）；
//! 2. 支持 `sessions` 发现 `SessionHub` 中所有活跃普通会话/桌面会话；
//! 3. 支持 `attach` 将活跃普通会话原地纳管为指定父 Bot 的受控 Worker 并监听完工回报；
//! 4. 支持 `detach` 将已纳管会话恢复自由或将派生 Worker 零拷贝移交 `SessionHub` 为独立可交互会话。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::transcript::Transcript;
use sai_core::worker::bridge::{WorkerBridgeFuture, WorkerHostBridge};
use sai_core::worker::runtime::{
    WorkerDetailSnapshot, WorkerRuntimeConfig, WorkerRuntimeEvent, WorkerRuntimeHandle,
    build_worker_recent_lines,
};
use sai_core::worker::{
    LiveSessionBrief, WorkerRpcRequest, WorkerRpcResponse, WorkerSummary,
};
use tokio::sync::broadcast;

use crate::hub::SessionHub;
use crate::protocol::stream::ClientSessionCommand;

use super::adopted_session_bridge::{AdoptedSession, HubSessionBridgeAdapter, merge_wait_responses};

/// 统一 `WorkerRuntime + SessionHub` 协调桥接器（作为 `WorkerHostBridge` 注入每个常驻 `BotActor`）。
#[derive(Clone)]
pub struct UnifiedWorkerBridge {
    hub: Arc<SessionHub>,
    runtime: WorkerRuntimeHandle,
    adopted: Arc<Mutex<HashMap<String, AdoptedSession>>>,
    /// 记录已完成一次性 `<worker-protocol>` 注入的 `(session_id, bot_id)` 集合，防止重复注入
    protocol_injected_keys: Arc<Mutex<HashSet<(String, String)>>>,
    events_tx: broadcast::Sender<WorkerRuntimeEvent>,
    /// 单调递增快照版本号（供 GUI 增量轮询实现无变化零序列化）
    snapshot_version: Arc<AtomicU64>,
}

impl UnifiedWorkerBridge {
    /// 启动统一 `WorkerRuntime` 并将其与 `SessionHub` 双向绑定。
    ///
    /// 参数:
    /// - `hub`: 网关唯一 `SessionHub`
    /// - `launch`: 派生内置内核 Worker 时继承的基础启动配置（不含 Bot 的 `selfDeny`）
    ///
    /// 返回:
    /// - 可跨线程克隆的 [`UnifiedWorkerBridge`]
    pub fn new(hub: Arc<SessionHub>, launch: BuiltinLaunchConfig) -> Self {
        let adopted = Arc::new(Mutex::new(HashMap::new()));
        let protocol_injected_keys = Arc::new(Mutex::new(HashSet::new()));
        let next_adopted_seq = Arc::new(AtomicU64::new(1));
        let snapshot_version = Arc::new(AtomicU64::new(1));
        let (events_tx, _) = broadcast::channel::<WorkerRuntimeEvent>(256);

        let session_bridge = Arc::new(HubSessionBridgeAdapter {
            hub: Arc::clone(&hub),
            adopted: Arc::clone(&adopted),
            protocol_injected_keys: Arc::clone(&protocol_injected_keys),
            next_adopted_seq: Arc::clone(&next_adopted_seq),
            events_tx: events_tx.clone(),
            snapshot_version: Arc::clone(&snapshot_version),
        });

        let ev_tx_cb = events_tx.clone();
        let ver_cb = Arc::clone(&snapshot_version);
        let runtime = WorkerRuntimeHandle::spawn(WorkerRuntimeConfig {
            launch,
            on_event: Some(Arc::new(move |ev| {
                ver_cb.fetch_add(1, Ordering::AcqRel);
                let _ = ev_tx_cb.send(ev);
            })),
            session_bridge: Some(session_bridge),
            ..Default::default()
        });

        Self {
            hub,
            runtime,
            adopted,
            protocol_injected_keys,
            events_tx,
            snapshot_version,
        }
    }

    /// 返回当前 Worker 快照单调版本号（用于客户端 `?since_version=` 增量同步）。
    pub fn snapshot_version(&self) -> u64 {
        self.snapshot_version.load(Ordering::Acquire)
    }

    /// 递增快照版本号以通知前端拉取最新 Worker 状态与对话流。
    pub(super) fn bump_snapshot_version(&self) {
        self.snapshot_version.fetch_add(1, Ordering::AcqRel);
    }

    /// 订阅所有托管 Worker（含已纳管活跃会话）的实时状态、审批与完工事件流。
    pub fn subscribe_events(&self) -> broadcast::Receiver<WorkerRuntimeEvent> {
        self.events_tx.subscribe()
    }

    /// 返回底层 `WorkerRuntimeHandle`（用于回答权限审批与优雅停机）。
    pub fn runtime(&self) -> &WorkerRuntimeHandle {
        &self.runtime
    }

    /// 列出全部 Worker（合并 `WorkerRuntime` 派生 Worker 与已纳管普通会话）摘要。
    ///
    /// 参数:
    /// - `parent_filter`: 可选按父会话键过滤（如 `Some("bot:dev-lead")`）
    ///
    /// 返回:
    /// - 过滤后的 [`WorkerSummary`] 列表
    pub fn list_worker_summaries(&self, parent_filter: Option<&str>) -> Vec<WorkerSummary> {
        let mut out: Vec<WorkerSummary> = self
            .runtime
            .snapshots()
            .into_iter()
            .map(|s| s.summary)
            .filter(|w| {
                parent_filter.is_none_or(|p| w.parent_session_id.eq_ignore_ascii_case(p))
            })
            .collect();

        let adopted = self.adopted.lock().expect("adopted 锁中毒");
        for a in adopted.values() {
            if parent_filter.is_none_or(|p| a.parent_session_id.eq_ignore_ascii_case(p)) {
                out.push(self.adopted_to_summary(a));
            }
        }
        out
    }

    /// 返回当前全部托管 Worker 的详细快照（供控制面 API 与 Winc / TUI 展示）。
    pub fn snapshots(&self) -> Vec<WorkerDetailSnapshot> {
        self.detail_snapshots(None)
    }

    /// 导出按父会话过滤的完整托管 Worker 详情快照（合并 `WorkerRuntime` 派生 Worker 与已纳管活跃会话的实时 `Transcript`）。
    ///
    /// 参数:
    /// - `parent_filter`: 可选父会话键过滤（如 `Some("bot_sai-bot-01")`）
    ///
    /// 返回:
    /// - 包含完整对话流与挂起审批的 [`WorkerDetailSnapshot`] 列表
    pub fn detail_snapshots(&self, parent_filter: Option<&str>) -> Vec<WorkerDetailSnapshot> {
        let mut out: Vec<WorkerDetailSnapshot> = self
            .runtime
            .snapshots()
            .into_iter()
            .filter(|s| {
                parent_filter.is_none_or(|p| s.summary.parent_session_id.eq_ignore_ascii_case(p))
            })
            .collect();

        let adopted_items: Vec<AdoptedSession> = {
            let guard = self.adopted.lock().expect("adopted 锁中毒");
            guard
                .values()
                .filter(|a| parent_filter.is_none_or(|p| a.parent_session_id.eq_ignore_ascii_case(p)))
                .cloned()
                .collect()
        };
        for a in adopted_items {
            let summary = self.adopted_to_summary(&a);
            let (busy, pending_permission, transcript) =
                match self.hub.snapshot_live_session_transcript(&a.session_id) {
                    Some(snap) => (snap.running, snap.pending_permission, snap.transcript),
                    None => (false, None, Transcript::new()),
                };
            let recent_lines = build_worker_recent_lines(&transcript);
            out.push(WorkerDetailSnapshot {
                summary,
                busy,
                pending_permission,
                recent_lines,
                transcript: Arc::new(transcript),
            });
        }
        out
    }

    /// 列出所有在线活跃普通会话（自动标注哪些已被纳管为 Worker 及对应 Worker ID）。
    pub fn list_live_sessions(&self) -> Vec<LiveSessionBrief> {
        let adopted_map: HashMap<String, String> = self
            .adopted
            .lock()
            .expect("adopted 锁中毒")
            .values()
            .map(|a| (a.session_id.clone(), a.worker_id.clone()))
            .collect();
        self.hub.list_live_session_briefs(&adopted_map)
    }

    /// 向指定 Worker（含由普通/ACP 会话纳管的 `wa-*`）放行或拒绝挂起的权限请求。
    pub fn answer_permission(
        &self,
        worker_id: String,
        rpc_id: serde_json::Value,
        option_id: Option<String>,
    ) {
        // 1. 优先检查是否为已纳管普通/ACP 会话，将审批指令透传给 SessionHub
        let adopted_hit = {
            let mut guard = self.adopted.lock().expect("adopted 锁中毒");
            guard.get_mut(&worker_id).map(|a| {
                let req_id = a
                    .pending_permission
                    .take()
                    .map(|(id, _)| id);
                (a.session_id.clone(), req_id)
            })
        };
        if let Some((session_id, pending_req_id)) = adopted_hit {
            let req_id = pending_req_id.or_else(|| {
                self.hub
                    .inspect_live_session_detail(&session_id)
                    .and_then(|d| d.pending_permission_id)
            });
            if let Some(request_id) = req_id {
                let _ = self.hub.dispatch_command(
                    &session_id,
                    ClientSessionCommand::AnswerPermission {
                        request_id,
                        option_id,
                    },
                );
            }
            return;
        }
        // 2. 否则路由至 WorkerRuntime 内部托管 Worker
        self.runtime.answer_permission(worker_id, rpc_id, option_id);
    }

    /// 当外部宿主（`Winc` / `sai-tui`）关闭会话或断连时，自动释放指向已消失会话的纳管记录。
    ///
    /// 参数:
    /// - `session_ids`: 已下线的会话 ID 列表
    pub fn release_disconnected_sessions(&self, session_ids: &[String]) {
        if session_ids.is_empty() {
            return;
        }
        let released: Vec<AdoptedSession> = {
            let mut guard = self.adopted.lock().expect("adopted 锁中毒");
            let victims: Vec<String> = guard
                .values()
                .filter(|a| session_ids.iter().any(|s| s == &a.session_id))
                .map(|a| a.worker_id.clone())
                .collect();
            victims
                .into_iter()
                .filter_map(|wid| guard.remove(&wid))
                .collect()
        };
        if let Ok(mut keys) = self.protocol_injected_keys.lock() {
            keys.retain(|(sid, _)| !session_ids.iter().any(|s| s == sid));
        }
        if !released.is_empty() {
            self.bump_snapshot_version();
        }
        for a in released {
            let recent_user_messages: Vec<String> = a.recent_human_messages.into_iter().collect();
            let _ = self.events_tx.send(WorkerRuntimeEvent::TurnFinished {
                worker_id: a.worker_id,
                parent_session_id: a.parent_session_id,
                name: a.name,
                status: "disconnected".into(),
                summary: String::new(),
                error: Some(format!("宿主会话 `{}` 已关闭或断开连接", a.session_id)),
                changed_files: Vec::new(),
                diff_stat: None,
                artifact_path: None,
                recent_user_messages,
            });
        }
    }

    /// 同步记录外部 ACP/纳管 Worker 经 `sai bot report` 发来的最新中期汇报摘要，供 `status` 即时可读。
    pub fn record_mid_turn_report(&self, worker_id: &str, kind: &str, message: &str) {
        if let Some(wid) = self.find_adopted_id(worker_id)
            && let Ok(mut guard) = self.adopted.lock()
            && let Some(a) = guard.get_mut(&wid)
        {
            a.last_reply = Some(format!("[{kind}] {message}"));
            self.bump_snapshot_version();
        }
    }

    /// 取出指定已纳管 Worker 自上次汇报以来收到的近期用户直接接管消息。
    ///
    /// 参数:
    /// - `worker_id`: Worker 短 ID、名称或会话 ID
    ///
    /// 返回:
    /// - 按时间升序排列的近期人工接管消息列表（已脱敏）
    pub fn take_recent_human_messages(&self, worker_id: &str) -> Vec<String> {
        let Some(wid) = self.find_adopted_id(worker_id) else {
            return Vec::new();
        };
        self.adopted
            .lock()
            .ok()
            .and_then(|mut g| g.get_mut(&wid).map(AdoptedSession::take_recent_human_messages))
            .unwrap_or_default()
    }

    /// 优雅停机并释放全部托管 Worker。
    pub fn shutdown_all(&self) {
        self.adopted.lock().expect("adopted 锁中毒").clear();
        self.protocol_injected_keys
            .lock()
            .expect("protocol_injected_keys 锁中毒")
            .clear();
        self.runtime.shutdown_all();
    }

    fn find_adopted_id(&self, target: &str) -> Option<String> {
        let trimmed = target.trim();
        let guard = self.adopted.lock().expect("adopted 锁中毒");
        // 【常驻 Bot】【精确定位】保留运行时和纳管会话的编号，避免同名会话截获指令
        if WorkerSummary::is_reserved_id(trimmed) {
            return guard
                .get(&trimmed.to_ascii_lowercase())
                .map(|a| a.worker_id.clone());
        }
        guard
            .values()
            .find(|a| {
                a.worker_id.eq_ignore_ascii_case(trimmed)
                    || a.name.eq_ignore_ascii_case(trimmed)
                    || a.session_id.eq_ignore_ascii_case(trimmed)
            })
            .map(|a| a.worker_id.clone())
    }

    fn adopted_to_summary(&self, a: &AdoptedSession) -> WorkerSummary {
        let detail = self.hub.inspect_live_session_detail(&a.session_id);
        let (status, model, live_reply, tool_calls_count) = match detail {
            Some(d) => {
                let mapped = match d.activity.as_str() {
                    "waiting_decision" => "waiting_permission",
                    "running" => "running",
                    "error" => "error",
                    _ => "idle",
                };
                (
                    mapped.to_owned(),
                    d.model.unwrap_or_default(),
                    d.latest_reply,
                    d.tool_calls_count,
                )
            }
            None => ("disconnected".to_owned(), String::new(), None, 0),
        };
        WorkerSummary {
            worker_id: a.worker_id.clone(),
            name: a.name.clone(),
            status,
            acp: a.backend.clone(),
            acp_cmd: a.backend.clone(),
            model,
            cwd: a.cwd.clone(),
            parent_session_id: a.parent_session_id.clone(),
            session_id: Some(a.session_id.clone()),
            permission: a.permission,
            oneshot: false,
            depth: 1,
            turns_completed: a.turns_completed,
            role: a.role.clone(),
            group: a.group.clone(),
            scope: None,
            worktree_branch: None,
            worktree_path: None,
            timeout_secs: None,
            duration_ms: None,
            tool_calls_count,
            changed_files: Vec::new(),
            diff_stat: None,
            exit_reason: None,
            artifact_path: None,
            last_reply: a.last_reply.clone().or(live_reply),
            last_error: None,
        }
    }

    /// 阻塞等待指定的一个或多个已纳管会话完成当前回合（支持超时）。
    async fn wait_for_adopted_targets(
        &self,
        wids: Vec<String>,
        timeout_secs: Option<u64>,
    ) -> WorkerRpcResponse {
        let mut rx = self.events_tx.subscribe();
        let mut remaining: Vec<String> = wids
            .iter()
            .filter(|wid| {
                let guard = self.adopted.lock().expect("adopted 锁中毒");
                guard.get(*wid).is_some_and(|a| {
                    self.hub
                        .inspect_live_session(&a.session_id)
                        .map(|(_, _, _, running, _)| running)
                        .unwrap_or(false)
                })
            })
            .cloned()
            .collect();

        let mut takeover_by_wid: HashMap<String, Vec<String>> = HashMap::new();
        if !remaining.is_empty() {
            let limit = Duration::from_secs(timeout_secs.unwrap_or(180).clamp(1, 900));
            let deadline = tokio::time::Instant::now() + limit;
            while !remaining.is_empty() {
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    break;
                }
                match tokio::time::timeout(deadline - now, rx.recv()).await {
                    Ok(Ok(WorkerRuntimeEvent::TurnFinished {
                        worker_id,
                        recent_user_messages,
                        ..
                    })) => {
                        if !recent_user_messages.is_empty() {
                            takeover_by_wid.insert(worker_id.clone(), recent_user_messages);
                        }
                        remaining.retain(|id| id != &worker_id);
                    }
                    Ok(Ok(_)) => continue,
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                    Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => break,
                }
            }
        }

        let guard = self.adopted.lock().expect("adopted 锁中毒");
        let summaries: Vec<WorkerSummary> = wids
            .iter()
            .filter_map(|wid| guard.get(wid).map(|a| self.adopted_to_summary(a)))
            .collect();
        let single = (summaries.len() == 1).then(|| summaries[0].clone());
        let reply = single.as_ref().and_then(|s| {
            let base = s.last_reply.clone();
            let user_msgs = takeover_by_wid.get(&s.worker_id);
            match (user_msgs, base) {
                (Some(msgs), Some(text)) if !msgs.is_empty() => {
                    let bullets = msgs
                        .iter()
                        .map(|m| format!("- {m}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    Some(format!("[近期用户直接接管消息]\n{bullets}\n\n{text}"))
                }
                (Some(msgs), None) if !msgs.is_empty() => {
                    let bullets = msgs
                        .iter()
                        .map(|m| format!("- {m}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    Some(format!("[近期用户直接接管消息]\n{bullets}"))
                }
                (_, text) => text,
            }
        });
        let timed_out = !remaining.is_empty();
        WorkerRpcResponse::Ok {
            message: if timed_out {
                format!("等待纳管会话超时，仍有 {} 个在运行", remaining.len())
            } else {
                format!("{} 个纳管会话已完成当前回合", summaries.len())
            },
            worker: single.map(Box::new),
            workers: summaries,
            reply,
            capabilities: None,
        }
    }
}

impl WorkerHostBridge for UnifiedWorkerBridge {
    /// 【个人助手】【继承授权】将请求与父级权限转交统一运行时，返回异步启动结果。
    fn spawn_for_bot<'a>(&'a self, request: WorkerRpcRequest, guard: Arc<sai_core::kernel::personal::BotExecutionGuard>) -> WorkerBridgeFuture<'a, WorkerRpcResponse> {
        self.runtime.spawn_for_bot(request, guard)
    }

    fn dispatch<'a>(&'a self, request: WorkerRpcRequest) -> WorkerBridgeFuture<'a, WorkerRpcResponse> {
        Box::pin(async move {
            match &request {
                WorkerRpcRequest::List => {
                    let mut resp = self.runtime.dispatch_rpc(WorkerRpcRequest::List).await;
                    if let WorkerRpcResponse::Ok {
                        ref mut workers,
                        ref mut message,
                        ..
                    } = resp
                    {
                        let adopted_list: Vec<WorkerSummary> = {
                            let guard = self.adopted.lock().expect("adopted 锁中毒");
                            guard.values().map(|a| self.adopted_to_summary(a)).collect()
                        };
                        workers.extend(adopted_list);
                        *message = if workers.is_empty() {
                            "当前暂无 Worker 会话".into()
                        } else {
                            format!("共 {} 个 Worker 会话", workers.len())
                        };
                    }
                    return resp;
                }
                WorkerRpcRequest::Send {
                    target,
                    prompt,
                    timeout_secs,
                    wait,
                } => {
                    if let Some(wid) = self.find_adopted_id(target) {
                        let entry = {
                            let mut guard = self.adopted.lock().expect("adopted 锁中毒");
                            guard.get_mut(&wid).map(|a| {
                                let pending_proto = a.pending_protocol.take();
                                let effective_prompt = match pending_proto {
                                    Some(proto) => format!("{proto}\n\n{prompt}"),
                                    None => prompt.clone(),
                                };
                                a.record_bot_prompt(&effective_prompt);
                                (a.clone(), effective_prompt)
                            })
                        };
                        if let Some((a, effective_prompt)) = entry {
                            if let Err(err) = self.hub.dispatch_command(
                                &a.session_id,
                                ClientSessionCommand::Prompt {
                                    text: effective_prompt.clone(),
                                    images: Vec::new(),
                                    steer: true,
                                },
                            ) {
                                if let Ok(mut guard) = self.adopted.lock()
                                    && let Some(slot) = guard.get_mut(&wid)
                                {
                                    slot.rollback_bot_prompt(&effective_prompt);
                                }
                                return WorkerRpcResponse::Err {
                                    message: format!("投递至纳管会话失败: {err}"),
                                };
                            }
                            if *wait {
                                return self.wait_for_adopted_targets(vec![wid], *timeout_secs).await;
                            }
                            return WorkerRpcResponse::Ok {
                                message: format!(
                                    "已向纳管会话 Worker `{}` ({wid}) 投递指令",
                                    a.name
                                ),
                                worker: Some(Box::new(self.adopted_to_summary(&a))),
                                workers: Vec::new(),
                                reply: None,
                                capabilities: None,
                            };
                        }
                    }
                }
                WorkerRpcRequest::Wait {
                    targets,
                    group,
                    timeout_secs,
                } => {
                    let mut adopted_targets = Vec::new();
                    let mut runtime_targets = Vec::new();
                    if !targets.is_empty() {
                        for t in targets {
                            if let Some(wid) = self.find_adopted_id(t) {
                                adopted_targets.push(wid);
                            } else {
                                runtime_targets.push(t.clone());
                            }
                        }
                    } else if let Some(grp) = group.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    {
                        adopted_targets = self
                            .adopted
                            .lock()
                            .expect("adopted 锁中毒")
                            .values()
                            .filter(|a| a.group.as_deref() == Some(grp))
                            .map(|a| a.worker_id.clone())
                            .collect();
                        let has_runtime_group = self
                            .runtime
                            .snapshots()
                            .iter()
                            .any(|s| s.summary.group.as_deref() == Some(grp));
                        if !adopted_targets.is_empty() && has_runtime_group {
                            let (a_resp, r_resp) = tokio::join!(
                                self.wait_for_adopted_targets(adopted_targets, *timeout_secs),
                                self.runtime.dispatch_rpc(WorkerRpcRequest::Wait {
                                    targets: Vec::new(),
                                    group: group.clone(),
                                    timeout_secs: *timeout_secs,
                                })
                            );
                            return merge_wait_responses(a_resp, r_resp);
                        }
                    }
                    if !adopted_targets.is_empty() {
                        if runtime_targets.is_empty() {
                            return self
                                .wait_for_adopted_targets(adopted_targets, *timeout_secs)
                                .await;
                        }
                        let (a_resp, r_resp) = tokio::join!(
                            self.wait_for_adopted_targets(adopted_targets, *timeout_secs),
                            self.runtime.dispatch_rpc(WorkerRpcRequest::Wait {
                                targets: runtime_targets,
                                group: None,
                                timeout_secs: *timeout_secs,
                            })
                        );
                        return merge_wait_responses(a_resp, r_resp);
                    }
                }
                WorkerRpcRequest::Close { target, all } => {
                    if let Some(t) = target.as_deref()
                        && let Some(wid) = self.find_adopted_id(t)
                    {
                        let removed = self.adopted.lock().expect("adopted 锁中毒").remove(&wid);
                        if let Some(a) = removed {
                            self.bump_snapshot_version();
                            return WorkerRpcResponse::Ok {
                                message: format!(
                                    "已解除纳管并保留原会话：Worker `{}` ({wid}) 已恢复为独立会话 `{}`",
                                    a.name, a.session_id
                                ),
                                worker: Some(Box::new(self.adopted_to_summary(&a))),
                                workers: Vec::new(),
                                reply: None,
                                capabilities: None,
                            };
                        }
                    }
                    if *all {
                        self.adopted.lock().expect("adopted 锁中毒").clear();
                        self.bump_snapshot_version();
                    }
                }
                WorkerRpcRequest::Status { target, .. } => {
                    if let Some(wid) = self.find_adopted_id(target) {
                        let guard = self.adopted.lock().expect("adopted 锁中毒");
                        if let Some(a) = guard.get(&wid) {
                            let summary = self.adopted_to_summary(a);
                            return WorkerRpcResponse::Ok {
                                message: format!("纳管会话 Worker `{}` 状态: {}", a.name, summary.status),
                                reply: summary.last_reply.clone(),
                                worker: Some(Box::new(summary)),
                                workers: Vec::new(),
                                capabilities: None,
                            };
                        }
                    }
                }
                WorkerRpcRequest::Cancel { target } => {
                    if let Some(wid) = self.find_adopted_id(target) {
                        let entry = self.adopted.lock().expect("adopted 锁中毒").get(&wid).cloned();
                        if let Some(a) = entry {
                            let _ = self
                                .hub
                                .dispatch_command(&a.session_id, ClientSessionCommand::Cancel);
                            return WorkerRpcResponse::Ok {
                                message: format!("已向纳管会话 Worker `{}` ({wid}) 发送取消信号", a.name),
                                worker: Some(Box::new(self.adopted_to_summary(&a))),
                                workers: Vec::new(),
                                reply: None,
                                capabilities: None,
                            };
                        }
                    }
                }
                WorkerRpcRequest::Detach { target } => {
                    let target_wid = target
                        .as_deref()
                        .and_then(|t| self.find_adopted_id(t))
                        .or_else(|| {
                            if target.is_none() {
                                self.adopted
                                    .lock()
                                    .expect("adopted 锁中毒")
                                    .keys()
                                    .next()
                                    .cloned()
                            } else {
                                None
                            }
                        });
                    if let Some(wid) = target_wid {
                        let removed = self.adopted.lock().expect("adopted 锁中毒").remove(&wid);
                        if let Some(a) = removed {
                            self.bump_snapshot_version();
                            return WorkerRpcResponse::Ok {
                                message: format!(
                                    "已解除纳管：Worker `{}` ({wid}) 已恢复为独立会话 `{}`",
                                    a.name, a.session_id
                                ),
                                worker: Some(Box::new(self.adopted_to_summary(&a))),
                                workers: Vec::new(),
                                reply: None,
                                capabilities: None,
                            };
                        }
                    }
                }
                _ => {}
            }
            self.runtime.dispatch_rpc(request).await
        })
    }
}
