//! 【共享服务】【本机客户端】控制请求与事件订阅分离；连接失败不自动重发可能产生副作用的请求。
mod lifecycle;
pub use lifecycle::running;
mod subscription;
use anyhow::{Result, bail, ensure};
use sai_core::{BuiltinLaunchConfig, WorkerRpcRequest, WorkerRpcResponse, acp::SessionSummary};
use sai_protocol::{
    BotAction, Reply, Request, Status, WorkerAction,
    profile::Endpoint,
    schedules::{ScheduleRequest, ScheduleResponse},
    wire,
};
use std::time::Duration;
use tokio::{net::TcpStream, time::timeout};

#[derive(Clone)]
pub struct Client {
    endpoint: Endpoint,
}

impl Client {
    /// 【共享服务】【重读档案】无参数，返回绑定当前实例档案的句柄；实际访问前仍须双向认证。
    pub fn from_profile() -> Result<Self> {
        Ok(Self {
            endpoint: Endpoint::load()?,
        })
    }
    /// 【共享服务】【探测实例】读取当前用户发现文件并完成双向握手，返回绑定本次进程的客户端，不启动服务。
    pub async fn discover() -> Result<Self> {
        let client = Self::from_profile()?;
        let status = timeout(Duration::from_secs(3), client.status()).await??;
        ensure!(
            status.pid == client.endpoint.pid,
            "服务实例已变化，请重新连接"
        );
        Ok(client)
    }
    /// 【共享服务】【本机通信】校验协议版本和实例身份，返回已认证的本机连接。
    async fn connect(&self) -> Result<TcpStream> {
        ensure!(
            self.endpoint.protocol == wire::VERSION,
            "共享服务版本不兼容，请停止旧服务后重试"
        );
        timeout(Duration::from_secs(3), async {
            let mut stream =
                TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, self.endpoint.port)).await?;
            stream.set_nodelay(true)?;
            wire::authenticate(&mut stream, &self.endpoint.key, false).await?;
            Ok(stream)
        })
        .await?
    }
    /// 【共享服务】【单次请求】将 req 发送一次，返回服务端结果或传输错误，不推断中断请求已完成。
    async fn request(&self, req: Request) -> Result<Reply> {
        let mut stream = self.connect().await?;
        wire::write(&mut stream, &req).await?;
        match wire::read(&mut stream).await? {
            Reply::Error(message) => bail!("{message}"),
            r => Ok(r),
        }
    }
    /// 【共享服务】【运行状态】无参数，返回当前服务和已加载会话概况。
    pub async fn status(&self) -> Result<Status> {
        match self.request(Request::Status).await? {
            Reply::Status(s) => Ok(s),
            _ => bail!("服务状态响应无效"),
        }
    }
    /// 【共享服务】【列出历史】按 launch 的存储目录和可选 cwd 查询，返回历史与运行中会话。
    pub async fn list(
        &self,
        launch: &BuiltinLaunchConfig,
        cwd: Option<String>,
    ) -> Result<Vec<SessionSummary>> {
        match self
            .request(Request::List {
                root: launch.sessions_dir.clone(),
                cwd,
            })
            .await?
        {
            Reply::List(rows) => Ok(rows),
            _ => bail!("会话列表响应无效"),
        }
    }
    /// 【共享服务】【计划操作】传入显式请求 req，返回本轮回执或服务端值守状态。
    pub async fn schedule(&self, req: ScheduleRequest) -> Result<ScheduleResponse> {
        match self.request(Request::Schedule(Box::new(req))).await? {
            Reply::Schedule(result) => Ok(*result),
            _ => bail!("计划响应无效"),
        }
    }
    /// 【共享服务】【浏览器登录】无参数，返回新的本机一次性登录地址。
    pub async fn web_login(&self) -> Result<String> {
        match self.request(Request::Web).await? {
            Reply::Text(url) => Ok(url),
            _ => bail!("浏览器入口无效"),
        }
    }
    /// 【共享服务】【常驻助手】传入显式动作，返回启停结果或在线列表。
    pub async fn bot(&self, action: BotAction) -> Result<String> {
        match self.request(Request::Bot(action)).await? {
            Reply::Text(value) => Ok(value),
            _ => bail!("助手响应无效"),
        }
    }
    /// 【共享服务】【中断回合】仅取消指定 id 会话的当前回合，返回请求受理结果。
    pub async fn interrupt(&self, id: String) -> Result<()> {
        ensure!(
            matches!(self.request(Request::Interrupt(id)).await?, Reply::Ready),
            "取消请求响应无效"
        );
        Ok(())
    }
    /// 【共享服务】【子任务路由】用 id 指定父会话并传入动作，返回服务端响应。
    async fn worker_request(&self, id: &str, action: WorkerAction) -> Result<Reply> {
        self.request(Request::Worker {
            session_id: id.into(),
            action: Box::new(action),
        })
        .await
    }
    /// 【共享服务】【子任务操作】按父会话 id 派发 request，返回实际运行时结果。
    pub async fn worker(&self, id: &str, request: WorkerRpcRequest) -> Result<WorkerRpcResponse> {
        match self
            .worker_request(id, WorkerAction::Rpc(Box::new(request)))
            .await?
        {
            Reply::Worker(result) => Ok(*result),
            _ => bail!("子任务响应无效"),
        }
    }
    /// 【共享服务】【子任务审批】提交父会话、子任务、原审批编号和选择，返回受理结果而非执行结果。
    pub async fn answer_worker(
        &self,
        id: &str,
        worker_id: String,
        rpc_id: serde_json::Value,
        option_id: Option<String>,
    ) -> Result<()> {
        let result = self
            .worker_request(
                id,
                WorkerAction::Answer {
                    worker_id,
                    rpc_id,
                    option_id,
                },
            )
            .await?;
        ensure!(matches!(result, Reply::Ready), "子任务审批响应无效");
        Ok(())
    }
    /// 【共享服务】【子任务配置】匹配父会话、子任务和运行会话后更新键值，返回是否受理。
    pub async fn worker_option(
        &self,
        id: &str,
        worker_id: String,
        session: String,
        key: String,
        value: String,
    ) -> Result<bool> {
        match self
            .worker_request(
                id,
                WorkerAction::Configure {
                    worker_id,
                    session,
                    key,
                    value,
                },
            )
            .await?
        {
            Reply::Bool(ok) => Ok(ok),
            _ => bail!("子任务配置响应无效"),
        }
    }
}
