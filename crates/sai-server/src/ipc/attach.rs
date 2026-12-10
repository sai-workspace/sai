//! 【远程网关】【本机附着客户端】供 `sai --attach` 发现并连接到运行中的 `sai serve` 守护进程
//! 或 Winc 内嵌网关，实现多终端共享同一实时会话。

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

use crate::personal::bot_actor::BotRuntimeStatus;
use crate::protocol::dto::{
    CreateSessionRequest, GatewayStatusSnapshot, HealthResponse, SessionOverviewDto,
};
use crate::protocol::stream::{ClientSessionCommand, ClientWireEnvelope, ServerSessionEvent};
use sai_core::worker::{LiveSessionBrief, WorkerSummary};

use super::{ServerLockInfo, default_lock_path, read_lock_file};

/// 附着到运行中 `sai-server` 实例的轻量客户端。
#[derive(Debug, Clone)]
pub struct AttachClient {
    gateway_base: String,
    control_base: String,
    token: String,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct SessionsListWrapper {
    sessions: Vec<SessionOverviewDto>,
}

#[derive(Deserialize)]
struct BotRuntimesWrapper {
    bots: Vec<BotRuntimeStatus>,
}

#[derive(Deserialize)]
struct BotStartResponse {
    session_id: String,
}

#[derive(Deserialize)]
struct BotStopResponse {
    stopped: bool,
}

/// 指定 Bot 下属 Worker 与在线会话摘要响应。
#[derive(Debug, Clone, Deserialize)]
pub struct BotWorkersSnapshot {
    pub bot_id: String,
    pub session_id: String,
    #[serde(default)]
    pub workers: Vec<WorkerSummary>,
    #[serde(default)]
    pub live_sessions: Vec<LiveSessionBrief>,
}

#[derive(Deserialize)]
struct ActionMessageResponse {
    message: String,
}

impl AttachClient {
    /// 从默认或指定 `server.lock` 自动发现并校验正在运行的本机网关实例。
    ///
    /// 参数:
    /// - `lock_path`: 可选自定义锁文件路径（为空时使用默认 `~/.config/sai-agent/remote/server.lock`）
    ///
    /// 返回:
    /// - 已通过 `/health` 校验的 `AttachClient`
    pub async fn discover(lock_path: Option<&Path>) -> Result<Self> {
        let path = lock_path
            .map(Path::to_path_buf)
            .unwrap_or_else(default_lock_path);
        let lock = read_lock_file(&path)?;
        Self::from_lock(&lock).await
    }

    /// 根据已知锁文件信息构建并校验附着客户端。
    pub async fn from_lock(lock: &ServerLockInfo) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .context("初始化本地附着 HTTP 客户端失败")?;
        let gateway_base = format!("http://127.0.0.1:{}", lock.gateway_port);
        let control_base = format!("http://127.0.0.1:{}", lock.control_port);
        let health: HealthResponse = http
            .get(format!("{gateway_base}/health"))
            .send()
            .await
            .context("无法连接到本机运行中的 sai-server")?
            .json()
            .await
            .context("解析本机网关健康探针失败")?;
        if health.gateway_id != lock.gateway_id {
            anyhow::bail!("锁文件已过期，目标端口对应的是另一个网关实例");
        }
        Ok(Self {
            gateway_base,
            control_base,
            token: lock.local_control_token.clone(),
            http,
        })
    }

    /// 查询远端/本机网关当前状态快照。
    pub async fn status(&self) -> Result<GatewayStatusSnapshot> {
        self.http
            .get(format!("{}/api/v1/control/status", self.control_base))
            .header("X-Sai-Control-Token", &self.token)
            .send()
            .await
            .context("查询网关状态失败")?
            .error_for_status()
            .context("控制面拒绝访问")?
            .json()
            .await
            .context("解析网关状态失败")
    }

    /// 列出网关托管与桌面附着的全部会话。
    pub async fn list_sessions(&self) -> Result<Vec<SessionOverviewDto>> {
        let wrapper: SessionsListWrapper = self
            .http
            .get(format!("{}/api/v1/sessions", self.gateway_base))
            .bearer_auth(&self.token)
            .send()
            .await
            .context("查询会话列表失败")?
            .error_for_status()
            .context("会话列表接口返回错误")?
            .json()
            .await
            .context("解析会话列表失败")?;
        Ok(wrapper.sessions)
    }

