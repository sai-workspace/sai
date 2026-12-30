//! 【共享服务】【常驻会话】连接共享执行器和有序事件状态，任何客户端都不能通过断开来关闭内核。
use super::{connection::Peer, projection::State, *};
use sai_core::worker::runtime::{WorkerRuntimeConfig, WorkerRuntimeEvent, WorkerRuntimeHandle};
use sai_core::{
    BuiltinLaunchConfig,
    acp::{AcpCommand as C, AcpEvent as E, BackendHandle, SessionUpdate as U, ToolImage},
};
use serde_json::Value;
use std::time::Instant;

pub(crate) struct Live {
    pub id: String,
    pub builtin: bool,
    pub root: PathBuf,
    pub(super) cwd: String,
    pub(super) backend: String,
    pub(super) hub: Arc<SessionHub>,
    pub(super) state: Mutex<State>,
    handle: BackendHandle,
    pub(super) workers: WorkerRuntimeHandle,
}
impl Drop for Live {
    /// 【共享服务】【释放执行器】仅服务端释放最后一个引用时回收子任务，无返回值。
    fn drop(&mut self) {
        self.workers.shutdown_all();
    }
}
impl Live {
    /// 【共享服务】【启动会话】按 spec、launch、root 和 cwd 建立内核或外部 ACP；target 存在时只加载一次历史。
    pub(super) async fn start(
        hub: Arc<SessionHub>,
        spec: &ResolvedAcpSpec,
        mut launch: BuiltinLaunchConfig,
        root: PathBuf,
        cwd: String,
        target: Option<String>,
    ) -> Result<Arc<Self>> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut child = launch.clone();
        child.resume_seed = None;
        child.resume_override = None;
        child.default_bot_id = None;
        // 1. 【共享服务】【子任务隔离】每个父会话持有独立运行时，不挂载其他会话的控制接口
        let (changes, updates) = watch::channel(());
        let workers = WorkerRuntimeHandle::spawn(WorkerRuntimeConfig {
            launch: child,
            on_event: Some(Arc::new(move |event| {
                if matches!(event, WorkerRuntimeEvent::SnapshotsChanged(_)) {
                    changes.send_replace(());
                }
            })),
            ..Default::default()
        });
        let bound = launch.default_bot_id.is_some();
        launch.worker_bridge = Some(Arc::new(workers.clone()));
        launch.report_background_turns = true;
        let mut starting = Starting {
            workers: Some(workers),
        };
        let handle = if spec.is_builtin {
            BackendHandle::spawn_builtin(cwd.clone(), vec![], launch, tx)?
        } else {
            BackendHandle::spawn_external_with_env(
                spec.program.clone(),
                spec.args.clone(),
                cwd.clone(),
                spec.env.clone(),
                tx,
            )?
        };
        let mut history = Vec::new();
        let ready = loop {
            match rx.recv().await.context("内核在会话启动期间退出")? {
                E::Initialized { .. } => handle.send(match target.clone() {
                    Some(session_id) => C::LoadSession {
                        session_id,
                        cwd: cwd.clone(),
                    },
                    None => C::NewSession { cwd: cwd.clone() },
                }),
                ev @ E::SessionReady { .. } => break ev,
                E::Disconnected(msg) | E::Error(msg) => anyhow::bail!("{msg}"),
                other => history.push(other),
            }
        };
        let E::SessionReady { session_id, .. } = &ready else {
            unreachable!()
        };
        let id = session_id.clone();
        ensure!(
            !id.is_empty()
                && !id.starts_with("bot_")
                && target.as_ref().is_none_or(|expected| *expected == id),
            "会话标识与请求不一致"
        );
        let summary = SessionSummary {
            session_id: id.clone(),
            cwd: cwd.clone(),
            title: String::new(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            backend: spec.label.clone(),
            parent_session_id: None,
        };
        let live = Arc::new(Self {
            id,
            builtin: spec.is_builtin,
            backend: spec.label.clone(),
            root,
            cwd,
            hub,
            handle,
            workers: starting.workers.take().expect("已启动运行时"),
            state: Mutex::new(State::new(summary, ready, bound)),
        });
        // 2. 【共享服务】【初始化投影】先重建历史，再统一发布；重复编号不能污染已有网页会话
        {
            let mut state = locked(&live.state);
            for ev in history {
                if matches!(ev, E::PermissionRequested(_) | E::ElicitationRequested(_)) {
                    state.register(ev);
                } else {
                    state.record(Arc::new(ev));
                }
            }
        }
        live.publish()?;
        live.watch_workers(updates);
        let weak = Arc::downgrade(&live);
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                let Some(live) = weak.upgrade() else { break };
                let closed = matches!(ev, E::Disconnected(_));
                live.event(ev);
                if closed {
                    return;
                }
            }
            if let Some(live) = weak.upgrade() {
                live.event(E::Disconnected(
                    "执行器已退出，请重新连接并核对执行结果".into(),
                ));
            }
        });
        Ok(live)
    }
    /// 【共享服务】【校验归属】复核历史根目录和后端规格，返回是否可复用，绝不覆盖原会话的授权或模型配置。
    pub(super) fn check_scope(&self, root: &Path, spec: &ResolvedAcpSpec) -> Result<()> {
        ensure!(
            root == self.root && spec.is_builtin == self.builtin && self.backend == spec.label,
            "会话属于不同档案或后端"
        );
        ensure!(
            !locked(&self.state).closed,
            "后端连接已中断，请核实执行状态后恢复"
        );
        Ok(())
    }
    /// 【共享服务】【状态查询】无参数，返回本会话实时状态。
    pub(super) fn status(&self) -> LiveSession {
        locked(&self.state).status()
    }
    /// 【共享服务】【有效内容】无参数，返回是否已产生可恢复的会话内容。
    pub(super) fn has_content(&self) -> bool {
        locked(&self.state).history.iter().any(|ev| {
            matches!(
                &**ev,
                E::Update {
                    update: U::UserMessageChunk { .. }
                        | U::SessionTitle(_)
                        | U::GoalUpdated(Some(_)),
                    ..
                }
            )
        })
    }
    /// 【共享服务】【空闲判定】仅允许清理不可执行的断线后端或无人订阅且从未提交输入的空白会话。
    pub(super) fn expired(&self) -> bool {
        let s = locked(&self.state);
        s.peers.is_empty()
            && !s.goal
            && !self.hub.has_web_subscribers(&self.id)
            && s.active.is_empty()
            && s.requests.is_empty()
            && s.side.is_empty()
            && s.status().workers == 0
            && (s.closed
                || (s.touched.elapsed() > Duration::from_secs(300)
                    && s.history.iter().all(|e| {
                        matches!(
                            &**e,
                            E::Update {
                                update: U::AvailableCommands(_),
                                ..
                            }
                        )
                    })))
    }
    /// 【共享服务】【原子订阅】在同一把锁内向 peer 发送现有快照并加入后续广播队列，existing 表示重新接管。
    pub(super) fn attach(&self, peer: Peer, existing: bool) {
        let mut state = locked(&self.state);
        peer.send(state.snapshot(existing, peer.id));
        state.peers.insert(peer.id, peer);
    }
    /// 【共享服务】【断开】移除编号为 id 的连接，不清空会话或请求。
    pub(super) fn detach(&self, id: u64) {
        let mut state = locked(&self.state);
        state.peers.remove(&id);
        state.touched = Instant::now();
    }
    /// 【共享服务】【裁决路由】返回外部编号 rpc 是否仍在当前会话等待处理。
    pub(super) fn pending(&self, rpc: &Value) -> bool {
        locked(&self.state).requests.contains_key(rpc)
    }
    /// 【共享服务】【手动取消】仅取消当前会话的回合，无返回值。
    pub(crate) fn interrupt(&self) -> Result<()> {
        self.send(
            0,
            C::Cancel {
                session_id: self.id.clone(),
            },
        )
    }
    /// 【共享服务】【结束会话】由服务关闭流程调用，停止会话与托管子任务。
    pub(super) async fn shutdown(&self) {
        locked(&self.state).closed = true;
        self.unmirror();
        tokio::join!(self.workers.shutdown_and_wait(), self.handle.shutdown());
    }
    /// 【共享服务】【派发命令】按连接 owner 校正命令 cmd 的局部编号，记录在途状态，返回受理结果。
    pub(super) fn send(&self, owner: u64, mut cmd: C) -> Result<()> {
        let mut state = locked(&self.state);
        ensure!(!state.closed, "会话后端已退出");
        match &mut cmd {
            C::Prompt {
                prompt_id,
                text,
                images,
                ..
            } => {
                ensure!(
                    owner == 0 || (1..(1 << 61)).contains(prompt_id),
                    "客户端回合编号无效"
                );
                let id = next();
                state.active.insert(id, (owner, *prompt_id));
                *prompt_id = id;
                let echo = Arc::new(E::Update {
                    session_id: self.id.clone(),
                    update: U::UserMessageChunk {
                        sent_at_ms: Some(chrono::Utc::now().timestamp_millis()),
                        text: text.clone(),
                        images: images
                            .iter()
                            .map(|img| ToolImage {
                                path: None,
                                mime_type: Some(img.mime_type.clone()),
                                base64_data: Some(img.base64_data.clone()),
                            })
                            .collect(),
                    },
                });
                self.hub.ingest_host_user_prompt(
                    "app-server",
                    "app-server",
                    &self.id,
                    &self.backend,
                    &self.cwd,
                    text.clone(),
                    images.iter().map(|i| i.mime_type.clone()).collect(),
                );
                state.broadcast(echo.clone(), owner);
                state.record(echo);
                state.broadcast(
                    Arc::new(E::TurnJoined {
                        session_id: self.id.clone(),
                        prompt_id: id,
                    }),
                    owner,
                );
            }
            C::AnswerPermission { .. } | C::AnswerElicitation { .. } => {
                let (id, form) = state.claim(&mut cmd)?;
                self.resolved(&state, id, form);
            }
            C::Cancel { .. } => self.clear_requests(&mut state),
            C::SetMode { mode_id, .. } => state.validate_mode(mode_id)?,
            C::SetConfigOption {
                config_id, value, ..
            } if config_id == "mode" => {
                state.validate_mode(value)?;
            }
            C::AskBtw { btw_id, .. } => {
                let id = next();
                state.side.insert(id, (owner, *btw_id));
                *btw_id = id;
            }
            C::CancelBtw { btw_id, .. } => {
                *btw_id = state
                    .side
                    .iter()
                    .find_map(|(&k, &pair)| (pair == (owner, *btw_id)).then_some(k))
                    .context("旁路请求已结束")?;
            }
            C::SetConfigOption {
                config_id, value, ..
            } if config_id == "__bind_bot__" && !value.is_empty() => state.bot_bound = true,
            _ => {}
        }
        self.handle.send(cmd);
        Ok(())
    }
    /// 【共享服务】【收回请求】移除本轮剩余审批，通知所有订阅者，不等同于批准操作。
    fn clear_requests(&self, state: &mut State) {
        for (id, (_, ev)) in std::mem::take(&mut state.requests) {
            self.resolved(state, id, matches!(&*ev, E::ElicitationRequested(_)));
        }
    }
    /// 【共享服务】【内核事件】将 ev 的回合编号映射回来源连接，旁观连接沿用服务端编号。
    pub(super) fn event(&self, mut ev: E) {
        let mut s = locked(&self.state);
        if s.closed {
            return;
        }
        // 1. 【共享服务】【配置归属】会话连接可同时订阅多个后端，配置事件必须携带所属会话编号
        if let E::ConfigUpdated(opts) = ev {
            ev = E::Update {
                session_id: self.id.clone(),
                update: U::ConfigOptions(opts),
            };
        }
        let mut except = 0;
        match &mut ev {
            E::TurnJoined { prompt_id, .. } => {
                s.active.insert(*prompt_id, (0, *prompt_id));
            }
            E::PromptFinished { prompt_id, .. } | E::PromptRejected { prompt_id, .. } => {
                let id = *prompt_id;
                if let Some((owner, local)) = s.active.remove(&id) {
                    s.prediction = Some((id, owner, local));
                    if let Some(peer) = s.peers.get(&owner) {
                        except = owner;
                        let complete = match &ev {
                            E::PromptFinished {
                                stop_reason, usage, ..
                            } => E::PromptFinished {
                                prompt_id: local,
                                stop_reason: stop_reason.clone(),
                                usage: usage.clone(),
                            },
                            E::PromptRejected { message, .. } => E::PromptRejected {
                                prompt_id: local,
                                message: message.clone(),
                            },
                            _ => unreachable!(),
                        };
                        peer.send(vec![Arc::new(complete)]);
                    }
                }
                if s.active.is_empty() {
                    self.clear_requests(&mut s);
                }
            }
            E::PermissionRequested(_) | E::ElicitationRequested(_) => {
                let event = s.register(ev);
                self.mirror(&event);
                s.broadcast(event, 0);
                return;
            }
            E::PermissionResolved { rpc_id, .. } => {
                let Some(id) = s
                    .requests
                    .iter()
                    .find_map(|(id, (raw, _))| (raw == rpc_id).then(|| id.clone()))
                else {
                    return;
                };
                if let Some((_, request)) = s.requests.remove(&id) {
                    self.resolved(&s, id, matches!(&*request, E::ElicitationRequested(_)));
                }
                return;
            }
            E::Update {
                update: U::InputPrediction { prompt_id, .. },
                ..
            } => {
                if let Some((id, owner, local)) = s.prediction
                    && id == *prompt_id
                    && let Some(peer) = s.peers.get(&owner)
                {
                    *prompt_id = local;
                    peer.send(vec![Arc::new(ev)]);
                }
                return;
            }
            E::BtwFinished { .. } | E::BtwDelta { .. } => {
                let finished = matches!(ev, E::BtwFinished { .. });
                if let E::BtwFinished { btw_id, .. } | E::BtwDelta { btw_id, .. } = &mut ev
                    && let Some(&(owner, local)) = s.side.get(btw_id)
                {
                    if finished {
                        s.side.remove(btw_id);
                    }
                    *btw_id = local;
                    if let Some(peer) = s.peers.get(&owner) {
                        peer.send(vec![Arc::new(ev)]);
                    }
                }
                return;
            }
            E::Disconnected(_) => {
                s.closed = true;
                s.active.clear();
                s.side.clear();
                s.goal = false;
                self.clear_requests(&mut s);
            }
            _ => {}
        }
        if s.closed {
            self.unmirror();
        } else if !matches!(ev, E::WorkerSnapshots { .. } | E::SessionsListed(_)) {
            self.mirror(&ev);
        }
        let ev = Arc::new(ev);
        s.broadcast(ev.clone(), except);
        s.record(ev);
    }
}

struct Starting {
    workers: Option<WorkerRuntimeHandle>,
}
impl Drop for Starting {
    /// 【共享服务】【启动失败清理】握手失败或超时回收尚未移交的 Worker 运行时。
    fn drop(&mut self) {
        if let Some(workers) = self.workers.take() {
            workers.shutdown_all();
        }
    }
}
