//! 【Worker 编排】【单 Actor 编排循环】串行化处理来自内置内核工具、GUI 宿主与外部控制面的
//! Worker 生命周期指令（`spawn`/`send`/`wait`/`backends`/`merge`/`list`/`status`/`cancel`/`close`），
//! 并统一收敛多后端事件流与超时巡检。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot};

use crate::acp::{AcpEvent, resolve_acp_spec};
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::personal::{
    ENV_SAI_BOT_ID, ENV_SAI_WORKER_ID, ENV_SAI_WORKER_NAME, build_worker_protocol_instruction,
    extract_bot_id_from_session_key,
};
use crate::worker::artifacts::{WorkerTimelineEvent, append_timeline_event, new_run_id};
use crate::worker::backends::inspect_capabilities;
use crate::worker::bridge::WorkerHostBridge;
use crate::worker::roles::{apply_role_prompt, resolve_role_preset};
use crate::worker::worktree::{create_worktree_in_root, remove_worktree};
use crate::worker::{
    ENV_CALLER_SESSION, ENV_WORKER_DEPTH, WorkerPermissionPolicy, WorkerRpcRequest,
    WorkerRpcResponse, WorkerSummary,
};

use super::session_convert::{DetachedWorkerTransfer, SessionRegistryBridge};
use super::state::{ManagedWorker, PendingWaiter, WorkerDetailSnapshot};
use super::{
    RuntimeCmd, WorkerBackendFactory, WorkerRuntimeConfig, WorkerRuntimeEvent,
    default_backend_factory,
};

/// 后台 Actor 内部状态（仅在单个异步任务内独占可变访问，无跨线程锁竞争）。
pub(super) struct WorkerActorState {
    pub default_acp_cmd: String,
    pub max_workers: usize,
    pub max_depth: usize,
    pub base_launch: BuiltinLaunchConfig,
    pub runs_root: PathBuf,
    pub worktrees_root: PathBuf,
    pub run_id: String,
    pub backend_factory: WorkerBackendFactory,
    pub on_event: Option<Arc<dyn Fn(WorkerRuntimeEvent) + Send + Sync>>,
    pub session_bridge: Option<Arc<dyn SessionRegistryBridge>>,
    pub snapshots: Arc<RwLock<Vec<WorkerDetailSnapshot>>>,
    pub self_bridge: Arc<dyn WorkerHostBridge>,
    pub backend_ev_tx: mpsc::UnboundedSender<(String, AcpEvent)>,
    pub workers: HashMap<String, ManagedWorker>,
    /// 已脱离编排的 Worker 事件路由表（`worker_id -> detached_session_id`），保证脱离后仍持续回推 `AcpEvent`
    pub detached_event_routes: HashMap<String, String>,
    pub order: Vec<String>,
    pub next_worker_seq: u64,
    pub next_prompt_id: u64,
    pub waiters: Vec<PendingWaiter>,
    /// 是否存在尚未合并推送的流式 Worker 快照变更
    pub snapshots_dirty: bool,
    /// 最近一次实际发布快照的时间戳（用于合并高频流式事件）
    pub last_snapshot_publish: Instant,
}