    /// 通过网关创建新会话。
    pub async fn create_session(&self, req: CreateSessionRequest) -> Result<SessionOverviewDto> {
        self.http
            .post(format!("{}/api/v1/sessions", self.gateway_base))
            .bearer_auth(&self.token)
            .json(&req)
            .send()
            .await
            .context("请求新建会话失败")?
            .error_for_status()
            .context("新建会话返回错误")?
            .json()
            .await
            .context("解析新建会话结果失败")
    }

    /// 列出守护进程内全部 Bot 的实时在线状态。
    pub async fn list_bot_runtimes(&self) -> Result<Vec<BotRuntimeStatus>> {
        let wrapper: BotRuntimesWrapper = self
            .http
            .get(format!("{}/api/v1/bots/runtime", self.gateway_base))
            .bearer_auth(&self.token)
            .send()
            .await
            .context("查询 Bot 运行态失败")?
            .error_for_status()
            .context("查询 Bot 运行态返回错误")?
            .json()
            .await
            .context("解析 Bot 运行态失败")?;
        Ok(wrapper.bots)
    }

    /// 启动守护进程中的指定常驻 Bot，返回其唯一会话键（`bot:<id>`）。
    pub async fn start_bot(&self, bot_id: &str) -> Result<String> {
        let resp: BotStartResponse = self
            .http
            .post(format!(
                "{}/api/v1/bots/{}/start",
                self.gateway_base,
                urlencoding::encode(bot_id)
            ))
            .bearer_auth(&self.token)
            .send()
            .await
            .context("请求启动 Bot 失败")?
            .error_for_status()
            .context("启动 Bot 返回错误")?
            .json()
            .await
            .context("解析启动 Bot 结果失败")?;
        Ok(resp.session_id)
    }

    /// 停止守护进程中的指定常驻 Bot（保留持久化会话与记忆）。
    pub async fn stop_bot(&self, bot_id: &str) -> Result<bool> {
        let resp: BotStopResponse = self
            .http
            .post(format!(
                "{}/api/v1/bots/{}/stop",
                self.gateway_base,
                urlencoding::encode(bot_id)
            ))
            .bearer_auth(&self.token)
            .send()
            .await
            .context("请求停止 Bot 失败")?
            .error_for_status()
            .context("停止 Bot 返回错误")?
            .json()
            .await
            .context("解析停止 Bot 结果失败")?;
        Ok(resp.stopped)
    }

    /// 查询指定 Bot 下属 Worker 列表与可纳管的在线普通会话。
    pub async fn list_bot_workers(&self, bot_id: &str) -> Result<BotWorkersSnapshot> {
        self.http
            .get(format!(
                "{}/api/v1/bots/{}/workers",
                self.gateway_base,
                urlencoding::encode(bot_id)
            ))
            .bearer_auth(&self.token)
            .send()
            .await
            .context("查询 Bot Worker 列表失败")?
            .error_for_status()
            .context("查询 Bot Worker 列表返回错误")?
            .json()
            .await
            .context("解析 Bot Worker 列表失败")
    }

