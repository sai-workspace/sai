//! 【多宿主桥接】【通用宿主镜像客户端】供 `sai-tui` 与 `Winc` 共用的非阻塞 WebSocket 客户端：
//! 1. 自动发现 `server.lock` 并连接 `127.0.0.1:<control_port>/api/v1/control/host-bridge`；
//! 2. 内存缓存各活跃普通/ACP 会话（`builtin` / `agy` / `codex` / `claude`）最新元数据快照，
//!    `sai daemon` 后启动或重启时自动重连并零丢失重放全部在线会话；
//! 3. 将来自 Bot 协调器或移动端的下行控制指令（Prompt/Cancel/Permission/Elicitation/Mode）投递给宿主主循环。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use sai_core::acp::{AcpEvent, SessionUpdate};

use crate::hub::bridge::{convert_elicitation, convert_permission, stable_request_id};
use crate::ipc::{default_lock_path, read_lock_file};
use crate::protocol::host_bridge::{HostBridgeDownstream, HostBridgeUpstream};

/// 宿主侧镜像桥接句柄（全部方法非阻塞，可安全在 UI 主线程调用）。
#[derive(Clone)]
pub struct HostBridgeClient {
    tx: mpsc::UnboundedSender<HostBridgeUpstream>,
    cached_syncs: Arc<Mutex<HashMap<String, HostBridgeUpstream>>>,
    shutdown_tx: Arc<watch::Sender<bool>>,
}

impl HostBridgeClient {
    /// 启动非阻塞自动重连的宿主镜像桥接任务。
    ///
    /// 参数:
    /// - `host_kind`: 宿主类别（如 `"winc"` / `"sai-tui"`）
    /// - `lock_path`: 可选自定义 `server.lock` 路径（缺省走默认锁文件）
    ///
    /// 返回:
    /// - `(HostBridgeClient, 下行控制指令接收端)`
    pub fn spawn(
        host_kind: impl Into<String>,
        lock_path: Option<PathBuf>,
    ) -> (Self, mpsc::UnboundedReceiver<HostBridgeDownstream>) {
        let host_kind = host_kind.into();
        let (up_tx, mut up_rx) = mpsc::unbounded_channel::<HostBridgeUpstream>();
        let (down_tx, down_rx) = mpsc::unbounded_channel::<HostBridgeDownstream>();
        let cached_syncs = Arc::new(Mutex::new(HashMap::<String, HostBridgeUpstream>::new()));
        let cached_bg = Arc::clone(&cached_syncs);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        tokio::spawn(async move {
            let lock_file = lock_path.unwrap_or_else(default_lock_path);
            loop {
                if *shutdown_rx.borrow() {
                    break;
                }
                // 1. 尝试发现本机运行中的 sai daemon 锁文件
                let Ok(info) = read_lock_file(&lock_file) else {
                    if wait_or_drain(&mut up_rx, &mut shutdown_rx, Duration::from_secs(3)).await {
                        break;
                    }
                    continue;
                };

                // 2. 建立回环控制面 WebSocket 连接
                let ws_url = format!(
                    "ws://127.0.0.1:{}/api/v1/control/host-bridge",
                    info.control_port
                );
                let Ok(mut req) = ws_url.into_client_request() else {
                    if wait_or_drain(&mut up_rx, &mut shutdown_rx, Duration::from_secs(3)).await {
                        break;
                    }
                    continue;
                };
                if let Ok(val) = info.local_control_token.parse() {
                    req.headers_mut().insert("x-sai-control-token", val);
                }

                let Ok((ws_stream, _)) = tokio_tungstenite::connect_async(req).await else {
                    if wait_or_drain(&mut up_rx, &mut shutdown_rx, Duration::from_secs(3)).await {
                        break;
                    }
                    continue;
                };

                let (mut ws_tx, mut ws_rx) = ws_stream.split();

                // 3. 发送 Hello 握手并重放当前所有活跃会话快照（覆盖 daemon 后启动或重启场景）
                let hello = HostBridgeUpstream::Hello {
                    host_kind: host_kind.clone(),
                };
                if send_upstream(&mut ws_tx, &hello).await.is_err() {
                    continue;
                }
                let initial_syncs: Vec<HostBridgeUpstream> = cached_bg
                    .lock()
                    .map(|g| g.values().cloned().collect())
                    .unwrap_or_default();
                let mut replay_ok = true;
                for frame in initial_syncs {
                    if send_upstream(&mut ws_tx, &frame).await.is_err() {
                        replay_ok = false;
                        break;
                    }
                }
                if !replay_ok {
                    continue;
                }

                // 4. 双向泵送实时事件与 Bot/移动端控制指令
                loop {
                    tokio::select! {
                        _ = shutdown_rx.changed() => {
                            if *shutdown_rx.borrow() {
                                return;
                            }
                        }
                        maybe_up = up_rx.recv() => {
                            let Some(up) = maybe_up else {
                                return;
                            };
                            if send_upstream(&mut ws_tx, &up).await.is_err() {
                                break;
                            }
                        }
                        maybe_msg = ws_rx.next() => {
                            match maybe_msg {
                                Some(Ok(Message::Text(raw))) => {
                                    if let Ok(cmd) = serde_json::from_str::<HostBridgeDownstream>(&raw)
                                        && down_tx.send(cmd).is_err()
                                    {
                                        return;
                                    }
                                }
                                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                                _ => {}
                            }
                        }
                    }
                }

                if wait_or_drain(&mut up_rx, &mut shutdown_rx, Duration::from_secs(2)).await {
                    break;
                }
            }
        });

        (
            Self {
                tx: up_tx,
                cached_syncs,
                shutdown_tx: Arc::new(shutdown_tx),
            },
            down_rx,
        )
    }