/// 【Worker 编排】【运行后台 Actor】驱动命令通道、后端事件通道与周期超时巡检。
pub(super) async fn run_worker_actor(
    config: WorkerRuntimeConfig,
    mut cmd_rx: mpsc::UnboundedReceiver<RuntimeCmd>,
    snapshots: Arc<RwLock<Vec<WorkerDetailSnapshot>>>,
    self_bridge: Arc<dyn WorkerHostBridge>,
) {
    let (backend_ev_tx, mut backend_ev_rx) = mpsc::unbounded_channel::<(String, AcpEvent)>();
    let runs_root = config
        .runs_root
        .unwrap_or_else(crate::paths::worker_runs_dir);
    let worktrees_root = config
        .worktrees_root
        .unwrap_or_else(crate::paths::worker_worktrees_dir);
    let backend_factory = config
        .backend_factory
        .unwrap_or_else(|| Arc::new(default_backend_factory));

    let mut state = WorkerActorState {
        default_acp_cmd: config.default_acp_cmd,
        max_workers: config.max_workers.max(1),
        max_depth: config.max_depth.max(1),
        base_launch: config.launch,
        runs_root,
        worktrees_root,
        run_id: new_run_id(),
        backend_factory,
        on_event: config.on_event,
        session_bridge: config.session_bridge,
        snapshots,
        self_bridge,
        backend_ev_tx,
        workers: HashMap::new(),
        detached_event_routes: HashMap::new(),
        order: Vec::new(),
        next_worker_seq: 0,
        next_prompt_id: 0,
        waiters: Vec::new(),
        snapshots_dirty: false,
        last_snapshot_publish: Instant::now() - Duration::from_secs(1),
    };

    let mut tick = tokio::time::interval(Duration::from_millis(80));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_timeout_check = Instant::now();

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(RuntimeCmd::Rpc { request, reply }) => {
                        state.handle_rpc(*request, reply);
                    }
                    Some(RuntimeCmd::AnswerPermission { worker_id, rpc_id, option_id }) => {
                        state.handle_answer_permission(&worker_id, rpc_id, option_id);
                    }
                    Some(RuntimeCmd::UpdateLaunch(launch)) => {
                        state.base_launch = *launch;
                    }
                    Some(RuntimeCmd::Shutdown) | None => {
                        state.shutdown_all().await;
                        break;
                    }
                }
            }
            Some((wid, ev)) = backend_ev_rx.recv() => {
                state.handle_backend_event(&wid, ev);
            }
            _ = tick.tick() => {
                if state.snapshots_dirty {
                    state.publish_snapshots();
                }
                if last_timeout_check.elapsed() >= Duration::from_millis(240) {
                    last_timeout_check = Instant::now();
                    state.tick_timeouts_and_waiters();
                }
            }
        }
    }
}

impl WorkerActorState {
    /// 向宿主回调推送运行时事件。
    pub(super) fn emit_event(&self, ev: WorkerRuntimeEvent) {
        if let Some(cb) = &self.on_event {
            (cb)(ev);
        }
    }

    /// 将指定 Worker 标记为快照脏，并按 80ms 合并节拍节流推送高频流式增量。
    pub(super) fn mark_worker_snapshot_dirty(&mut self, worker_id: &str, immediate: bool) {
        if let Some(w) = self.workers.get_mut(worker_id) {
            w.snapshot_dirty = true;
        }
        self.snapshots_dirty = true;
        if immediate || self.last_snapshot_publish.elapsed() >= Duration::from_millis(80) {
            self.publish_snapshots();
        }
    }

    /// 将当前全部 Worker 投影刷新至共享快照槽位，并通知宿主重绘（未变更 Worker 仅 O(1) 复用缓存快照）。
    pub(super) fn publish_snapshots(&mut self) {
        let mut list = Vec::with_capacity(self.order.len());
        for id in &self.order {
            if let Some(w) = self.workers.get_mut(id) {
                list.push(w.detail_snapshot_cached());
            }
        }
        self.snapshots_dirty = false;
        self.last_snapshot_publish = Instant::now();
        if let Ok(mut guard) = self.snapshots.write() {
            *guard = list.clone();
        }
        self.emit_event(WorkerRuntimeEvent::SnapshotsChanged(list));
    }

    /// 统计当前仍存活的 Worker 数量。
    fn count_alive(&self) -> usize {
        self.workers.values().filter(|w| w.is_alive()).count()
    }

