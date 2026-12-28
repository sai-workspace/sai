//! 【Worker 编排】【生命周期与控制面处理】处理 `agy-tui worker` 全部控制命令
//!（spawn/send/wait/backends/merge/list/status/cancel/close）、角色预设合并、
//! Git Worktree 隔离创建与清理以及协作树生命周期审计。

use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::time::Instant;

use crate::background::BackgroundTracker;
use crate::input::InputEditor;
use crate::transcript::Transcript;
use crate::worker::artifacts::{WorkerTimelineEvent, append_timeline_event};
use crate::worker::backends::inspect_capabilities;
use crate::worker::roles::{apply_role_prompt, resolve_role_preset};
use crate::worker::worktree::{create_worktree, remove_worktree};
use crate::worker::{
    WorkerControlCall, WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse,
    resolve_acp_spec, worker_slot_key,
};

use super::session_slot::{SessionSlot, WorkerMeta};
use super::worker_convert::AttachSessionParams;
use super::{App, QueuedMessage};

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
        let WorkerControlCall { request, reply } = call;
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

    fn handle_worker_spawn(
        &mut self,
        params: SpawnWorkerParams,
        reply: tokio::sync::oneshot::Sender<WorkerRpcResponse>,
    ) {
        // 1. 解析创建者会话并校验真实嵌套深度与并发存活 Worker 上限
        let parent_key = self.resolve_parent_session_key(params.parent_session_id.as_deref());
        let effective_caller_depth = params.caller_depth.max(self.slot_depth(&parent_key));
        let next_depth = effective_caller_depth.saturating_add(1);
        if next_depth > self.workers.max_depth {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!(
                    "超过 Worker 最大嵌套派生深度限制（max_depth={}）",
                    self.workers.max_depth
                ),
            });
            return;
        }
        let alive_count = self.count_alive_workers();
        if alive_count >= self.workers.max_workers {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!(
                    "存活 Worker 数量已达上限（max_workers={}），请先 close 已完成的 Worker",
                    self.workers.max_workers
                ),
            });
            return;
        }

        // 2. 若指定了 `--role`，解析角色模板并与显式 CLI 参数合并（显式参数优先）
        let role_preset = match params
            .role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(role_name) => match resolve_role_preset(role_name, None) {
                Ok(preset) => Some(preset),
                Err(err) => {
                    let _ = reply.send(WorkerRpcResponse::Err { message: err });
                    return;
                }
            },
            None => None,
        };
        let eff_acp = params
            .acp
            .or_else(|| role_preset.as_ref().and_then(|r| r.acp.clone()));
        let eff_model = params
            .model
            .or_else(|| role_preset.as_ref().and_then(|r| r.model.clone()));
        let eff_effort = params
            .effort
            .or_else(|| role_preset.as_ref().and_then(|r| r.effort.clone()));
        let eff_mode = params
            .mode
            .or_else(|| role_preset.as_ref().and_then(|r| r.mode.clone()));
        let eff_permission = if params.readonly {
            WorkerPermissionPolicy::Readonly
        } else {
            params
                .permission
                .or_else(|| role_preset.as_ref().and_then(|r| r.permission))
                .unwrap_or(WorkerPermissionPolicy::Ask)
        };
        let eff_timeout = params
            .timeout_secs
            .or_else(|| role_preset.as_ref().and_then(|r| r.timeout_secs));
        let eff_oneshot = params.oneshot || role_preset.as_ref().is_some_and(|r| r.oneshot);
        let eff_worktree = params.worktree || role_preset.as_ref().is_some_and(|r| r.worktree);
        let eff_prompt = apply_role_prompt(
            role_preset
                .as_ref()
                .and_then(|r| r.system_prompt.as_deref()),
            params.prompt,
        );
        let eff_role = role_preset.as_ref().map(|r| r.name.clone());
        let eff_group = params
            .group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let eff_scope = params
            .scope
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        // 3. 解析 ACP 协议预设并分配唯一 Worker 标识
        let resolved_acp = resolve_acp_spec(eff_acp.as_deref(), &self.workers.default_acp_cmd);
        let (worker_id, default_name) = self.workers.alloc_worker_id();
        let worker_name = params
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| eff_role.as_ref().map(|r| format!("{r}-{worker_id}")))
            .unwrap_or(default_name);
        let slot_key = worker_slot_key(&worker_id);

        // 4. 若启用 `--worktree`，创建独立 Git Worktree 分支并切换 Worker 工作目录
        let (worktree_handle, effective_cwd) = if eff_worktree {
            match create_worktree(Path::new(&params.cwd), &worker_id, &worker_name) {
                Ok(handle) => {
                    let wt_cwd = handle.worktree_path.to_string_lossy().into_owned();
                    (Some(handle), wt_cwd)
                }
                Err(err) => {
                    let _ = reply.send(WorkerRpcResponse::Err {
                        message: format!("初始化隔离 Worktree 失败: {err:#}"),
                    });
                    return;
                }
            }
        } else {
            (None, params.cwd)
        };

        // 5. 拉起独立后端（内置内核进程内启动，外部 ACP 子进程隔离拉起；失败时回滚 worktree）
        let spawn_result = if resolved_acp.is_builtin {
            let parent_for_launch = (!parent_key.trim().is_empty()).then(|| parent_key.clone());
            self.workers.spawn_builtin_backend(
                effective_cwd.clone(),
                slot_key.clone(),
                parent_for_launch,
                next_depth,
            )
        } else {
            self.workers.spawn_backend(
                resolved_acp.program,
                resolved_acp.args,
                resolved_acp.env,
                resolved_acp.label.clone(),
                resolved_acp.raw_cmd.clone(),
                effective_cwd.clone(),
                slot_key.clone(),
                next_depth,
            )
        };
        let backend_id = match spawn_result {
            Ok(id) => id,
            Err(err) => {
                if let Some(handle) = worktree_handle {
                    remove_worktree(&handle);
                }
                let _ = reply.send(WorkerRpcResponse::Err {
                    message: format!("启动 Worker 后端失败: {err}"),
                });
                return;
            }
        };

        // 6. 在并行会话池中建立独立 Worker 槽位（首条任务排队等待 SessionReady 与模型配置生效）
        let mut queued_messages = VecDeque::new();
        let has_initial_prompt = eff_prompt.as_deref().is_some_and(|p| !p.trim().is_empty());
        if let Some(text) = eff_prompt.filter(|p| !p.trim().is_empty()) {
            queued_messages.push_back(QueuedMessage {
                text,
                images: Vec::new(),
                already_displayed: false,
                from_user: false,
            });
        }
        let fallback_model = eff_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "—".into());
        let meta = WorkerMeta {
            worker_id: worker_id.clone(),
            slot_key: slot_key.clone(),
            name: worker_name.clone(),
            parent_session_id: parent_key.clone(),
            acp_label: resolved_acp.label,
            acp_cmd: resolved_acp.raw_cmd,
            role: eff_role.clone(),
            group: eff_group.clone(),
            scope: eff_scope,
            requested_model: eff_model.filter(|s| !s.trim().is_empty()),
            requested_effort: eff_effort.filter(|s| !s.trim().is_empty()),
            requested_mode: eff_mode.filter(|s| !s.trim().is_empty()),
            permission_policy: eff_permission,
            timeout_secs: eff_timeout,
            oneshot: eff_oneshot,
            depth: next_depth,
            pending_config_acks: 0,
            closed: false,
            turns_completed: 0,
            consumed_turn: 0,
            turn_started_at: has_initial_prompt.then(Instant::now),
            last_duration_ms: None,
            tool_calls_count: 0,
            exit_reason: None,
            last_artifact_path: None,
            changed_files: Vec::new(),
            diff_stat: None,
            waiting_approval_since: None,
            approval_alerted: false,
            current_action: None,
            last_reply: None,
            last_error: None,
            recent_human_messages: Vec::new(),
        };
        let mut transcript = Transcript::new();
        transcript.title = Some(worker_name.clone());
        let slot = SessionSlot {
            session_id: String::new(),
            backend_id,
            worker: Some(meta),
            worktree: worktree_handle,
            active_bot: None,
            cwd: effective_cwd,
            transcript: transcript.into(),
            editor: InputEditor::new(),
            shell: None,
            pending_images: Vec::new(),
            image_seq: 0,
            config_options: Vec::new(),
            modes: Vec::new(),
            current_mode: "default".into(),
            fallback_model_name: fallback_model,
            background: BackgroundTracker::default(),
            subagents: self.subagents.fresh_with_same_root(),
            todo_call_ids: HashSet::new(),
            todo_bar_expanded: !self.todos_compact,
            busy: false,
            queued_messages,
            in_flight_prompts: Vec::new(),
            async_turn_last_event: None,
            async_turn_saw_usage: false,
            connecting: true,
            pending_resume: None,
            scroll: 0,
            auto_follow: true,
            permission: None,
            elicitation: None,
            current_goal: None,
            has_unread_done: false,
            last_activity_at: Instant::now(),
            updated_at: chrono::Utc::now().to_rfc3339(),
        };
        self.parallel_sessions.insert(slot_key.clone(), slot);
        append_timeline_event(
            &self.workers.runs_root,
            &WorkerTimelineEvent {
                ts: chrono::Utc::now().to_rfc3339(),
                run_id: self.workers.run_id.clone(),
                event: "spawn".into(),
                worker_id: worker_id.clone(),
                name: worker_name.clone(),
                parent_session_id: parent_key,
                group: eff_group,
                role: eff_role,
                duration_ms: None,
                exit_reason: None,
                detail: None,
            },
        );
        self.toast(format!("已创建 Worker：{worker_name} ({worker_id})"), false);

        if params.wait {
            self.workers
                .wait_replies
                .entry(worker_id)
                .or_default()
                .push(reply);
        } else {
            let summary = self.worker_summary_for_key(&slot_key, false).map(Box::new);
            let _ = reply.send(WorkerRpcResponse::Ok {
                message: format!("已创建 Worker {worker_id} ({worker_name})"),
                worker: summary,
                workers: Vec::new(),
                reply: None,
                capabilities: None,
            });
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