    /// 同步单个活跃会话的元数据与运行态（自动缓存以便断线重连后重放）。
    #[allow(clippy::too_many_arguments)]
    pub fn sync_session(
        &self,
        session_id: String,
        backend: String,
        cwd: String,
        title: String,
        running: bool,
        model: Option<String>,
        mode: Option<String>,
    ) {
        if session_id.trim().is_empty() || backend.eq_ignore_ascii_case("daemon") {
            return;
        }
        let frame = HostBridgeUpstream::SessionSync {
            session_id: session_id.clone(),
            backend,
            cwd,
            title,
            running,
            model,
            mode,
        };
        if let Ok(mut guard) = self.cached_syncs.lock() {
            guard.insert(session_id, frame.clone());
        }
        let _ = self.tx.send(frame);
    }

    /// 上报本地用户在宿主中提交的新消息。
    pub fn send_user_prompt(
        &self,
        session_id: String,
        backend: String,
        cwd: String,
        text: String,
        image_labels: Vec<String>,
    ) {
        if session_id.trim().is_empty() || backend.eq_ignore_ascii_case("daemon") {
            return;
        }
        if let Ok(mut guard) = self.cached_syncs.lock()
            && let Some(HostBridgeUpstream::SessionSync { running, .. }) =
                guard.get_mut(&session_id)
        {
            *running = true;
        }
        let _ = self.tx.send(HostBridgeUpstream::UserPrompt {
            session_id,
            backend,
            cwd,
            text,
            image_labels,
        });
    }