    /// 按 `worker_id`、名称或 `slot_key` 查找托管 Worker 短 ID。
    pub(super) fn resolve_target_id(&self, target: &str) -> Option<String> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return None;
        }
        if self.workers.contains_key(trimmed) {
            return Some(trimmed.to_string());
        }
        let lower = trimmed.to_ascii_lowercase();
        self.order
            .iter()
            .find(|id| {
                self.workers.get(*id).is_some_and(|w| {
                    w.worker_id.eq_ignore_ascii_case(&lower)
                        || w.name.eq_ignore_ascii_case(&lower)
                        || w.slot_key.eq_ignore_ascii_case(&lower)
                        || w.session_id
                            .as_deref()
                            .is_some_and(|s| s.eq_ignore_ascii_case(&lower))
                })
            })
            .cloned()
    }

    /// 分发标准化 `WorkerRpcRequest`。
    fn handle_rpc(&mut self, request: WorkerRpcRequest, reply: oneshot::Sender<WorkerRpcResponse>) {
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
                self.handle_spawn(
                    SpawnArgs {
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
                self.handle_send(&target, prompt, timeout_secs, wait, reply);
            }
            WorkerRpcRequest::Wait {
                targets,
                group,
                timeout_secs,
            } => {
                self.handle_wait(targets, group, timeout_secs, reply);
            }
            WorkerRpcRequest::Backends => {
                let cap = inspect_capabilities(
                    &self.default_acp_cmd,
                    self.count_alive(),
                    self.max_workers,
                    self.max_depth,
                );
                let _ = reply.send(WorkerRpcResponse::Ok {
                    message: "本机 ACP Worker 能力快照".into(),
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
                let resp = self.handle_merge(&target, squash, keep);
                self.publish_snapshots();
                let _ = reply.send(resp);
            }
            WorkerRpcRequest::List => {
                let workers: Vec<WorkerSummary> = self
                    .order
                    .iter()
                    .filter_map(|id| self.workers.get(id).map(|w| w.to_summary(false)))
                    .collect();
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
                let resp = match self
                    .resolve_target_id(&target)
                    .and_then(|id| self.workers.get(&id))
                {
                    Some(w) => {
                        let summary = w.to_summary(include_last);
                        let last = summary.last_reply.clone();
                        WorkerRpcResponse::Ok {
                            message: format!(
                                "Worker `{}` ({}) 状态: {}",
                                summary.name, summary.worker_id, summary.status
                            ),
                            worker: Some(Box::new(summary)),
                            workers: Vec::new(),
                            reply: last,
                            capabilities: None,
                        }
                    }
                    None => WorkerRpcResponse::Err {
                        message: format!("未找到 Worker: {target}"),
                    },
                };
                let _ = reply.send(resp);
            }
            WorkerRpcRequest::Cancel { target } => {
                let resp = self.handle_cancel(&target);
                self.publish_snapshots();
                self.flush_waiters();
                let _ = reply.send(resp);
            }
            WorkerRpcRequest::Close { target, all } => {
                let resp = self.handle_close(target.as_deref(), all);
                self.publish_snapshots();
                self.flush_waiters();
                let _ = reply.send(resp);
            }
            WorkerRpcRequest::Sessions => {
                let resp = match &self.session_bridge {
                    Some(bridge) => {
                        let sessions = bridge.list_live_sessions();
                        let msg = if sessions.is_empty() {
                            "当前没有其他在线普通会话".into()
                        } else {
                            format!("发现 {} 个在线会话", sessions.len())
                        };
                        WorkerRpcResponse::Sessions {
                            message: msg,
                            sessions,
                        }
                    }
                    None => WorkerRpcResponse::Sessions {
                        message: "当前宿主未挂载活跃会话桥接".into(),
                        sessions: Vec::new(),
                    },
                };
                let _ = reply.send(resp);
            }
            req @ WorkerRpcRequest::Attach { .. } => {
                let resp = match &self.session_bridge {
                    Some(bridge) => bridge.attach_session(req),
                    None => WorkerRpcResponse::Err {
                        message: "当前无头运行时未挂载活跃会话桥接，暂不支持 attach".into(),
                    },
                };
                let _ = reply.send(resp);
            }
            WorkerRpcRequest::Detach { target } => {
                let resp = self.handle_detach(target.as_deref());
                self.publish_snapshots();
                self.flush_waiters();
                let _ = reply.send(resp);
            }
        }
    }

    /// 【Worker 编排】【Worker 脱离为独立会话】保留后端进程、上下文与 Worktree 并移交宿主会话池。
    fn handle_detach(&mut self, target: Option<&str>) -> WorkerRpcResponse {
        let Some(bridge) = self.session_bridge.clone() else {
            return WorkerRpcResponse::Err {
                message: "当前无头运行时未挂载活跃会话桥接，暂不支持 detach".into(),
            };
        };
        // 1. 解析目标 Worker（未指定时默认选择最近创建的一个存活 Worker）
        let wid = match target.map(str::trim).filter(|s| !s.is_empty()) {
            Some(t) => match self.resolve_target_id(t) {
                Some(id) => id,
                None => {
                    return WorkerRpcResponse::Err {
                        message: format!("未找到待脱离的 Worker: {t}"),
                    };
                }
            },
            None => match self
                .order
                .iter()
                .rev()
                .find(|id| self.workers.get(*id).is_some_and(ManagedWorker::is_alive))
                .cloned()
            {
                Some(id) => id,
                None => {
                    return WorkerRpcResponse::Err {
                        message: "当前没有可脱离的存活 Worker".into(),
                    };
                }
            },
        };
        let Some(existing) = self.workers.get(&wid) else {
            return WorkerRpcResponse::Err {
                message: format!("未找到 Worker: {wid}"),
            };
        };
        if existing.connecting {
            return WorkerRpcResponse::Err {
                message: format!("Worker `{}` ({wid}) 尚在握手连接中，请稍后再执行 detach", existing.name),
            };
        }
        // 2. 从编排池移除并保留后端与 Worktree（严禁销毁隔离分支），移交给宿主会话池
        let Some(mut w) = self.workers.remove(&wid) else {
            return WorkerRpcResponse::Err {
                message: format!("移除 Worker `{wid}` 失败"),
            };
        };
        self.order.retain(|id| id != &wid);
        let summary = w.to_summary(false);
        let (wt_path, wt_branch) = match w.worktree.take() {
            Some(wt) => (Some(wt.worktree_path), Some(wt.branch)),
            None => (None, None),
        };
        let detached_sid = w
            .session_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("detached-{}", w.worker_id));
        let transfer = DetachedWorkerTransfer {
            worker_id: w.worker_id.clone(),
            name: w.name.clone(),
            session_id: Some(detached_sid.clone()),
            parent_session_id: (!w.parent_session_id.trim().is_empty())
                .then(|| w.parent_session_id.clone()),
            backend: w.acp.clone(),
            cwd: w.cwd.clone(),
            worktree_path: wt_path,
            worktree_branch: wt_branch,
            handle: w.handle.take(),
            transcript: w.transcript,
        };
        match bridge.register_detached_session(transfer) {
            Ok(msg) => {
                self.detached_event_routes.insert(wid, detached_sid);
                WorkerRpcResponse::Ok {
                    message: msg,
                    worker: Some(Box::new(summary)),
                    workers: Vec::new(),
                    reply: None,
                    capabilities: None,
                }
            }
            Err(err) => WorkerRpcResponse::Err { message: err },
        }
    }

    /// 【Worker 编排】【派生新 Worker】校验配额、合并角色模板、可选创建 Worktree 并启动底层后端。
    fn handle_spawn(&mut self, args: SpawnArgs, reply: oneshot::Sender<WorkerRpcResponse>) {
        // 1. 校验嵌套派生深度与并发存活上限
        let next_depth = args.caller_depth.saturating_add(1);
        if next_depth > self.max_depth {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!(
                    "超过 Worker 最大嵌套派生深度限制（max_depth={}）",
                    self.max_depth
                ),
            });
            return;
        }
        if self.count_alive() >= self.max_workers {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!(
                    "存活 Worker 数量已达上限（max_workers={}），请先 close 已完成的 Worker",
                    self.max_workers
                ),
            });
            return;
        }

        // 2. 解析角色模板并与显式参数合并（显式参数优先）
        let role_preset = match args.role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(role_name) => match resolve_role_preset(role_name, None) {
                Ok(preset) => Some(preset),
                Err(err) => {
                    let _ = reply.send(WorkerRpcResponse::Err { message: err });
                    return;
                }
            },
            None => None,
        };
        let eff_acp = args
            .acp
            .or_else(|| role_preset.as_ref().and_then(|r| r.acp.clone()));
        let eff_model = args
            .model
            .or_else(|| role_preset.as_ref().and_then(|r| r.model.clone()));
        let eff_effort = args
            .effort
            .or_else(|| role_preset.as_ref().and_then(|r| r.effort.clone()));
        let eff_mode = args
            .mode
            .or_else(|| role_preset.as_ref().and_then(|r| r.mode.clone()));
        let eff_timeout = args
            .timeout_secs
            .or_else(|| role_preset.as_ref().and_then(|r| r.timeout_secs));
        let eff_oneshot = args.oneshot || role_preset.as_ref().is_some_and(|r| r.oneshot);
        let eff_worktree = args.worktree || role_preset.as_ref().is_some_and(|r| r.worktree);
        let eff_permission = if args.readonly {
            WorkerPermissionPolicy::Readonly
        } else {
            args.permission
                .or_else(|| role_preset.as_ref().and_then(|r| r.permission))
                .unwrap_or(WorkerPermissionPolicy::Ask)
        };
        let eff_prompt = apply_role_prompt(
            role_preset.as_ref().and_then(|r| r.system_prompt.as_deref()),
            args.prompt,
        );

        // 3. 分配 ID、解析后端规格并按需创建隔离 Git Worktree
        self.next_worker_seq += 1;
        let worker_id = format!("w-{}", self.next_worker_seq);
        let worker_name = args
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| role_preset.as_ref().map(|r| format!("{}-{}", r.name, self.next_worker_seq)))
            .unwrap_or_else(|| worker_id.clone());

        let spec = resolve_acp_spec(eff_acp.as_deref(), &self.default_acp_cmd);
        let worktree = if eff_worktree {
            match create_worktree_in_root(
                Path::new(&args.cwd),
                &self.worktrees_root,
                &worker_id,
                &worker_name,
            ) {
                Ok(wt) => Some(wt),
                Err(err) => {
                    let _ = reply.send(WorkerRpcResponse::Err {
                        message: format!("创建隔离 Worktree 失败: {err}"),
                    });
                    return;
                }
            }
        } else {
            None
        };
        let run_cwd = worktree
            .as_ref()
            .map(|wt| wt.worktree_path.to_string_lossy().into_owned())
            .unwrap_or_else(|| args.cwd.clone());

        // 4. 组装子后端启动配置与异步事件转发通道
        let mut child_launch = self.base_launch.clone();
        child_launch.ephemeral = true;
        child_launch.worker_bridge = Some(Arc::clone(&self.self_bridge));
        child_launch.worker_depth = next_depth;
        if let Some(m) = &eff_model {
            child_launch.model = Some(m.clone());
        }
        if let Some(mode_str) = &eff_mode
            && let Some(parsed) = crate::kernel::agent::hooks::ExecutionMode::parse(mode_str)
        {
            child_launch.default_mode = Some(parsed);
        }
        let parent_sid = args.parent_session_id.clone().unwrap_or_default();
        let parent_bot_id = extract_bot_id_from_session_key(&parent_sid);
        child_launch.parent_session_id =
            (!parent_sid.trim().is_empty()).then(|| parent_sid.clone());
        let mut extra_env = vec![
            (ENV_WORKER_DEPTH.to_string(), next_depth.to_string()),
            (ENV_CALLER_SESSION.to_string(), parent_sid.clone()),
            (ENV_SAI_WORKER_ID.to_string(), worker_id.clone()),
            (ENV_SAI_WORKER_NAME.to_string(), worker_name.clone()),
        ];
        if let Some(bid) = &parent_bot_id {
            extra_env.push((ENV_SAI_BOT_ID.to_string(), bid.clone()));
        }

        // 外部 ACP（如 agy / codex / claude）作为 Bot Worker 启动时一次性注入 sai CLI 通信规范
        let eff_prompt = if !spec.is_builtin
            && let Some(bid) = &parent_bot_id
        {
            match eff_prompt {
                Some(p) => {
                    let proto = build_worker_protocol_instruction(
                        bid,
                        &worker_id,
                        &worker_name,
                        &spec.label,
                        args.role.as_deref(),
                        false,
                    );
                    Some(format!("{proto}\n\n{p}"))
                }
                None => Some(build_worker_protocol_instruction(
                    bid,
                    &worker_id,
                    &worker_name,
                    &spec.label,
                    args.role.as_deref(),
                    true,
                )),
            }
        } else {
            eff_prompt
        };

        let (raw_ev_tx, mut raw_ev_rx) = mpsc::unbounded_channel::<AcpEvent>();
        let handle = match (self.backend_factory)(
            &spec,
            run_cwd.clone(),
            extra_env,
            child_launch,
            raw_ev_tx,
        ) {
            Ok(h) => h,
            Err(err) => {
                if let Some(wt) = worktree {
                    remove_worktree(&wt);
                }
                let _ = reply.send(WorkerRpcResponse::Err {
                    message: format!("启动 Worker 后端 `{}` 失败: {err}", spec.raw_cmd),
                });
                return;
            }
        };

        let fwd_tx = self.backend_ev_tx.clone();
        let fwd_wid = worker_id.clone();
        tokio::spawn(async move {
            while let Some(ev) = raw_ev_rx.recv().await {
                if fwd_tx.send((fwd_wid.clone(), ev)).is_err() {
                    break;
                }
            }
        });

        let wait_enabled = args.wait && eff_prompt.is_some();
        let managed = ManagedWorker::new_starting(
            worker_id.clone(),
            worker_name.clone(),
            spec.label.clone(),
            spec.raw_cmd.clone(),
            run_cwd,
            parent_sid.clone(),
            eff_permission,
            eff_oneshot,
            next_depth,
            args.role.clone(),
            args.group.clone(),
            args.scope,
            worktree,
            eff_timeout,
            eff_prompt,
            eff_model,
            eff_effort,
            eff_mode,
            handle,
        );
        let summary = managed.to_summary(false);
        self.workers.insert(worker_id.clone(), managed);
        self.order.push(worker_id.clone());

        append_timeline_event(
            &self.runs_root,
            &WorkerTimelineEvent {
                ts: chrono::Utc::now().to_rfc3339(),
                run_id: self.run_id.clone(),
                event: "spawned".into(),
                worker_id: worker_id.clone(),
                name: worker_name.clone(),
                parent_session_id: parent_sid,
                group: args.group,
                role: args.role,
                duration_ms: None,
                exit_reason: None,
                detail: Some(spec.raw_cmd),
            },
        );
        self.publish_snapshots();

        if wait_enabled {
            let secs = eff_timeout.unwrap_or(600).max(1);
            self.waiters.push(PendingWaiter {
                targets: vec![worker_id.clone()],
                single_target: Some(worker_id),
                deadline: Instant::now() + Duration::from_secs(secs),
                reply,
            });
        } else {
            let _ = reply.send(WorkerRpcResponse::Ok {
                message: format!(
                    "已启动 Worker `{}` ({}) [{}]",
                    summary.name, summary.worker_id, summary.acp
                ),
                worker: Some(Box::new(summary)),
                workers: Vec::new(),
                reply: None,
                capabilities: None,
            });
        }
    }
}

/// `handle_spawn` 的聚合入参结构体，避免超长函数参数列表。
struct SpawnArgs {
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
