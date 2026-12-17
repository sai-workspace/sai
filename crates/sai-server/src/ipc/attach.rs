//! 【远程网关】【本机附着客户端】供 `sai --attach` 发现并连接到运行中的 `sai serve` 守护进程
//! 或 Winc 内嵌网关，实现多终端共享同一实时会话。

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::personal::bot_actor::BotRuntimeStatus;
use crate::protocol::dto::{
    BotWorkerSnapshotsResponse, CreateSessionRequest, GatewayStatusSnapshot, HealthResponse,
    SessionOverviewDto,
};
use crate::protocol::stream::{ClientSessionCommand, ClientWireEnvelope, ServerSessionEvent};
use sai_core::worker::runtime::WorkerDetailSnapshot;
use sai_core::worker::{LiveSessionBrief, WorkerSummary};

use super::daemon_convert::convert_worker_detail_from_dto;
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

#[derive(Deserialize)]
struct WorkerActionResponse {
    ok: bool,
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

    /// 增量拉取指定常驻 Bot 下属全部托管 Worker 的完整详情快照（含实时对话流与挂起审批）。
    ///
    /// 参数:
    /// - `bot_id`: 目标 Bot 标识
    /// - `since_version`: 上次已同步的版本号；若服务端版本未变，仅返回 `(version, None)` 实现零拷贝跳过
    ///
    /// 返回:
    /// - `(最新版本号, 发生变更时返回 Some(Vec<WorkerDetailSnapshot>))`
    pub async fn list_bot_worker_snapshots(
        &self,
        bot_id: &str,
        since_version: Option<u64>,
    ) -> Result<(u64, Option<Vec<WorkerDetailSnapshot>>)> {
        let mut url = format!(
            "{}/api/v1/bots/{}/workers/snapshots",
            self.gateway_base,
            urlencoding::encode(bot_id)
        );
        if let Some(ver) = since_version {
            url.push_str(&format!("?since_version={ver}"));
        }
        let resp: BotWorkerSnapshotsResponse = self
            .http
            .get(url)
            .bearer_auth(&self.token)
            .send()
            .await
            .context("查询 Bot Worker 详情快照失败")?
            .error_for_status()
            .context("查询 Bot Worker 详情快照返回错误")?
            .json()
            .await
            .context("解析 Bot Worker 详情快照失败")?;
        if resp.unchanged {
            return Ok((resp.version, None));
        }
        let snapshots = resp
            .workers
            .into_iter()
            .map(convert_worker_detail_from_dto)
            .collect();
        Ok((resp.version, Some(snapshots)))
    }

    /// 对指定常驻 Bot 下属 Worker 执行停止、关闭或 Worktree 合并动作。
    ///
    /// 参数:
    /// - `bot_id`: 目标 Bot 标识
    /// - `worker_id`: 目标 Worker ID（`w-*` 或 `wa-*`）
    /// - `action`: 控制动作（`"cancel"` / `"close"` / `"merge"`）
    /// - `squash`: 合并时是否压缩为单提交
    /// - `keep`: 合并后是否保留 Worktree 分支
    ///
    /// 返回:
    /// - `(是否成功, 人类可读反馈文案)`
    pub async fn bot_worker_action(
        &self,
        bot_id: &str,
        worker_id: &str,
        action: &str,
        squash: bool,
        keep: bool,
    ) -> Result<(bool, String)> {
        let resp: WorkerActionResponse = self
            .http
            .post(format!(
                "{}/api/v1/bots/{}/workers/{}/action",
                self.gateway_base,
                urlencoding::encode(bot_id),
                urlencoding::encode(worker_id)
            ))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({
                "action": action,
                "squash": squash,
                "keep": keep,
            }))
            .send()
            .await
            .context("执行 Bot Worker 控制动作失败")?
            .error_for_status()
            .context("执行 Bot Worker 控制动作返回错误")?
            .json()
            .await
            .context("解析 Bot Worker 控制动作响应失败")?;
        Ok((resp.ok, resp.message))
    }

    /// 【常驻 Bot】【发送消息】向 bot_id 下的 worker_id 发送 prompt，wait 控制是否等待回合完成
    /// timeout_secs 指定可选超时秒数，返回成功标志与反馈或请求错误
    pub async fn bot_worker_send(
        &self,
        bot_id: &str,
        worker_id: &str,
        prompt: &str,
        wait: bool,
        timeout_secs: Option<u64>,
    ) -> Result<(bool, String)> {
        let mut request = self
            .http
            .post(format!(
                "{}/api/v1/bots/{}/workers/{}/send",
                self.gateway_base,
                urlencoding::encode(bot_id),
                urlencoding::encode(worker_id)
            ))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({
                "prompt": prompt, "wait": wait, "timeout_secs": timeout_secs,
            }));
        if wait {
            request = request.timeout(Duration::from_secs(
                timeout_secs.unwrap_or(600).saturating_add(10),
            ));
        }
        let resp: WorkerActionResponse = request
            .send()
            .await
            .context("发送 Worker 消息失败")?
            .error_for_status()
            .context("守护进程拒绝 Worker 消息")?
            .json()
            .await
            .context("解析 Worker 发送响应失败")?;
        Ok((resp.ok, resp.message))
    }

    /// 【子会话】【切换配置】向 bot 下的 worker 投递 session 对应的 key 和 value，返回投递结果
    pub async fn configure_worker(
        &self,
        bot: &str,
        worker: &str,
        session: &str,
        key: &str,
        value: &str,
    ) -> Result<()> {
        self.http
            .post(format!(
                "{}/api/v1/bots/{}/workers/{}/action",
                self.gateway_base,
                urlencoding::encode(bot),
                urlencoding::encode(worker)
            ))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({"action":"configure","config":[session,key,value]}))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    /// 【子会话】【精确裁决】核对 bot 和 worker 的请求 rpc，再提交 allow 和 option，返回投递结果
    pub async fn resolve_worker_request(
        &self,
        bot: &str,
        worker: &str,
        rpc: &serde_json::Value,
        allow: bool,
        option: Option<String>,
    ) -> Result<()> {
        self.http
            .post(format!(
                "{}/api/v1/bots/{}/workers/{}/permission",
                self.gateway_base,
                urlencoding::encode(bot),
                urlencoding::encode(worker)
            ))
            .bearer_auth(&self.token)
            .json(
                &serde_json::json!({"request_id":crate::hub::bridge::stable_request_id(rpc,"perm"),
                "rpc_id":rpc, "allow":allow,"option_id":option}),
            )
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    /// 放行或拒绝指定常驻 Bot 下属 Worker 挂起的权限审批请求。
    pub async fn answer_bot_worker_permission(
        &self,
        bot_id: &str,
        worker_id: &str,
        allow: bool,
        option_id: Option<String>,
    ) -> Result<()> {
        self.http
            .post(format!(
                "{}/api/v1/bots/{}/workers/{}/permission",
                self.gateway_base,
                urlencoding::encode(bot_id),
                urlencoding::encode(worker_id)
            ))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({
                "allow": allow,
                "option_id": option_id,
            }))
            .send()
            .await
            .context("提交 Bot Worker 权限审批答复失败")?
            .error_for_status()
            .context("提交 Bot Worker 权限审批答复返回错误")?;
        Ok(())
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
