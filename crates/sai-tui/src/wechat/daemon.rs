//! 【微信接入】【独立 Broker 守护进程】单一长轮询进程服务多个 `agy-tui` 实例：
//! 通过 `127.0.0.1` JSON-lines IPC 接收实例注册、状态同步、心跳保活与凭证热重载，
//! 按最近会话策略路由入站消息，并在全部客户端断开且宽限期届满后优雅退出释放运行锁。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use sai_core::kernel::tools::im::{ImFileKind, ImFileRequest};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc, watch};

use super::client::WechatClient;
use super::diag::{log_error, log_info};
use super::ipc::{BrokerToClient, ClientToBroker};
use super::media::{OutboundMediaKind, send_local_media};
use super::poller::run_poll_loop;
use super::router::SessionRouter;
use super::store::{
    BrokerEndpoint, RuntimeLock, WechatContext, load_account, load_context,
    remove_broker_endpoint_if_owned, save_broker_endpoint,
};

const REGISTER_TIMEOUT: Duration = Duration::from_secs(5);
const INITIAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const IDLE_EXIT_GRACE: Duration = Duration::from_secs(30);
const GRACEFUL_POLL_STOP_TIMEOUT: Duration = Duration::from_secs(3);

/// 守护进程串行发送的消息内容。
#[derive(Debug, Clone)]
pub(super) enum OutboundPayload {
    Text(String),
    File(ImFileRequest),
}

/// 守护进程内部出站投递任务。
#[derive(Debug, Clone)]
pub(super) struct BrokerOutboundTask {
    pub to_user_id: String,
    pub context_token: Option<String>,
    pub payload: OutboundPayload,
    pub source_instance: Option<u32>,
}

/// 守护进程当前未恢复的告警状态（用于防刷屏与新连接实例即时同步）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BrokerAlert {
    pub expired: bool,
    pub message: String,
}

/// 守护进程共享的多实例路由与在线连接表。
pub(super) struct BrokerState {
    pub router: SessionRouter,
    pub clients: HashMap<u32, mpsc::UnboundedSender<BrokerToClient>>,
    pub last_peer: Option<WechatContext>,
    pub account_id: String,
    pub account_saved_at: String,
    pub active_alert: Option<BrokerAlert>,
    pub ever_had_client: bool,
}

impl BrokerState {
    pub(super) fn new(
        account_id: String,
        account_saved_at: String,
        last_peer: Option<WechatContext>,
    ) -> Self {
        Self {
            router: SessionRouter::default(),
            clients: HashMap::new(),
            last_peer,
            account_id,
            account_saved_at,
            active_alert: None,
            ever_had_client: false,
        }
    }
}

/// 守护进程退出时自动清理自身 `broker.json` 端点文件的 RAII 守卫。
struct EndpointGuard {
    state_dir: PathBuf,
    pid: u32,
}

impl Drop for EndpointGuard {
    fn drop(&mut self) {
        remove_broker_endpoint_if_owned(&self.state_dir, self.pid);
    }
}

