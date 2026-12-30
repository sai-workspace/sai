//! 【Worker 编排】【生命周期与控制面处理】处理 `agy-tui worker` 全部控制命令
//!（spawn/send/wait/backends/merge/list/status/cancel/close）、角色预设合并、
//! Git Worktree 隔离创建与清理以及协作树生命周期审计。

mod spawn;
use super::worker_convert::AttachSessionParams;
use super::{App, QueuedMessage};
use crate::worker::backends::inspect_capabilities;
use crate::worker::{
    WorkerControlCall, WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse,
};
use std::time::Instant;

impl App {
    /// 按 `backend_id` 查找对应的后端句柄（`0` 指向宿主默认后端，`>0` 指向 Worker 独立后端）。
    ///
    /// 参数:
    /// - `backend_id`: 后端编号
    ///
    /// 返回:
    /// - 找到时返回 `Some(&BackendHandle)`
    pub(super) fn client_for_backend(
        &self,
        backend_id: u64,
    ) -> Option<&crate::backend::BackendHandle> {
        if backend_id == 0 {
            self.client.as_ref()
        } else {
            self.workers.clients.get(&backend_id)
        }
    }

    /// 返回当前前台会话所绑定的后端句柄。
    ///
    /// 返回:
    /// - 前台会话对应的 `Option<&BackendHandle>`
    pub(super) fn active_client(&self) -> Option<&crate::backend::BackendHandle> {
        if self.foreground_detached() {
            return None;
        }
        self.client_for_backend(self.active_backend_id)
    }

    /// 返回当前前台会话的唯一槽位键（Worker 返回 `WorkerMeta.slot_key`，普通会话返回其 `session_id`）。
    ///
    /// 返回:
    /// - 存在标识时返回 `Some(String)`
    pub(crate) fn active_slot_key(&self) -> Option<String> {
        if let Some(w) = &self.active_worker {
            return Some(w.slot_key.clone());
        }
        if let Some(sid) = &self.transcript.session_id {
            return Some(sid.clone());
        }
        if self.active_backend_id != 0 {
            return self
                .workers
                .backend_to_slot
                .get(&self.active_backend_id)
                .cloned();
        }
        None
    }

