//! 【Personal Agent】【统一 Worker 与活跃会话互转桥接】将 `sai-core` 的无头 `WorkerRuntime`
//! 与 `sai-server` 的 `SessionHub` 合二为一：
//! 1. 支持 Bot 异步派发异构 Worker（`builtin`/`codex`/`claude`/`agy` + Worktree）；
//! 2. 支持 `sessions` 发现 `SessionHub` 中所有活跃普通会话/桌面会话；
//! 3. 支持 `attach` 将活跃普通会话原地纳管为指定父 Bot 的受控 Worker 并监听完工回报；
//! 4. 支持 `detach` 将已纳管会话恢复自由或将派生 Worker 零拷贝移交 `SessionHub` 为独立可交互会话。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::worker::bridge::{WorkerBridgeFuture, WorkerHostBridge};
use sai_core::worker::runtime::{
    DetachedWorkerTransfer, SessionRegistryBridge, WorkerDetailSnapshot, WorkerRuntimeConfig,
    WorkerRuntimeEvent, WorkerRuntimeHandle,
};
use sai_core::worker::{
    LiveSessionBrief, WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse, WorkerSummary,
};
use tokio::sync::broadcast;

use crate::hub::SessionHub;
use crate::protocol::stream::{ClientSessionCommand, ServerSessionEvent};

/// 已由某父会话通过 `attach` 纳管为 Worker 的 `SessionHub` 活跃会话记录。
#[derive(Debug, Clone)]
struct AdoptedSession {
    worker_id: String,
    session_id: String,
    parent_session_id: String,
    name: String,
    backend: String,
    cwd: String,
    role: Option<String>,
    group: Option<String>,
    permission: WorkerPermissionPolicy,
    turns_completed: usize,
    last_reply: Option<String>,
}

/// 统一 `WorkerRuntime + SessionHub` 协调桥接器（作为 `WorkerHostBridge` 注入每个常驻 `BotActor`）。
#[derive(Clone)]
pub struct UnifiedWorkerBridge {
    hub: Arc<SessionHub>,
    runtime: WorkerRuntimeHandle,
    adopted: Arc<Mutex<HashMap<String, AdoptedSession>>>,
    events_tx: broadcast::Sender<WorkerRuntimeEvent>,
}

struct HubSessionBridgeAdapter {
    hub: Arc<SessionHub>,
    adopted: Arc<Mutex<HashMap<String, AdoptedSession>>>,
    next_adopted_seq: Arc<AtomicU64>,
    events_tx: broadcast::Sender<WorkerRuntimeEvent>,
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
        let next_adopted_seq = Arc::new(AtomicU64::new(1));
        let (events_tx, _) = broadcast::channel::<WorkerRuntimeEvent>(256);

        let session_bridge = Arc::new(HubSessionBridgeAdapter {
            hub: Arc::clone(&hub),
            adopted: Arc::clone(&adopted),
            next_adopted_seq: Arc::clone(&next_adopted_seq),
            events_tx: events_tx.clone(),
        });

        let ev_tx_cb = events_tx.clone();
        let runtime = WorkerRuntimeHandle::spawn(WorkerRuntimeConfig {
            launch,
            on_event: Some(Arc::new(move |ev| {
                let _ = ev_tx_cb.send(ev);
            })),
            session_bridge: Some(session_bridge),
            ..Default::default()
        });

        Self {
            hub,
            runtime,
            adopted,
            events_tx,
        }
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
        self.runtime.snapshots()
    }

    /// 列出所有在线活跃普通会话（自动标注哪些已被纳管为 Worker）。
    pub fn list_live_sessions(&self) -> Vec<LiveSessionBrief> {
        let adopted_ids: HashSet<String> = self
            .adopted
            .lock()
            .expect("adopted 锁中毒")
            .values()
            .map(|a| a.session_id.clone())
            .collect();
        self.hub.list_live_session_briefs(&adopted_ids)
    }

    /// 向指定 Worker 放行或拒绝挂起的权限请求。
    pub fn answer_permission(
        &self,
        worker_id: String,
        rpc_id: serde_json::Value,
        option_id: Option<String>,
    ) {
        self.runtime.answer_permission(worker_id, rpc_id, option_id);
    }

    /// 优雅停机并释放全部托管 Worker。
    pub fn shutdown_all(&self) {
        self.adopted.lock().expect("adopted 锁中毒").clear();
        self.runtime.shutdown_all();
    }

    fn find_adopted_id(&self, target: &str) -> Option<String> {
        let trimmed = target.trim();
        let guard = self.adopted.lock().expect("adopted 锁中毒");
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
        let running = self
            .hub
            .inspect_live_session(&a.session_id)
            .map(|(_, _, _, r, _)| r)
            .unwrap_or(false);
        WorkerSummary {
            worker_id: a.worker_id.clone(),
            name: a.name.clone(),
            status: if running { "running" } else { "idle" }.into(),
            acp: a.backend.clone(),
            acp_cmd: a.backend.clone(),
            model: String::new(),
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
            tool_calls_count: 0,
            changed_files: Vec::new(),
            diff_stat: None,
            exit_reason: None,
            artifact_path: None,
            last_reply: a.last_reply.clone(),
            last_error: None,
        }
    }
}

