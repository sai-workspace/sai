//! 【共享服务】【命令分发】身份认证后的本机连接可管理进程及任务；仅会话订阅保持长连接。
use super::{schedules::Schedules, sessions::Registry};
use anyhow::Result;
use sai_protocol::{BotAction, Reply, Request, Status, wire};
use tokio::{net::TcpStream, sync::Notify};

pub(super) struct Service {
    pub(super) bots: sai_bots::BotService,
    pub(super) registry: Registry,
    pub(super) schedules: Schedules,
    pub(super) stop: Notify,
}

impl Service {
    /// 【共享服务】【请求分类】在 stream 上执行 req；只对显式停止命令触发服务退出。
    pub(super) async fn handle(&self, mut stream: TcpStream, req: Request) -> Result<()> {
        match req {
            Request::Open { spec, launch } => self.registry.subscribe(stream, *spec, *launch).await,
            Request::Stop => {
                let reply = wire::write(&mut stream, &Reply::Ready).await;
                self.stop.notify_one();
                reply
            }
            other => {
                let reply = self
                    .control(other)
                    .await
                    .unwrap_or_else(|error| Reply::Error(error.to_string()));
                wire::write(&mut stream, &reply).await
            }
        }
    }
    /// 【共享服务】【控制请求】按 req 查询或操作已登记的运行时，返回真实结果，不推断后续工具是否完成。
    async fn control(&self, req: Request) -> Result<Reply> {
        Ok(match req {
            Request::Status => Reply::Status(Status {
                pid: std::process::id(),
                version: env!("CARGO_PKG_VERSION").into(),
                web_port: self.bots.port(),
                sessions: self.registry.status(),
            }),
            Request::List { root, cwd } => Reply::List(self.registry.list(root, cwd).await?),
            Request::Web => Reply::Text(self.bots.web_login()?),
            Request::Bot(action) => {
                let sup = self.bots.supervisor();
                Reply::Text(match action {
                    BotAction::Start(id) => sup.start_bot(&id)?,
                    BotAction::Stop(id) => if sup.stop_bot(&id).await? {
                        "已停止"
                    } else {
                        "未运行"
                    }
                    .into(),
                    BotAction::List => serde_json::to_string(&sup.list_runtime_statuses().await)?,
                })
            }
            Request::Interrupt(id) => {
                self.registry.get(&id)?.interrupt()?;
                Reply::Ready
            }
            Request::Schedule(req) => Reply::Schedule(Box::new(self.schedules.handle(*req).await?)),
            Request::Worker { session_id, action } => {
                self.registry.get(&session_id)?.worker(*action).await?
            }
            Request::Open { .. } | Request::Stop => unreachable!(),
        })
    }
}