    /// 【Worker 编排】【处理控制请求】接收本地控制端口转发的 `agy-tui worker` 子命令并即时或异步回复。
    ///
    /// 参数:
    /// - `call`: 包含请求载荷与 `oneshot` 回复通道的调用项
    pub fn handle_worker_control_call(&mut self, call: WorkerControlCall) {
        let WorkerControlCall {
            request,
            guard,
            reply,
        } = call;
        // 1. 【共享服务】【远程转发】共享后端下普通控制请求转交常驻服务，guard 禁止序列化转交
        if self.using_shared_worker_service() {
            self.handle_shared_worker_control_call(guard, request, reply);
            return;
        }
        let path = self.connect_models_path();
        if let Some(error) =
            crate::worker::parallel::rejection(&request, path.as_deref(), || self.running_workers())
        {
            let _ = reply.send(error);
            return;
        }
        match request {
            WorkerRpcRequest::Spawn {
                cwd,
                acp,
                model,
                effort,
                mode,
                name,
                role,
                group,
                prompt,
                permission,
                readonly,
                scope,
                timeout_secs,
                worktree,
                oneshot,
                wait,
                parent_session_id,
                depth,
            } => {
                self.handle_worker_spawn(
                    SpawnWorkerParams {
                        guard,
                        cwd,
                        acp,
                        model,
                        effort,
                        mode,
                        name,
                        role,
                        group,
                        prompt,
                        permission,
                        readonly,
                        scope,
                        timeout_secs,
                        worktree,
                        oneshot,
                        wait,
                        parent_session_id,
                        caller_depth: depth,
                    },
                    reply,
                );
            }
            WorkerRpcRequest::Send {
                target,
                prompt,
                timeout_secs,
                wait,
            } => {
                self.handle_worker_send(&target, prompt, timeout_secs, wait, reply);
            }
            WorkerRpcRequest::Wait {
                targets,
                group,
                timeout_secs,
            } => {
                self.handle_worker_wait(targets, group, timeout_secs, reply);
            }
            WorkerRpcRequest::Backends => {
                let cap = inspect_capabilities(
                    &self.workers.default_acp_cmd,
                    self.count_alive_workers(),
                    self.workers.max_workers,
                    self.workers.max_depth,
                );
                let _ = reply.send(WorkerRpcResponse::Ok {
                    message: "本机 Worker 能力快照".into(),
                    worker: None,
                    workers: Vec::new(),
                    reply: None,
                    capabilities: Some(cap),
                });
            }
            WorkerRpcRequest::Merge {
                target,
                squash,
                keep,
            } => {
                let resp = self.handle_worker_merge(&target, squash, keep);
                let _ = reply.send(resp);
            }
            WorkerRpcRequest::List => {
                let workers = self.collect_worker_summaries(false);
                let msg = if workers.is_empty() {
                    "当前暂无 Worker 会话".into()
                } else {
                    format!("共 {} 个 Worker 会话", workers.len())
                };
                let _ = reply.send(WorkerRpcResponse::Ok {
                    message: msg,
                    worker: None,
                    workers,
                    reply: None,
                    capabilities: None,
                });
            }
            WorkerRpcRequest::Status {
                target,
                include_last,
            } => {
                let resp = match self.find_worker_slot_key(&target) {
                    Some(slot_key) => {
                        // 主动拉取 `--last` 时标记本轮已消费，抑制重复异步回调推送
                        if include_last {
                            self.mark_worker_turn_consumed(&slot_key);
                        }
                        match self.worker_summary_for_key(&slot_key, include_last) {
                            Some(summary) => WorkerRpcResponse::Ok {
                                message: String::new(),
                                worker: Some(Box::new(summary)),
                                workers: Vec::new(),
                                reply: None,
                                capabilities: None,
                            },
                            None => WorkerRpcResponse::Err {
                                message: format!("未找到 Worker: {target}"),
                            },
                        }
                    }
                    None => WorkerRpcResponse::Err {
                        message: format!("未找到 Worker: {target}"),
                    },
                };
                let _ = reply.send(resp);
            }
            WorkerRpcRequest::Cancel { target } => {
                let resp = self.cancel_worker(&target);
                let _ = reply.send(resp);
            }
            WorkerRpcRequest::Close { target, all } => {
                let resp = self.close_workers(target.as_deref(), all);
                let _ = reply.send(resp);
            }
            WorkerRpcRequest::Attach {
                session_id,
                parent_session_id,
                name,
                role,
                group,
                prompt,
                permission,
                readonly,
                scope,
                timeout_secs,
                oneshot,
                wait,
                depth,
            } => {
                let _ = self.handle_worker_attach(
                    AttachSessionParams {
                        target_session: session_id,
                        parent_session_id,
                        name,
                        role,
                        group,
                        prompt,
                        permission,
                        readonly,
                        scope,
                        timeout_secs,
                        oneshot,
                        wait,
                        caller_depth: depth,
                        from_cli: true,
                    },
                    Some(reply),
                );
            }
            WorkerRpcRequest::Detach { target } => {
                let resp = self.detach_worker_to_session(target.as_deref());
                let _ = reply.send(resp);
            }
            WorkerRpcRequest::Sessions => {
                let mut sessions = Vec::new();
                if let Some(sid) = self.transcript.session_id.clone() {
                    let (acp_label, _) = self.infer_slot_acp_info(self.active_backend_id);
                    let activity = if self.permission.is_some() || self.elicitation.is_some() {
                        "waiting_decision"
                    } else if self.is_generating() {
                        "running"
                    } else {
                        "waiting_input"
                    };
                    sessions.push(crate::worker::LiveSessionBrief {
                        session_id: sid,
                        backend: acp_label,
                        cwd: self.cwd.clone(),
                        title: self.transcript.title.clone().unwrap_or_default(),
                        running: self.is_generating(),
                        activity: activity.into(),
                        pending_decisions: usize::from(self.permission.is_some())
                            + usize::from(self.elicitation.is_some()),
                        model: None,
                        source: "tui".into(),
                        is_worker: self.active_worker.is_some(),
                        worker_id: self.active_worker.as_ref().map(|w| w.worker_id.clone()),
                    });
                }
                for slot in self.parallel_sessions.values() {
                    if slot.session_id.is_empty() {
                        continue;
                    }
                    let (acp_label, _) = self.infer_slot_acp_info(slot.backend_id);
                    let activity = if slot.permission.is_some() || slot.elicitation.is_some() {
                        "waiting_decision"
                    } else if slot.is_generating() {
                        "running"
                    } else {
                        "waiting_input"
                    };
                    sessions.push(crate::worker::LiveSessionBrief {
                        session_id: slot.session_id.clone(),
                        backend: acp_label,
                        cwd: slot.cwd.clone(),
                        title: slot.transcript.title().unwrap_or_default().to_owned(),
                        running: slot.is_generating(),
                        activity: activity.into(),
                        pending_decisions: usize::from(slot.permission.is_some())
                            + usize::from(slot.elicitation.is_some()),
                        model: None,
                        source: "tui".into(),
                        is_worker: slot.worker.is_some(),
                        worker_id: slot.worker.as_ref().map(|w| w.worker_id.clone()),
                    });
                }
                let msg = format!("发现 {} 个 TUI 在线会话", sessions.len());
                let _ = reply.send(WorkerRpcResponse::Sessions {
                    message: msg,
                    sessions,
                });
            }
        }
    }