    /// 将指定在线会话纳管为某 Bot 的 Worker。
    pub async fn attach_session_to_bot(
        &self,
        bot_id: &str,
        session_id: &str,
        name: Option<&str>,
    ) -> Result<String> {
        let resp: ActionMessageResponse = self
            .http
            .post(format!(
                "{}/api/v1/bots/{}/workers/attach",
                self.gateway_base,
                urlencoding::encode(bot_id)
            ))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({
                "session_id": session_id,
                "name": name,
            }))
            .send()
            .await
            .context("请求纳管会话失败")?
            .error_for_status()
            .context("纳管会话返回错误")?
            .json()
            .await
            .context("解析纳管会话响应失败")?;
        Ok(resp.message)
    }

    /// 将指定 Bot 的 Worker 脱离编排并转为独立交互会话。
    pub async fn detach_bot_worker(&self, bot_id: &str, target: Option<&str>) -> Result<String> {
        let resp: ActionMessageResponse = self
            .http
            .post(format!(
                "{}/api/v1/bots/{}/workers/detach",
                self.gateway_base,
                urlencoding::encode(bot_id)
            ))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({ "target": target }))
            .send()
            .await
            .context("请求脱离 Worker 失败")?
            .error_for_status()
            .context("脱离 Worker 返回错误")?
            .json()
            .await
            .context("解析脱离 Worker 响应失败")?;
        Ok(resp.message)
    }

    /// 由运行中的外部 ACP / 纳管 Worker 在轮次未结束时向指定父 Bot 发送实时进展、提问或阻塞汇报。
    ///
    /// 参数:
    /// - `bot_id`: 目标父 Bot ID
    /// - `worker_id`: 当前 Worker ID
    /// - `worker_name`: 可选展示名称
    /// - `kind`: 上报类别（`progress` / `question` / `blocker` / `done` / `error`）
    /// - `message`: 汇报正文
    ///
    /// 返回:
    /// - 服务端确认提示文本
    pub async fn report_worker_to_bot(
        &self,
        bot_id: &str,
        worker_id: &str,
        worker_name: Option<&str>,
        kind: &str,
        message: &str,
    ) -> Result<String> {
        let resp: ActionMessageResponse = self
            .http
            .post(format!(
                "{}/api/v1/bots/{}/workers/report",
                self.gateway_base,
                urlencoding::encode(bot_id)
            ))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({
                "worker_id": worker_id,
                "worker_name": worker_name,
                "kind": kind,
                "message": message,
            }))
            .send()
            .await
            .context("请求上报 Worker 进展失败")?
            .error_for_status()
            .context("上报 Worker 进展返回错误")?
            .json()
            .await
            .context("解析 Worker 汇报响应失败")?;
        Ok(resp.message)
    }

    /// 连接到指定会话的实时 WebSocket 流，返回事件接收端与命令发送端。
    ///
    /// 参数:
    /// - `session_id`: 目标会话 ID
    ///
    /// 返回:
    /// - `(命令发送端, 服务端事件接收端)`
    pub async fn connect_session_ws(
        &self,
        session_id: &str,
    ) -> Result<(
        mpsc::UnboundedSender<ClientSessionCommand>,
        mpsc::UnboundedReceiver<ServerSessionEvent>,
    )> {
        let ws_url = format!(
            "{}/ws/v1/sessions/{}",
            self.gateway_base.replacen("http://", "ws://", 1),
            urlencoding::encode(session_id)
        );
        let mut req = ws_url
            .into_client_request()
            .context("构造本地附着 WS 请求失败")?;
        let auth_val = format!("Bearer {}", self.token)
            .parse()
            .context("编码控制令牌头失败")?;
        req.headers_mut().insert("Authorization", auth_val);

        let (ws_stream, _) = tokio_tungstenite::connect_async(req)
            .await
            .context("连接本机网关会话流失败")?;
        let (mut ws_tx, mut ws_rx) = ws_stream.split();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<ClientSessionCommand>();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel::<ServerSessionEvent>();

        tokio::spawn(async move {
            let mut next_cseq = 1u64;
            loop {
                tokio::select! {
                    maybe_cmd = cmd_rx.recv() => {
                        let Some(command) = maybe_cmd else { break; };
                        let env = ClientWireEnvelope {
                            cseq: Some(next_cseq),
                            command,
                        };
                        next_cseq = next_cseq.saturating_add(1);
                        if let Ok(text) = serde_json::to_string(&env)
                            && ws_tx.send(Message::Text(text.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    maybe_msg = ws_rx.next() => {
                        match maybe_msg {
                            Some(Ok(Message::Text(text))) => {
                                if let Ok(ev) = serde_json::from_str::<ServerSessionEvent>(&text)
                                    && ev_tx.send(ev).is_err()
                                {
                                    break;
                                }
                            }
                            Some(Ok(Message::Close(_))) | None => break,
                            Some(Ok(_)) => {}
                            Some(Err(_)) => break,
                        }
                    }
                }
            }
        });

        Ok((cmd_tx, ev_rx))
    }
}
