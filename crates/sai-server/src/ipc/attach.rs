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

use crate::protocol::dto::{CreateSessionRequest, GatewayStatusSnapshot, HealthResponse, SessionOverviewDto};
use crate::protocol::stream::{ClientSessionCommand, ClientWireEnvelope, ServerSessionEvent};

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