    /// 将宿主收到的一条 `AcpEvent` 转换为轻量镜像帧并上报至 `sai daemon`。
    pub fn mirror_acp_event(&self, session_id: &str, backend: &str, cwd: &str, event: &AcpEvent) {
        if session_id.trim().is_empty() || backend.eq_ignore_ascii_case("daemon") {
            return;
        }
        match event {
            AcpEvent::Update { update, .. } => match update {
                SessionUpdate::AgentMessageChunk(text) if !text.is_empty() => {
                    let _ = self.tx.send(HostBridgeUpstream::AgentChunk {
                        session_id: session_id.to_owned(),
                        text: text.clone(),
                    });
                }
                SessionUpdate::AgentThoughtChunk(text) if !text.is_empty() => {
                    let _ = self.tx.send(HostBridgeUpstream::ThoughtChunk {
                        session_id: session_id.to_owned(),
                        text: text.clone(),
                    });
                }
                SessionUpdate::SessionTitle(title) if !title.trim().is_empty() => {
                    if let Ok(mut guard) = self.cached_syncs.lock()
                        && let Some(HostBridgeUpstream::SessionSync { title: cached, .. }) =
                            guard.get_mut(session_id)
                    {
                        *cached = title.clone();
                    }
                    let _ = self.tx.send(HostBridgeUpstream::TitleUpdated {
                        session_id: session_id.to_owned(),
                        title: title.clone(),
                    });
                }
                _ => {}
            },
            AcpEvent::PermissionRequested(req) => {
                let req_id = stable_request_id(&req.rpc_id, &req.tool_call_id);
                let _ = self.tx.send(HostBridgeUpstream::PermissionRequested {
                    session_id: session_id.to_owned(),
                    backend: backend.to_owned(),
                    cwd: cwd.to_owned(),
                    request: convert_permission(req_id, req),
                });
            }
            AcpEvent::ElicitationRequested(req) => {
                let req_id = stable_request_id(&req.rpc_id, &req.elicitation_id);
                let _ = self.tx.send(HostBridgeUpstream::ElicitationRequested {
                    session_id: session_id.to_owned(),
                    backend: backend.to_owned(),
                    cwd: cwd.to_owned(),
                    request: convert_elicitation(req_id, req),
                });
            }
            AcpEvent::PromptFinished { stop_reason, .. } => {
                if let Ok(mut guard) = self.cached_syncs.lock()
                    && let Some(HostBridgeUpstream::SessionSync { running, .. }) =
                        guard.get_mut(session_id)
                {
                    *running = false;
                }
                let _ = self.tx.send(HostBridgeUpstream::PromptFinished {
                    session_id: session_id.to_owned(),
                    stop_reason: stop_reason.clone(),
                });
            }
            AcpEvent::PromptRejected { message, .. } | AcpEvent::Error(message) => {
                if let Ok(mut guard) = self.cached_syncs.lock()
                    && let Some(HostBridgeUpstream::SessionSync { running, .. }) =
                        guard.get_mut(session_id)
                {
                    *running = false;
                }
                let _ = self.tx.send(HostBridgeUpstream::Error {
                    session_id: session_id.to_owned(),
                    message: message.clone(),
                });
            }
            _ => {}
        }
    }

    /// 通知 `sai daemon` 宿主已关闭指定会话。
    pub fn close_session(&self, session_id: &str) {
        if session_id.trim().is_empty() {
            return;
        }
        if let Ok(mut guard) = self.cached_syncs.lock() {
            guard.remove(session_id);
        }
        let _ = self.tx.send(HostBridgeUpstream::SessionClosed {
            session_id: session_id.to_owned(),
        });
    }

    /// 优雅停止后台桥接协程。
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

async fn send_upstream<S>(ws_tx: &mut S, frame: &HostBridgeUpstream) -> Result<(), ()>
where
    S: SinkExt<Message> + Unpin,
{
    let text = serde_json::to_string(frame).map_err(|_| ())?;
    ws_tx.send(Message::Text(text.into())).await.map_err(|_| ())
}

/// 在未连接到 `sai daemon` 时按周期等待并排空堆积的瞬时上行增量，避免内存增长。
async fn wait_or_drain(
    up_rx: &mut mpsc::UnboundedReceiver<HostBridgeUpstream>,
    shutdown_rx: &mut watch::Receiver<bool>,
    dur: Duration,
) -> bool {
    let sleep = tokio::time::sleep(dur);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            _ = &mut sleep => return false,
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    return true;
                }
            }
            maybe_up = up_rx.recv() => {
                if maybe_up.is_none() {
                    return true;
                }
            }
        }
    }
}