/// 【微信接入】【启动独立守护】获取全局运行锁、绑定本地 IPC 端口、启动微信长轮询与出站协程，
/// 并在全部 `agy-tui` 实例断开且宽限期结束后优雅退出。
///
/// 参数:
/// - `state_dir`: 微信状态持久化目录
///
/// 返回:
/// - 正常退出或已有另一守护持有运行锁时返回 `Ok(())`；启动失败返回错误
pub async fn run_daemon(state_dir: &Path) -> Result<()> {
    // 1. 获取全局单实例运行锁，若已有守护运行则直接静默成功退出（防并发拉起竞态）
    let Some(_lock) = RuntimeLock::try_acquire(state_dir)? else {
        return Ok(());
    };

    // 2. 加载已登录微信账号与最近会话上下文
    let account = load_account(state_dir)?
        .ok_or_else(|| anyhow::anyhow!("尚未登录微信账号，无法启动微信守护进程"))?;
    let initial_peer = load_context(state_dir).ok().flatten().or_else(|| {
        account.user_id.clone().map(|uid| WechatContext {
            to_user_id: uid,
            context_token: None,
            updated_at: account.saved_at.clone(),
        })
    });

    // 3. 绑定本地环回随机端口并持久化鉴权令牌到 broker.json（退出时自动清理）
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("绑定微信守护本地 IPC 端口失败")?;
    let port = listener.local_addr()?.port();
    let token = hex::encode(rand::random::<[u8; 16]>());
    let pid = std::process::id();
    save_broker_endpoint(
        state_dir,
        &BrokerEndpoint {
            port,
            token: token.clone(),
            pid,
        },
    )?;
    let _endpoint_guard = EndpointGuard {
        state_dir: state_dir.to_path_buf(),
        pid,
    };

    log_info(
        state_dir,
        "IPC 就绪",
        &format!(
            "监听 127.0.0.1:{port} pid={pid} account={}",
            account.account_id
        ),
    );

    let state = Arc::new(Mutex::new(BrokerState::new(
        account.account_id.clone(),
        account.saved_at.clone(),
        initial_peer,
    )));
    let idle_notify = Arc::new(Notify::new());
    let reload_notify = Arc::new(Notify::new());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (outbound_tx, outbound_rx) = mpsc::unbounded_channel();

    // 4. 启动微信出站发送协程与 iLink 长轮询自愈协程（共享可热更新的 WechatClient）
    let shared_client = Arc::new(RwLock::new(WechatClient::from_account(
        &account,
        Some(state_dir.to_path_buf()),
    )));
    let outbound_handle = tokio::spawn(run_outbound_loop(
        state_dir.to_path_buf(),
        shared_client.clone(),
        state.clone(),
        outbound_rx,
        shutdown_rx.clone(),
    ));
    let poll_handle = tokio::spawn(run_poll_loop(
        state_dir.to_path_buf(),
        account,
        shared_client,
        state.clone(),
        outbound_tx.clone(),
        idle_notify.clone(),
        reload_notify.clone(),
        shutdown_rx.clone(),
    ));

    // 5. 运行本地 IPC 主循环，直至全部客户端断开且空闲宽限期届满
    serve_broker(
        state_dir.to_path_buf(),
        listener,
        token,
        state,
        outbound_tx,
        idle_notify,
        reload_notify,
        shutdown_rx,
        INITIAL_CONNECT_TIMEOUT,
        IDLE_EXIT_GRACE,
    )
    .await;

    // 6. 优雅停机：给长轮询协程短暂窗口调用 notifyStop 通知服务端下线
    log_info(
        state_dir,
        "守护退出",
        "所有客户端已断开且空闲宽限期届满，准备退出",
    );
    let _ = shutdown_tx.send(true);
    let mut poll_handle = poll_handle;
    if tokio::time::timeout(GRACEFUL_POLL_STOP_TIMEOUT, &mut poll_handle)
        .await
        .is_err()
    {
        poll_handle.abort();
    }
    outbound_handle.abort();
    Ok(())
}

/// 【微信接入】【IPC 主循环】接受 `agy-tui` 客户端连接并驱动空闲自动退出计时器。
#[allow(clippy::too_many_arguments)]
async fn serve_broker(
    state_dir: PathBuf,
    listener: TcpListener,
    token: String,
    state: Arc<Mutex<BrokerState>>,
    outbound_tx: mpsc::UnboundedSender<BrokerOutboundTask>,
    idle_notify: Arc<Notify>,
    reload_notify: Arc<Notify>,
    mut shutdown_rx: watch::Receiver<bool>,
    initial_timeout: Duration,
    idle_grace: Duration,
) {
    let mut idle_deadline = Some(tokio::time::Instant::now() + initial_timeout);

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let Ok((stream, _addr)) = accepted else {
                    continue;
                };
                let _ = stream.set_nodelay(true);
                let conn_state_dir = state_dir.clone();
                let conn_token = token.clone();
                let conn_state = state.clone();
                let conn_outbound = outbound_tx.clone();
                let conn_notify = idle_notify.clone();
                let conn_reload = reload_notify.clone();
                let conn_shutdown = shutdown_rx.clone();
                tokio::spawn(async move {
                    let _ = handle_client_conn(
                        conn_state_dir,
                        stream,
                        conn_token,
                        conn_state,
                        conn_outbound,
                        conn_notify,
                        conn_reload,
                        conn_shutdown,
                    )
                    .await;
                });
            }
            _ = idle_notify.notified() => {
                let guard = state.lock().expect("broker state lock poisoned");
                if guard.router.is_empty() {
                    let grace = if guard.ever_had_client {
                        idle_grace
                    } else {
                        initial_timeout
                    };
                    idle_deadline = Some(tokio::time::Instant::now() + grace);
                } else {
                    idle_deadline = None;
                }
            }
            _ = sleep_until_opt(idle_deadline) => {
                let is_empty = state.lock().expect("broker state lock poisoned").router.is_empty();
                if is_empty {
                    break;
                }
                idle_deadline = None;
            }
        }
    }
}

