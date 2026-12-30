//! 【共享服务】【会话回放】保存可见更新、活动回合和未决问题，绝不保存可供重新执行的工具指令。
use super::{
    connection::{Batch, Peer},
    *,
};
use sai_core::acp::{AcpCommand as C, AcpEvent as E, SessionUpdate as U};
use serde_json::Value;
use std::time::Instant;

pub(super) struct State {
    pub peers: HashMap<u64, Peer>,
    pub summary: SessionSummary,
    pub ready: E,
    pub history: Batch,
    pub active: HashMap<u64, (u64, u64)>,
    pub requests: HashMap<Value, (Value, Arc<E>)>,
    pub worker_state: Arc<E>,
    pub touched: Instant,
    pub bot_bound: bool,
    pub goal: bool,
    pub closed: bool,
    pub prediction: Option<(u64, u64, u64)>,
    pub side: HashMap<u64, (u64, u64)>,
}
impl State {
    /// 【共享服务】【初始化回放】用会话摘要和内核就绪事件创建状态，不执行任何用户消息。
    pub fn new(summary: SessionSummary, ready: E, bot_bound: bool) -> Self {
        let worker_state = Arc::new(E::WorkerSnapshots {
            session_id: summary.session_id.clone(),
            workers: vec![],
        });
        Self {
            summary,
            ready,
            worker_state,
            bot_bound,
            peers: HashMap::new(),
            active: HashMap::new(),
            requests: HashMap::new(),
            history: vec![],
            touched: Instant::now(),
            goal: false,
            closed: false,
            prediction: None,
            side: HashMap::new(),
        }
    }
    /// 【共享服务】【生成快照】按已有连接语义 existing 和客户端编号 peer 返回历史、就绪、活动回合及待处理请求。
    pub fn snapshot(&self, existing: bool, peer: u64) -> Batch {
        let mut out = self.history.clone();
        if let E::SessionReady {
            session_id,
            config_options,
            modes,
            current_mode,
            current_model_name,
            tier,
            is_load,
        } = &self.ready
        {
            out.push(Arc::new(E::SessionReady {
                session_id: session_id.clone(),
                config_options: config_options.clone(),
                modes: modes.clone(),
                current_mode: current_mode.clone(),
                current_model_name: current_model_name.clone(),
                tier: tier.clone(),
                is_load: existing || *is_load,
            }));
        }
        for (&id, &(owner, local)) in &self.active {
            out.push(Arc::new(E::TurnJoined {
                session_id: self.summary.session_id.clone(),
                prompt_id: if owner == peer { local } else { id },
            }));
        }
        out.extend(self.requests.values().map(|(_, ev)| ev.clone()));
        out.push(self.worker_state.clone());
        out
    }
    /// 【共享服务】【运行概况】无参数，返回仅含会话目录、进度与订阅统计的公开摘要。
    pub fn status(&self) -> LiveSession {
        let workers = match &*self.worker_state {
            E::WorkerSnapshots { workers, .. } => workers.len(),
            _ => 0,
        };
        LiveSession {
            summary: self.summary.clone(),
            running: !self.active.is_empty(),
            pending: self.requests.len(),
            workers,
            clients: self.peers.len(),
        }
    }
    /// 【共享服务】【分发事件】投递 ev 给除 except 外的所有会话订阅者，保留每个连接的消息顺序。
    pub fn broadcast(&self, ev: Arc<E>, except: u64) {
        for (&id, peer) in &self.peers {
            if id != except {
                peer.send(vec![ev.clone()]);
            }
        }
    }
    /// 【共享服务】【记录变化】消费内核或补充的更新 ev，只保留可重建界面的内容，不重放瞬态预测、参数流和命令回执。
    pub fn record(&mut self, ev: Arc<E>) {
        match &*ev {
            E::Update { update, .. } if !matches!(update, U::ConfigOptions(_)) => {
                match update {
                    U::InputPrediction { .. }
                    | U::ToolCallArgumentDelta { .. }
                    | U::ToolCallPreparing { .. }
                    | U::CompactionProgress { .. } => return,
                    U::SessionTitle(title) => self.summary.title.clone_from(title),
                    U::CurrentMode(mode) => {
                        if let E::SessionReady { current_mode, .. } = &mut self.ready {
                            *current_mode = Some(mode.clone());
                        }
                    }
                    U::GoalUpdated(goal) => self.goal = goal.is_some(),
                    _ => {}
                }
                if !matches!(update, U::AvailableCommands(_)) {
                    self.summary.updated_at = chrono::Utc::now().to_rfc3339();
                }
                if let Some(last) = self.history.last_mut().and_then(Arc::get_mut)
                    && let E::Update { update: prev, .. } = last
                {
                    match (prev, update) {
                        (U::AgentMessageChunk(a), U::AgentMessageChunk(b))
                        | (U::AgentThoughtChunk(a), U::AgentThoughtChunk(b))
                            if a.len() < 16384 =>
                        {
                            a.push_str(b);
                            return;
                        }
                        (
                            U::ToolCallOutputDelta {
                                call_id: a,
                                chunk: x,
                            },
                            U::ToolCallOutputDelta {
                                call_id: b,
                                chunk: y,
                            },
                        ) if a == b && x.len() < 16384 => {
                            x.push_str(y);
                            return;
                        }
                        _ => {}
                    }
                }
                self.history.push(ev);
            }
            E::SessionTreeNavigated(navigation) => {
                self.history.clear();
                if let E::SessionReady {
                    config_options,
                    current_model_name,
                    current_mode,
                    ..
                } = &mut self.ready
                {
                    config_options.clone_from(&navigation.config_options);
                    current_model_name.clone_from(&navigation.model_name);
                    *current_mode = Some(navigation.current_mode.clone());
                }
                for update in &navigation.updates {
                    self.record(Arc::new(E::Update {
                        session_id: navigation.session_id.clone(),
                        update: update.clone(),
                    }));
                }
            }
            E::ConfigUpdated(opts)
            | E::Update {
                update: U::ConfigOptions(opts),
                ..
            } => {
                if let E::SessionReady {
                    config_options,
                    current_mode,
                    current_model_name,
                    ..
                } = &mut self.ready
                {
                    config_options.clone_from(opts);
                    for opt in opts {
                        if opt.id == "mode" {
                            *current_mode = Some(opt.current_value.clone());
                        }
                        if opt.id == "model" {
                            *current_model_name = opt
                                .options
                                .iter()
                                .find(|o| o.value == opt.current_value)
                                .map(|o| o.name.clone());
                        }
                    }
                }
            }
            E::WorkerSnapshots { .. } => self.worker_state = ev,
            _ => {}
        }
    }
    /// 【共享服务】【模式校验】核对 mode 是否由当前后端声明，不接受内部或未知模式。
    pub fn validate_mode(&self, mode: &str) -> Result<()> {
        let E::SessionReady {
            modes,
            config_options,
            ..
        } = &self.ready
        else {
            anyhow::bail!("会话尚未就绪");
        };
        let declared = modes.iter().any(|m| m.id == mode)
            || config_options.iter().any(|option| {
                option.id == "mode" && option.options.iter().any(|o| o.value == mode)
            });
        ensure!(
            declared && !mode.trim().starts_with("__"),
            "当前内核未声明此模式"
        );
        Ok(())
    }
    /// 【共享服务】【审批编号】将内核原始请求 ev 替换为每次申请唯一编号，返回所有订阅者共享的申请。
    pub fn register(&mut self, mut ev: E) -> Arc<E> {
        let id = Value::String(format!("req_{:032x}", rand::random::<u128>()));
        let rpc = match &mut ev {
            E::PermissionRequested(r) => &mut r.rpc_id,
            E::ElicitationRequested(r) => &mut r.rpc_id,
            _ => unreachable!(),
        };
        let raw = std::mem::replace(rpc, id.clone());
        let ev = Arc::new(ev);
        self.requests.insert(id, (raw, ev.clone()));
        ev
    }
    /// 【共享服务】【认领回复】在同一会话锁内核对 cmd 类型和选项，恢复内核编号，返回已认领的外部编号和是否表单。
    pub fn claim(&mut self, cmd: &mut C) -> Result<(Value, bool)> {
        let (rpc, form) = match cmd {
            C::AnswerPermission { rpc_id, option_id } => {
                let (_, ev) = self.requests.get(rpc_id).context("审批已失效")?;
                let E::PermissionRequested(req) = &**ev else {
                    anyhow::bail!("审批类型不匹配")
                };
                ensure!(
                    option_id
                        .as_ref()
                        .is_none_or(|id| req.options.iter().any(|o| o.option_id == *id)),
                    "不支持此审批选项"
                );
                (rpc_id, false)
            }
            C::AnswerElicitation {
                rpc_id,
                action,
                content,
            } => {
                let (_, ev) = self.requests.get(rpc_id).context("表单已失效")?;
                let E::ElicitationRequested(req) = &**ev else {
                    anyhow::bail!("表单类型不匹配")
                };
                req.validate_answer(action, content.as_ref())?;
                (rpc_id, true)
            }
            _ => unreachable!(),
        };
        let (original, _) = self.requests.remove(rpc).context("请求已处理")?;
        Ok((std::mem::replace(rpc, original), form))
    }
}