    fn handle_worker_send(
        &mut self,
        target: &str,
        prompt: String,
        timeout_secs: Option<u64>,
        wait: bool,
        reply: tokio::sync::oneshot::Sender<WorkerRpcResponse>,
    ) {
        let Some(slot_key) = self.find_worker_slot_key(target) else {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!("未找到 Worker: {target}"),
            });
            return;
        };
        let worker_id = self
            .slot_worker_id(&slot_key)
            .unwrap_or_else(|| target.to_string());

        // 1. 若目标 Worker 正位于前台，重置本轮计时与指标并复用前台发送/排队逻辑
        if self.active_slot_key().as_deref() == Some(slot_key.as_str()) {
            if self.active_worker.as_ref().is_some_and(|w| w.closed) {
                let _ = reply.send(WorkerRpcResponse::Err {
                    message: format!("Worker {worker_id} 已关闭，无法继续发送指令"),
                });
                return;
            }
            if let Some(w) = &mut self.active_worker {
                if let Some(t) = timeout_secs {
                    w.timeout_secs = Some(t);
                }
                w.turn_started_at = Some(Instant::now());
                w.tool_calls_count = 0;
                w.exit_reason = None;
                w.last_error = None;
                w.current_action = None;
            }
            if self.is_generating()
                || self.connecting
                || self
                    .active_worker
                    .as_ref()
                    .is_some_and(|w| w.pending_config_acks > 0)
            {
                self.queued_messages.push_back(QueuedMessage {
                    text: prompt,
                    images: Vec::new(),
                    already_displayed: false,
                    from_user: false,
                });
            } else {
                self.dispatch_prompt(QueuedMessage {
                    text: prompt,
                    images: Vec::new(),
                    already_displayed: false,
                    from_user: false,
                });
            }
        } else if let Some(slot) = self.parallel_sessions.get_mut(&slot_key) {
            // 2. 目标 Worker 在后台槽位中：重置本轮计时并压入队列，就绪空闲时立即派发
            if slot.worker.as_ref().is_some_and(|w| w.closed) {
                let _ = reply.send(WorkerRpcResponse::Err {
                    message: format!("Worker {worker_id} 已关闭，无法继续发送指令"),
                });
                return;
            }
            if let Some(w) = &mut slot.worker {
                if let Some(t) = timeout_secs {
                    w.timeout_secs = Some(t);
                }
                w.turn_started_at = Some(Instant::now());
                w.tool_calls_count = 0;
                w.exit_reason = None;
                w.last_error = None;
                w.current_action = None;
            }
            slot.queued_messages.push_back(QueuedMessage {
                text: prompt,
                images: Vec::new(),
                already_displayed: false,
                from_user: false,
            });
            self.dispatch_background_queued_prompts();
        } else {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!("未找到 Worker: {target}"),
            });
            return;
        }

        if wait {
            self.workers
                .wait_replies
                .entry(worker_id)
                .or_default()
                .push(reply);
        } else {
            let summary = self.worker_summary_for_key(&slot_key, false).map(Box::new);
            let _ = reply.send(WorkerRpcResponse::Ok {
                message: format!("已向 Worker {worker_id} 投递指令"),
                worker: summary,
                workers: Vec::new(),
                reply: None,
                capabilities: None,
            });
        }
    }
}

struct SpawnWorkerParams {
    guard: Option<std::sync::Arc<crate::kernel::personal::BotExecutionGuard>>,
    cwd: String,
    acp: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    mode: Option<String>,
    name: Option<String>,
    role: Option<String>,
    group: Option<String>,
    prompt: Option<String>,
    permission: Option<WorkerPermissionPolicy>,
    readonly: bool,
    scope: Option<String>,
    timeout_secs: Option<u64>,
    worktree: bool,
    oneshot: bool,
    wait: bool,
    parent_session_id: Option<String>,
    caller_depth: usize,
}