/// 【微信接入】【处理单个客户端连接】鉴权注册、维护读写协程与心跳应答，并在任一方向断链时自动注销实例。
#[allow(clippy::too_many_arguments)]
async fn handle_client_conn(
    state_dir: PathBuf,
    stream: TcpStream,
    expected_token: String,
    state: Arc<Mutex<BrokerState>>,
    outbound_tx: mpsc::UnboundedSender<BrokerOutboundTask>,
    idle_notify: Arc<Notify>,
    reload_notify: Arc<Notify>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();

    // 1. 首帧必须在超时内完成鉴权并注册会话元信息
    let first_line = tokio::time::timeout(REGISTER_TIMEOUT, lines.next_line())
        .await
        .context("等待客户端注册超时")?
        .context("读取客户端注册帧失败")?
        .ok_or_else(|| anyhow::anyhow!("客户端在注册前关闭连接"))?;
    let first_msg: ClientToBroker =
        serde_json::from_str(&first_line).context("解析客户端注册帧失败")?;
    let ClientToBroker::Register {
        token,
        cwd,
        project_name,
        session_id,
        title,
        model,
        activity,
    } = first_msg
    else {
        bail!("首帧必须为 Register");
    };
    if token != expected_token {
        bail!("客户端鉴权令牌不匹配");
    }

    // 2. 分配实例短编号、登记下行通道并通知主循环取消空闲倒计时
    let (client_tx, mut client_rx) = mpsc::unbounded_channel::<BrokerToClient>();
    let (instance_id, account_id, account_saved_at, peer_user_id, active_alert) = {
        let mut guard = state.lock().expect("broker state lock poisoned");
        let id = guard
            .router
            .register(cwd, project_name, session_id, title, model, activity);
        guard.ever_had_client = true;
        guard.clients.insert(id, client_tx.clone());
        let acc_id = guard.account_id.clone();
        let saved_at = guard.account_saved_at.clone();
        let peer = guard.last_peer.as_ref().map(|p| p.to_user_id.clone());
        let alert = guard.active_alert.clone();
        (id, acc_id, saved_at, peer, alert)
    };
    idle_notify.notify_one();

    // 若新实例接入时磁盘上已有较新扫码凭证，立即唤醒轮询协程热重载
    if let Ok(Some(disk_acc)) = load_account(&state_dir)
        && (disk_acc.account_id != account_id || disk_acc.saved_at != account_saved_at)
    {
        reload_notify.notify_one();
    }

    let _ = client_tx.send(BrokerToClient::Registered {
        instance_id,
        account_id,
        peer_user_id,
    });
    if let Some(alert) = active_alert {
        let _ = client_tx.send(BrokerToClient::DaemonStatus {
            healthy: false,
            expired: alert.expired,
            account_id: None,
            message: alert.message,
        });
    }

    // 3. 启动独立下行写入协程，将路由消息、心跳应答与状态通知序列化为 JSON-lines 发回客户端
    let mut writer_shutdown = shutdown_rx.clone();
    let mut writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = writer_shutdown.changed() => {
                    if *writer_shutdown.borrow() {
                        break;
                    }
                }
                maybe_msg = client_rx.recv() => {
                    let Some(msg) = maybe_msg else { break; };
                    let Ok(mut payload) = serde_json::to_string(&msg) else {
                        continue;
                    };
                    payload.push('\n');
                    if write_half.write_all(payload.as_bytes()).await.is_err() {
                        break;
                    }
                    if write_half.flush().await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    // 4. 持续读取客户端上报的状态同步、心跳与出站发送请求；下行写入协程一旦断开也立即清理
    loop {
        let next_line = tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            _ = &mut writer_task => {
                break;
            }
            res = lines.next_line() => res,
        };
        let Ok(Some(line)) = next_line else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(cmd) = serde_json::from_str::<ClientToBroker>(trimmed) else {
            continue;
        };
        match cmd {
            ClientToBroker::UpdateState {
                cwd,
                project_name,
                session_id,
                title,
                model,
                activity,
            } => {
                let mut guard = state.lock().expect("broker state lock poisoned");
                guard.router.update_state(
                    instance_id,
                    cwd,
                    project_name,
                    session_id,
                    title,
                    model,
                    activity,
                );
            }
            ClientToBroker::SendOutbound { kind, text } => {
                let (formatted, peer) = {
                    let mut guard = state.lock().expect("broker state lock poisoned");
                    let formatted = guard.router.prepare_outbound(instance_id, kind, &text);
                    (formatted, guard.last_peer.clone())
                };
                if let Some(peer) = peer
                    && !peer.to_user_id.trim().is_empty()
                    && !formatted.trim().is_empty()
                {
                    let _ = outbound_tx.send(BrokerOutboundTask {
                        to_user_id: peer.to_user_id,
                        context_token: peer.context_token,
                        payload: OutboundPayload::Text(formatted),
                        source_instance: Some(instance_id),
                    });
                }
            }
            ClientToBroker::SendDirect {
                to_user_id,
                context_token,
                text,
            } => {
                if !to_user_id.trim().is_empty() && !text.trim().is_empty() {
                    let _ = outbound_tx.send(BrokerOutboundTask {
                        to_user_id,
                        context_token,
                        payload: OutboundPayload::Text(text),
                        source_instance: Some(instance_id),
                    });
                }
            }
            ClientToBroker::SendFileDirect {
                to_user_id,
                context_token,
                path,
                caption,
                kind,
            } => {
                if to_user_id.trim().is_empty() || !path.is_absolute() {
                    let _ = client_tx.send(BrokerToClient::OutboundError {
                        error: "发送文件需要明确的接收人和绝对路径".into(),
                    });
                    continue;
                }
                let _ = outbound_tx.send(BrokerOutboundTask {
                    to_user_id,
                    context_token,
                    payload: OutboundPayload::File(ImFileRequest {
                        path,
                        caption,
                        kind,
                    }),
                    source_instance: Some(instance_id),
                });
            }
            ClientToBroker::Ping => {
                if client_tx.send(BrokerToClient::Pong).is_err() {
                    break;
                }
            }
            ClientToBroker::ReloadAccount => {
                reload_notify.notify_one();
            }
            ClientToBroker::Unregister => break,
            ClientToBroker::Register { .. } => {}
        }
    }

    // 5. 断开清理：停止下行协程、注销实例并通知主循环检查是否全部断开
    writer_task.abort();
    {
        let mut guard = state.lock().expect("broker state lock poisoned");
        guard.clients.remove(&instance_id);
        guard.router.unregister(instance_id);
    }
    idle_notify.notify_one();
    Ok(())
}

