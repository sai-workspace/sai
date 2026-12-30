//! 【共享服务】【订阅路由】每条连接可订阅多个会话；慢客户端需要重新读取快照，不阻塞内核。
use super::*;
use sai_core::acp::AcpCommand as C;
use sai_protocol::wire;
use tokio::net::TcpStream;

pub(super) type Batch = Vec<Arc<AcpEvent>>;
#[derive(Clone)]
pub(super) struct Peer {
    pub id: u64,
    events: mpsc::Sender<Batch>,
    lost: watch::Sender<bool>,
}
impl Peer {
    /// 【共享服务】【发送事件】按序投递整批快照或增量 batch；队列满时终止该连接而不是丢掉审批。
    pub fn send(&self, batch: Batch) {
        if self.events.try_send(batch).is_err() {
            self.lost.send_replace(true);
        }
    }
}

struct Subscription {
    peer: Peer,
    attached: HashMap<String, Arc<Live>>,
    spec: ResolvedAcpSpec,
    launch: Launch,
}
impl Drop for Subscription {
    /// 【共享服务】【取消订阅】只释放本客户端的订阅，不取消回合、Worker 或待审批请求。
    fn drop(&mut self) {
        for live in self.attached.values() {
            live.detach(self.peer.id);
        }
    }
}
impl Registry {
    /// 【共享服务】【会话连接】接收已认证的 stream、后端 spec 和启动参数 launch，返回读写循环退出结果。
    pub(crate) async fn subscribe(
        &self,
        mut stream: TcpStream,
        spec: ResolvedAcpSpec,
        launch: Launch,
    ) -> Result<()> {
        let (events, mut rx) = mpsc::channel::<Batch>(1024);
        let (lost, mut slow) = watch::channel(false);
        let mut sub = Subscription {
            peer: Peer {
                id: next(),
                events,
                lost,
            },
            attached: HashMap::new(),
            spec,
            launch,
        };
        let (mut rd, mut wr) = stream.split();
        wire::write(
            &mut wr,
            &AcpEvent::Initialized {
                agent_name: "sai-app-server".into(),
                agent_version: env!("CARGO_PKG_VERSION").into(),
            },
        )
        .await?;
        let writes = async {
            while let Some(batch) = rx.recv().await {
                for event in batch {
                    wire::write(&mut wr, &*event).await?;
                }
            }
            Ok(())
        };
        let reads = async {
            loop {
                let cmd = wire::read::<_, C>(&mut rd).await?;
                if matches!(cmd, C::Shutdown) {
                    return Ok(());
                }
                let prompt = if let C::Prompt { prompt_id, .. } = &cmd {
                    Some(*prompt_id)
                } else {
                    None
                };
                if let Err(err) = sub.command(self, cmd).await {
                    let message = err.to_string();
                    let ev = if let Some(prompt_id) = prompt {
                        AcpEvent::PromptRejected { prompt_id, message }
                    } else {
                        AcpEvent::Error(message)
                    };
                    sub.peer.send(vec![Arc::new(ev)]);
                }
            }
        };
        tokio::select! {r=reads=>r,r=writes=>r,_=slow.changed()=>Ok(())}
    }
}
impl Subscription {
    /// 【共享服务】【命令归属】将 cmd 路由给 registry 中本连接已订阅的会话，裁决只接受原始待处理编号。
    async fn command(&mut self, registry: &Registry, cmd: C) -> Result<()> {
        match cmd {
            C::NewSession { cwd } => self.open(registry, cwd, None).await,
            C::LoadSession { session_id, cwd } => self.open(registry, cwd, Some(session_id)).await,
            C::ListSessions { cwd } => {
                if self.spec.is_builtin {
                    let list = registry.list(self.launch.sessions_dir.clone(), cwd).await?;
                    self.peer
                        .send(vec![Arc::new(AcpEvent::SessionsListed(list))]);
                } else if let Some(live) = self.attached.values().next() {
                    live.send(self.peer.id, C::ListSessions { cwd })?;
                }
                Ok(())
            }
            C::AnswerPermission { ref rpc_id, .. } | C::AnswerElicitation { ref rpc_id, .. } => {
                let live = self
                    .attached
                    .values()
                    .find(|live| live.pending(rpc_id))
                    .context("审批或表单已失效或已由其他客户端处理")?;
                live.send(self.peer.id, cmd)
            }
            C::Prompt { ref session_id, .. }
            | C::Cancel { ref session_id }
            | C::SetConfigOption { ref session_id, .. }
            | C::SetMode { ref session_id, .. }
            | C::GoalOp { ref session_id, .. }
            | C::ExportRequest { ref session_id, .. }
            | C::InspectSystemPrompt { ref session_id }
            | C::InspectSessionTree { ref session_id }
            | C::NavigateSessionTree { ref session_id, .. }
            | C::ForkSessionFromNode { ref session_id, .. }
            | C::AskBtw { ref session_id, .. }
            | C::CancelBtw { ref session_id, .. } => {
                let live = self
                    .attached
                    .get(session_id)
                    .context("当前连接未订阅目标会话")?;
                live.send(self.peer.id, cmd)
            }
            C::Shutdown => Ok(()),
        }
    }
    /// 【共享服务】【加入会话】按目标编号 id 和目录 cwd 打开已有或新会话，快照投递后才接收后续命令。
    async fn open(&mut self, registry: &Registry, cwd: String, id: Option<String>) -> Result<()> {
        let (live, existing) = registry.open(&self.spec, &self.launch, cwd, id).await?;
        live.attach(self.peer.clone(), existing);
        self.attached.insert(live.id.clone(), live);
        Ok(())
    }
}