impl WorkerHostBridge for UnifiedWorkerBridge {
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
                WorkerRpcRequest::Send { target, prompt, .. } => {
                    if let Some(wid) = self.find_adopted_id(target) {
                        let entry = {
                            let guard = self.adopted.lock().expect("adopted 锁中毒");
                            guard.get(&wid).cloned()
                        };
                        if let Some(a) = entry {
                            return match self.hub.dispatch_command(
                                &a.session_id,
                                ClientSessionCommand::Prompt {
                                    text: prompt.clone(),
                                    images: Vec::new(),
                                    steer: true,
                                },
                            ) {
                                Ok(()) => WorkerRpcResponse::Ok {
                                    message: format!(
                                        "已向纳管会话 Worker `{}` ({wid}) 投递指令",
                                        a.name
                                    ),
                                    worker: Some(Box::new(self.adopted_to_summary(&a))),
                                    workers: Vec::new(),
                                    reply: None,
                                    capabilities: None,
                                },
                                Err(err) => WorkerRpcResponse::Err {
                                    message: format!("投递至纳管会话失败: {err}"),
                                },
                            };
                        }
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

impl SessionRegistryBridge for HubSessionBridgeAdapter {
    fn list_live_sessions(&self) -> Vec<LiveSessionBrief> {
        let adopted_ids: HashSet<String> = self
            .adopted
            .lock()
            .expect("adopted 锁中毒")
            .values()
            .map(|a| a.session_id.clone())
            .collect();
        self.hub.list_live_session_briefs(&adopted_ids)
    }

    fn attach_session(&self, request: WorkerRpcRequest) -> WorkerRpcResponse {
        let WorkerRpcRequest::Attach {
            session_id,
            parent_session_id,
            name,
            role,
            group,
            prompt,
            permission,
            readonly,
            ..
        } = request
        else {
            return WorkerRpcResponse::Err {
                message: "仅支持处理 Attach 请求".into(),
            };
        };

        let target_sid = session_id.trim().to_owned();
        let parent = parent_session_id.unwrap_or_default();
        // 1. 校验自环与静默提权护栏
        if !parent.is_empty() && parent.eq_ignore_ascii_case(&target_sid) {
            return WorkerRpcResponse::Err {
                message: "不能将自身会话纳管为自己的 Worker（防止自环回调）".into(),
            };
        }
        let eff_perm = if readonly {
            WorkerPermissionPolicy::Readonly
        } else {
            permission.unwrap_or(WorkerPermissionPolicy::Ask)
        };
        if eff_perm == WorkerPermissionPolicy::Auto {
            return WorkerRpcResponse::Err {
                message: "安全护栏：纳管已有普通会话时禁止静默启用 permission=auto，请使用 ask 或 readonly".into(),
            };
        }
        let Some((backend, cwd, title, _running, _is_bot)) =
            self.hub.inspect_live_session(&target_sid)
        else {
            return WorkerRpcResponse::Err {
                message: format!("未找到在线活跃会话 `{target_sid}`"),
            };
        };

        // 2. 防止重复纳管并分配独立 Worker ID
        let mut guard = self.adopted.lock().expect("adopted 锁中毒");
        if let Some(existing) = guard
            .values()
            .find(|a| a.session_id.eq_ignore_ascii_case(&target_sid))
        {
            return WorkerRpcResponse::Err {
                message: format!(
                    "会话 `{target_sid}` 已被纳管为 Worker {} ({})",
                    existing.worker_id, existing.name
                ),
            };
        }
        let seq = self.next_adopted_seq.fetch_add(1, Ordering::Relaxed);
        let worker_id = format!("wa-{seq}");
        let worker_name = name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| (!title.trim().is_empty()).then_some(title))
            .unwrap_or_else(|| format!("session-{seq}"));
        let entry = AdoptedSession {
            worker_id: worker_id.clone(),
            session_id: target_sid.clone(),
            parent_session_id: parent.clone(),
            name: worker_name.clone(),
            backend: backend.clone(),
            cwd: cwd.clone(),
            role: role.clone(),
            group: group.clone(),
            permission: eff_perm,
            turns_completed: 0,
            last_reply: None,
        };
        guard.insert(worker_id.clone(), entry);
        drop(guard);

        // 3. 订阅该活跃会话的事件广播，将后续回合完成异步回调给父 Bot
        if let Some(mut rx) = self.hub.subscribe_session_events(&target_sid) {
            let adopted_ref = Arc::clone(&self.adopted);
            let ev_tx = self.events_tx.clone();
            let wid_c = worker_id.clone();
            let parent_c = parent.clone();
            let name_c = worker_name.clone();
            tokio::spawn(async move {
                let mut acc = String::new();
                while let Ok(ev) = rx.recv().await {
                    let still_adopted = adopted_ref
                        .lock()
                        .map(|g| g.contains_key(&wid_c))
                        .unwrap_or(false);
                    if !still_adopted {
                        break;
                    }
                    match ev {
                        ServerSessionEvent::AgentMessageChunk { text } => acc.push_str(&text),
                        ServerSessionEvent::PromptFinished { stop_reason, .. } => {
                            let summary = std::mem::take(&mut acc);
                            if let Ok(mut g) = adopted_ref.lock()
                                && let Some(a) = g.get_mut(&wid_c)
                            {
                                a.turns_completed += 1;
                                a.last_reply = Some(summary.clone());
                            }
                            let _ = ev_tx.send(WorkerRuntimeEvent::TurnFinished {
                                worker_id: wid_c.clone(),
                                parent_session_id: parent_c.clone(),
                                name: name_c.clone(),
                                status: stop_reason,
                                summary,
                                error: None,
                                changed_files: Vec::new(),
                                diff_stat: None,
                                artifact_path: None,
                            });
                        }
                        ServerSessionEvent::Error { message } => {
                            let _ = ev_tx.send(WorkerRuntimeEvent::TurnFinished {
                                worker_id: wid_c.clone(),
                                parent_session_id: parent_c.clone(),
                                name: name_c.clone(),
                                status: "error".into(),
                                summary: String::new(),
                                error: Some(message),
                                changed_files: Vec::new(),
                                diff_stat: None,
                                artifact_path: None,
                            });
                        }
                        _ => {}
                    }
                }
            });
        }

        // 4. 若附带初始指令，立即非阻塞派发给该会话
        if let Some(p) = prompt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let _ = self.hub.dispatch_command(
                &target_sid,
                ClientSessionCommand::Prompt {
                    text: p.to_owned(),
                    images: Vec::new(),
                    steer: true,
                },
            );
        }

        WorkerRpcResponse::Ok {
            message: format!("已将活跃会话 `{target_sid}` 纳管为 Worker `{worker_name}` ({worker_id})"),
            worker: Some(Box::new(WorkerSummary {
                worker_id,
                name: worker_name,
                status: "idle".into(),
                acp: backend.clone(),
                acp_cmd: backend,
                model: String::new(),
                cwd,
                parent_session_id: parent,
                session_id: Some(target_sid),
                permission: eff_perm,
                oneshot: false,
                depth: 1,
                turns_completed: 0,
                role,
                group,
                scope: None,
                worktree_branch: None,
                worktree_path: None,
                timeout_secs: None,
                duration_ms: None,
                tool_calls_count: 0,
                changed_files: Vec::new(),
                diff_stat: None,
                exit_reason: None,
                artifact_path: None,
                last_reply: None,
                last_error: None,
            })),
            workers: Vec::new(),
            reply: None,
            capabilities: None,
        }
    }

    fn register_detached_session(
        &self,
        transfer: DetachedWorkerTransfer,
    ) -> Result<String, String> {
        let wid = transfer.worker_id.clone();
        let name = transfer.name.clone();
        let wt_note = transfer
            .worktree_branch
            .as_deref()
            .map(|b| format!("（保留 Worktree 分支 {b}）"))
            .unwrap_or_default();
        let sid = self.hub.register_detached_worker_session(transfer);
        Ok(format!(
            "Worker `{name}` ({wid}) 已脱离编排并转为独立交互会话 `{sid}`{wt_note}"
        ))
    }
}