/// 【微信接入】【出站发送协程】从 `outbound_rx` 串行接收文本和文件，用 `shared_client` 中的最新客户端发送。
/// 失败时写入 `state_dir` 日志并通过 `state` 通知发起实例，收到 `shutdown_rx` 信号后退出，无返回值。
async fn run_outbound_loop(
    state_dir: PathBuf,
    shared_client: Arc<RwLock<WechatClient>>,
    state: Arc<Mutex<BrokerState>>,
    mut outbound_rx: mpsc::UnboundedReceiver<BrokerOutboundTask>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            maybe_task = outbound_rx.recv() => {
                let Some(task) = maybe_task else { break; };
                let client = shared_client
                    .read()
                    .expect("wechat client lock poisoned")
                    .clone();
                // 1. 【微信接入】【出站投递】共用串行队列，文件校验、加密和上传复用媒体发送流程
                let recipient = &task.to_user_id;
                let context = task.context_token.as_deref();
                let result = match task.payload {
                    OutboundPayload::Text(text) => client.send_text(recipient, &text, context)
                        .await.map_err(|err| format!("发送微信文本失败：{err:#}")),
                    OutboundPayload::File(file) => {
                        let kind = match file.kind {
                            ImFileKind::Auto => OutboundMediaKind::infer_from_path(&file.path),
                            ImFileKind::File => OutboundMediaKind::File,
                            ImFileKind::Image => OutboundMediaKind::Image,
                            ImFileKind::Video => OutboundMediaKind::Video,
                        };
                        send_local_media(&client, recipient, context, &file.path, file.caption.as_deref(), kind)
                            .await.map(|_| ()).map_err(|_| "发送微信文件失败，请检查文件类型、大小及会话状态".to_owned())
                    }
                };

                // 2. 【微信接入】【出站投递】仅向来源实例报告错误，文件错误不包含上传地址和凭据
                if let Err(err_text) = result {
                    log_error(&state_dir, "出站发送", &err_text);
                    if let Some(src_id) = task.source_instance {
                        let maybe_tx = state
                            .lock()
                            .expect("broker state lock poisoned")
                            .clients
                            .get(&src_id)
                            .cloned();
                        if let Some(tx) = maybe_tx {
                            let _ = tx.send(BrokerToClient::OutboundError { error: err_text });
                        }
                    }
                }
            }
        }
    }
}

async fn sleep_until_opt(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(dl) => tokio::time::sleep_until(dl).await,
        None => std::future::pending::<()>().await,
    }
}

#[cfg(test)]
#[path = "daemon_tests.rs"]
mod tests;
