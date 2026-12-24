//! 【微信接入】【TUI 异步客户端】负责发现或异步拉起独立的 `agy-tui wechat daemon` 守护进程，
//! 通过本地 IPC 注册当前 `agy-tui` 实例、周期心跳探活、同步会话状态、收发微信消息并在断线时无损重连。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use sai_core::kernel::tools::im::ImFileKind;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};

use crate::clipboard::LoadedImage;

use super::ipc::{
    BrokerToClient, ClientToBroker, InstanceActivity, OutboundKind, project_name_from_cwd,
};
use super::store::{default_state_dir, load_account, load_broker_endpoint};
use super::{WechatBridgeState, WechatEvent};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(800);
const REGISTER_REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const DAEMON_BOOT_POLL_INTERVAL: Duration = Duration::from_millis(150);
const DAEMON_BOOT_MAX_ATTEMPTS: usize = 30;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(10);
const RECONNECT_BACKOFF_BASE_SECS: u64 = 1;
const RECONNECT_BACKOFF_MAX_SECS: u64 = 10;
const MAX_PENDING_OUTBOUND: usize = 16;
const RECONNECT_ERROR_NOTIFY_THRESHOLD: u32 = 3;

/// 注册到 Broker 时携带的当前会话初始元数据。
#[derive(Debug, Clone)]
pub struct InitialSessionMeta {
    pub cwd: String,
    pub session_id: Option<String>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub activity: InstanceActivity,
}

/// TUI 侧微信 Broker 连接句柄（所有方法非阻塞，不阻塞终端渲染与键盘事件循环）。
pub struct WechatBridgeHandle {
    cmd_tx: mpsc::UnboundedSender<ClientToBroker>,
    shutdown_tx: watch::Sender<bool>,
}

impl WechatBridgeHandle {
    /// 向 Broker 同步当前实例的最新工作区、模型、ACP 会话 ID、标题与活动状态。
    ///
    /// 参数:
    /// - `cwd`: 当前工作目录路径
    /// - `session_id`: 当前 ACP 会话 ID
    /// - `title`: 当前会话标题
    /// - `model`: 当前模型展示名称
    /// - `activity`: 当前交互活动状态
    pub fn update_state(
        &self,
        cwd: String,
        session_id: Option<String>,
        title: Option<String>,
        model: Option<String>,
        activity: InstanceActivity,
    ) {
        let project_name = project_name_from_cwd(&cwd);
        let _ = self.cmd_tx.send(ClientToBroker::UpdateState {
            cwd: Some(cwd),
            project_name: Some(project_name),
            session_id,
            title,
            model,
            activity,
        });
    }

    /// 请求 Broker 将本轮末条正文、权限卡或提问卡带实例来源标识推送给微信用户。
    ///
    /// 参数:
    /// - `kind`: 推送消息类别
    /// - `text`: 待推送文本
    ///
    /// 返回:
    /// - 成功入队返回 `true`
    pub fn send_outbound(&self, kind: OutboundKind, text: String) -> bool {
        if text.trim().is_empty() {
            return false;
        }
        self.cmd_tx
            .send(ClientToBroker::SendOutbound { kind, text })
            .is_ok()
    }

    /// 请求 Broker 向指定微信用户发送即时回执（如权限审批结果、表单纠错提示），不抢占最近会话焦点。
    ///
    /// 参数:
    /// - `to_user_id`: 目标微信用户 ID
    /// - `context_token`: 可选上下文 token
    /// - `text`: 回执内容
    ///
    /// 返回:
    /// - 成功入队返回 `true`
    pub fn send_direct(
        &self,
        to_user_id: String,
        context_token: Option<String>,
        text: String,
    ) -> bool {
        if to_user_id.trim().is_empty() || text.trim().is_empty() {
            return false;
        }
        self.cmd_tx
            .send(ClientToBroker::SendDirect {
                to_user_id,
                context_token,
                text,
            })
            .is_ok()
    }

    /// 【微信接入】【发送文件】向 `to_user_id` 对应的会话 `context_token` 投递本地文件。
    /// `path` 为绝对路径，`caption` 为可选说明，`kind` 为媒体类型，成功入队返回 `true`。
    #[allow(dead_code)]
    pub fn send_file_direct(
        &self,
        to_user_id: String,
        context_token: Option<String>,
        path: PathBuf,
        caption: Option<String>,
        kind: ImFileKind,
    ) -> bool {
        if to_user_id.trim().is_empty() || !path.is_absolute() {
            return false;
        }
        self.cmd_tx
            .send(ClientToBroker::SendFileDirect {
                to_user_id,
                context_token,
                path,
                caption,
                kind,
            })
            .is_ok()
    }

    /// 通知共享守护进程立即从磁盘热重载最新微信登录凭证（扫码重登录后免重启生效）。
    ///
    /// 返回:
    /// - 成功入队返回 `true`
    pub fn reload_account(&self) -> bool {
        self.cmd_tx.send(ClientToBroker::ReloadAccount).is_ok()
    }

    /// 优雅通知 Broker 注销当前实例并关闭本地客户端协程。
    pub fn stop(&self) {
        let _ = self.cmd_tx.send(ClientToBroker::Unregister);
        let _ = self.shutdown_tx.send(true);
    }

    /// 构造用于单元测试的虚拟桥接句柄，直接暴露发往 Broker 的命令通道供断言。
    #[cfg(test)]
    pub fn dummy_for_test(cmd_tx: mpsc::UnboundedSender<ClientToBroker>) -> Self {
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        Self {
            cmd_tx,
            shutdown_tx,
        }
    }
}

/// 【微信接入】【异步连接或拉起守护】校验本地账号后在独立 Tokio 任务中连接共享微信 Broker。
///
/// 参数:
/// - `meta`: 当前 `agy-tui` 会话的初始目录、标题与活动状态
/// - `event_tx`: 主循环微信事件发送端
///
/// 返回:
/// - 账号有效时返回 `(Some(handle), WechatBridgeState::Starting)`；
///   未登录或状态目录异常时返回 `(None, 状态)`，且不拉起任何守护进程
pub fn spawn_bridge(
    meta: InitialSessionMeta,
    event_tx: mpsc::UnboundedSender<WechatEvent>,
) -> (Option<WechatBridgeHandle>, WechatBridgeState) {
    let state_dir = match default_state_dir() {
        Ok(dir) => dir,
        Err(err) => return (None, WechatBridgeState::Error(err.to_string())),
    };
    match load_account(&state_dir) {
        Ok(Some(_)) => {}
        Ok(None) => return (None, WechatBridgeState::NotLoggedIn),
        Err(err) => return (None, WechatBridgeState::Error(format!("{err:#}"))),
    }

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // 1. 异步运行连接、按需拉起守护与断线重连循环，完全不阻塞 TUI 启动
    tokio::spawn(run_bridge_loop(
        state_dir,
        meta,
        event_tx,
        cmd_rx,
        shutdown_rx,
    ));

    (
        Some(WechatBridgeHandle {
            cmd_tx,
            shutdown_tx,
        }),
        WechatBridgeState::Starting,
    )
}

async fn run_bridge_loop(
    state_dir: PathBuf,
    mut meta: InitialSessionMeta,
    event_tx: mpsc::UnboundedSender<WechatEvent>,
    mut cmd_rx: mpsc::UnboundedReceiver<ClientToBroker>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut ever_connected = false;
    let mut consecutive_failures: u32 = 0;
    let mut force_respawn = false;
    let mut pending_outbound: VecDeque<ClientToBroker> = VecDeque::new();

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        // 1. 若账号已被注销，主动停止重连循环
        if !matches!(load_account(&state_dir), Ok(Some(_))) {
            let _ = event_tx.send(WechatEvent::StatusChanged(WechatBridgeState::NotLoggedIn));
            break;
        }

        // 2. 尝试连接既有 Broker；不可达或上次握手遇到失效端点时异步拉起新守护进程
        let connected =
            match connect_or_spawn_broker(&state_dir, force_respawn, &mut shutdown_rx).await {
                Ok(Some(pair)) => {
                    force_respawn = false;
                    pair
                }
                Ok(None) => break,
                Err(err) => {
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    if !ever_connected || consecutive_failures >= RECONNECT_ERROR_NOTIFY_THRESHOLD {
                        let _ = event_tx.send(WechatEvent::StatusChanged(
                            WechatBridgeState::Error(format!("{err:#}")),
                        ));
                    }
                    let delay = compute_reconnect_backoff(consecutive_failures);
                    sleep_or_shutdown(&mut shutdown_rx, delay).await;
                    continue;
                }
            };

        // 3. 建立单次会话连接并收发帧；断线后暂存未送达出站帧并指数退避重连
        match run_connected_session(
            connected.0,
            connected.1,
            &mut meta,
            &mut pending_outbound,
            &event_tx,
            &mut cmd_rx,
            &mut shutdown_rx,
        )
        .await
        {
            Ok(SessionExit::RequestedShutdown) => break,
            Ok(SessionExit::Disconnected) => {
                ever_connected = true;
                consecutive_failures = 1;
                if *shutdown_rx.borrow() {
                    break;
                }
                let _ = event_tx.send(WechatEvent::StatusChanged(WechatBridgeState::Starting));
                let delay = compute_reconnect_backoff(consecutive_failures);
                sleep_or_shutdown(&mut shutdown_rx, delay).await;
            }
            Err(err) => {
                if *shutdown_rx.borrow() {
                    break;
                }
                // 注册握手失败说明 broker.json 指向失效端口或失活进程，下轮强制拉起新守护
                force_respawn = true;
                consecutive_failures = consecutive_failures.saturating_add(1);
                if !ever_connected || consecutive_failures >= RECONNECT_ERROR_NOTIFY_THRESHOLD {
                    let _ = event_tx.send(WechatEvent::StatusChanged(WechatBridgeState::Error(
                        format!("{err:#}"),
                    )));
                }
                let delay = compute_reconnect_backoff(consecutive_failures);
                sleep_or_shutdown(&mut shutdown_rx, delay).await;
            }
        }
    }
}

enum SessionExit {
    RequestedShutdown,
    Disconnected,
}

async fn run_connected_session(
    stream: TcpStream,
    token: String,
    meta: &mut InitialSessionMeta,
    pending_outbound: &mut VecDeque<ClientToBroker>,
    event_tx: &mpsc::UnboundedSender<WechatEvent>,
    cmd_rx: &mut mpsc::UnboundedReceiver<ClientToBroker>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<SessionExit> {
    let _ = stream.set_nodelay(true);
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();

    // 1. 发送 Register 首帧并等待 Broker 分配稳定短编号 `#instance_id`
    let register = ClientToBroker::Register {
        token,
        cwd: meta.cwd.clone(),
        project_name: project_name_from_cwd(&meta.cwd),
        session_id: meta.session_id.clone(),
        title: meta.title.clone(),
        model: meta.model.clone(),
        activity: meta.activity,
    };
    write_frame(&mut write_half, &register).await?;

    let first_line = tokio::time::timeout(REGISTER_REPLY_TIMEOUT, lines.next_line())
        .await
        .context("等待微信守护注册响应超时")?
        .context("读取微信守护注册响应失败")?
        .ok_or_else(|| anyhow::anyhow!("微信守护在注册握手时断开"))?;
    let first_frame: BrokerToClient =
        serde_json::from_str(&first_line).context("解析微信守护注册响应失败")?;
    let BrokerToClient::Registered {
        instance_id,
        mut account_id,
        ..
    } = first_frame
    else {
        bail!("微信守护返回了非法的首帧响应");
    };

    let _ = event_tx.send(WechatEvent::StatusChanged(WechatBridgeState::Running {
        instance_id,
        account_id: account_id.clone(),
    }));

    // 2. 重连成功后先冲刷上次断线时暂存的出站帧，避免回复或热重载通知丢失
    while let Some(queued) = pending_outbound.pop_front() {
        if write_frame(&mut write_half, &queued).await.is_err() {
            pending_outbound.push_front(queued);
            return Ok(SessionExit::Disconnected);
        }
    }

    // 3. 双向转发主循环：上行同步状态与出站消息，下行接收路由入站消息，周期发送 Ping/Pong 探活
    let mut heartbeat_tick = tokio::time::interval(HEARTBEAT_INTERVAL);
    heartbeat_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat_tick.tick().await;
    let mut pong_deadline: Option<tokio::time::Instant> = None;

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    let _ = write_frame(&mut write_half, &ClientToBroker::Unregister).await;
                    return Ok(SessionExit::RequestedShutdown);
                }
            }
            _ = heartbeat_tick.tick() => {
                if pong_deadline.is_none() {
                    if write_frame(&mut write_half, &ClientToBroker::Ping).await.is_err() {
                        return Ok(SessionExit::Disconnected);
                    }
                    pong_deadline = Some(tokio::time::Instant::now() + HEARTBEAT_TIMEOUT);
                }
            }
            _ = sleep_until_opt(pong_deadline) => {
                // 心跳超期无应答，判定本地守护僵死并触发重连或重启
                return Ok(SessionExit::Disconnected);
            }
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    let _ = write_frame(&mut write_half, &ClientToBroker::Unregister).await;
                    return Ok(SessionExit::RequestedShutdown);
                };
                if let ClientToBroker::UpdateState {
                    ref cwd,
                    ref session_id,
                    ref title,
                    ref model,
                    activity,
                    ..
                } = cmd
                {
                    if let Some(new_cwd) = cwd {
                        meta.cwd = new_cwd.clone();
                    }
                    meta.session_id = session_id.clone();
                    meta.title = title.clone();
                    meta.model = model.clone();
                    meta.activity = activity;
                }
                let is_unregister = matches!(cmd, ClientToBroker::Unregister);
                if write_frame(&mut write_half, &cmd).await.is_err() {
                    if is_unregister {
                        return Ok(SessionExit::RequestedShutdown);
                    }
                    stash_retryable_cmd(pending_outbound, cmd);
                    return Ok(SessionExit::Disconnected);
                }
                if is_unregister {
                    return Ok(SessionExit::RequestedShutdown);
                }
            }
            next_line = lines.next_line() => {
                let Ok(Some(line)) = next_line else {
                    return Ok(SessionExit::Disconnected);
                };
                // 收到守护侧任意有效帧均证明链路存活，清除挂起的心跳超时
                pong_deadline = None;
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(frame) = serde_json::from_str::<BrokerToClient>(trimmed) else {
                    continue;
                };
                match frame {
                    BrokerToClient::Inbound {
                        from_user_id,
                        context_token,
                        text,
                        images,
                    } => {
                        let loaded: Vec<LoadedImage> =
                            images.into_iter().map(LoadedImage::from).collect();
                        if event_tx
                            .send(WechatEvent::Inbound {
                                from_user_id,
                                context_token,
                                text,
                                images: loaded,
                            })
                            .is_err()
                        {
                            return Ok(SessionExit::RequestedShutdown);
                        }
                    }
                    BrokerToClient::DaemonStatus {
                        healthy,
                        expired,
                        account_id: updated_acc,
                        message,
                    } => {
                        if let Some(acc) = updated_acc.filter(|s| !s.trim().is_empty()) {
                            account_id = acc;
                        }
                        let st = if healthy {
                            WechatBridgeState::Running {
                                instance_id,
                                account_id: account_id.clone(),
                            }
                        } else if expired {
                            WechatBridgeState::SessionExpired {
                                account_id: account_id.clone(),
                            }
                        } else {
                            WechatBridgeState::Error(message)
                        };
                        let _ = event_tx.send(WechatEvent::StatusChanged(st));
                    }
                    BrokerToClient::OutboundError { error } => {
                        let _ = event_tx.send(WechatEvent::OutboundError(error));
                    }
                    BrokerToClient::Pong | BrokerToClient::Registered { .. } => {}
                }
            }
        }
    }
}

/// 在断线瞬间保留重要出站或凭证热重载指令，供重连成功后补发。
fn stash_retryable_cmd(queue: &mut VecDeque<ClientToBroker>, cmd: ClientToBroker) {
    if !matches!(
        cmd,
        ClientToBroker::SendOutbound { .. }
            | ClientToBroker::SendDirect { .. }
            | ClientToBroker::SendFileDirect { .. }
            | ClientToBroker::ReloadAccount
    ) {
        return;
    }
    while queue.len() >= MAX_PENDING_OUTBOUND {
        queue.pop_front();
    }
    queue.push_back(cmd);
}

/// 尝试连接已有 Broker；不可达或需要强制重建时拉起独立 `agy-tui wechat daemon` 子进程并等待其就绪。
async fn connect_or_spawn_broker(
    state_dir: &Path,
    force_respawn: bool,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<Option<(TcpStream, String)>> {
    let previous_ep = load_broker_endpoint(state_dir).ok().flatten();
    if !force_respawn && let Some(pair) = try_connect_existing(state_dir, None).await {
        return Ok(Some(pair));
    }

    spawn_detached_daemon()?;

    let ignored = if force_respawn {
        previous_ep.map(|ep| (ep.port, ep.token))
    } else {
        None
    };

    for _ in 0..DAEMON_BOOT_MAX_ATTEMPTS {
        if *shutdown_rx.borrow() {
            return Ok(None);
        }
        sleep_or_shutdown(shutdown_rx, DAEMON_BOOT_POLL_INTERVAL).await;
        if *shutdown_rx.borrow() {
            return Ok(None);
        }
        if let Some(pair) = try_connect_existing(state_dir, ignored.as_ref()).await {
            return Ok(Some(pair));
        }
    }
    bail!("启动微信守护进程超时，请检查账号凭证或手动运行 `agy-tui wechat status`")
}

async fn try_connect_existing(
    state_dir: &Path,
    ignore_endpoint: Option<&(u16, String)>,
) -> Option<(TcpStream, String)> {
    let ep = load_broker_endpoint(state_dir).ok()??;
    if ep.port == 0 || ep.token.trim().is_empty() {
        return None;
    }
    if let Some((bad_port, bad_token)) = ignore_endpoint
        && ep.port == *bad_port
        && ep.token == *bad_token
    {
        return None;
    }
    // 1. Unix 下先校验守护 PID 是否仍存活，直接跳过陈旧 broker.json 避免误连被复用的端口
    if !is_pid_alive(ep.pid) {
        return None;
    }
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(("127.0.0.1", ep.port)))
        .await
        .ok()?
        .ok()?;
    Some((stream, ep.token))
}

#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let res = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if res == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn is_pid_alive(pid: u32) -> bool {
    pid != 0
}

/// 【微信接入】【脱离终端拉起守护】以独立会话进程方式启动 `agy-tui wechat daemon`，
/// 并通过轻量回收线程等待退出，避免首个 `agy-tui` 退出影响守护或残留僵尸进程。
fn spawn_detached_daemon() -> Result<()> {
    let exe = std::env::current_exe().context("无法获取当前 agy-tui 可执行文件路径")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["wechat", "daemon"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    let mut child = cmd.spawn().context("无法拉起独立微信守护进程")?;
    let _ = std::thread::Builder::new()
        .name("wechat-daemon-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

/// 计算本地桥接重连的指数退避时长（1s -> 2s -> 4s -> 8s -> 10s）。
fn compute_reconnect_backoff(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(4);
    let secs = RECONNECT_BACKOFF_BASE_SECS
        .saturating_mul(1u64 << shift)
        .min(RECONNECT_BACKOFF_MAX_SECS);
    Duration::from_secs(secs)
}

async fn write_frame(
    write_half: &mut tokio::net::tcp::OwnedWriteHalf,
    frame: &ClientToBroker,
) -> Result<()> {
    let mut payload = serde_json::to_string(frame)?;
    payload.push('\n');
    write_half.write_all(payload.as_bytes()).await?;
    write_half.flush().await?;
    Ok(())
}

async fn sleep_until_opt(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(dl) => tokio::time::sleep_until(dl).await,
        None => std::future::pending::<()>().await,
    }
}

async fn sleep_or_shutdown(shutdown_rx: &mut watch::Receiver<bool>, delay: Duration) {
    tokio::select! {
        _ = shutdown_rx.changed() => {}
        _ = tokio::time::sleep(delay) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_backoff_grows_exponentially_with_cap() {
        assert_eq!(compute_reconnect_backoff(1), Duration::from_secs(1));
        assert_eq!(compute_reconnect_backoff(2), Duration::from_secs(2));
        assert_eq!(compute_reconnect_backoff(3), Duration::from_secs(4));
        assert_eq!(compute_reconnect_backoff(4), Duration::from_secs(8));
        assert_eq!(compute_reconnect_backoff(5), Duration::from_secs(10));
        assert_eq!(compute_reconnect_backoff(20), Duration::from_secs(10));
    }

    /// 验证文件帧要求明确接收人和绝对路径，断线补发保留原始请求。
    #[test]
    fn send_file_retry_keeps_original_destination_and_media() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let bridge = WechatBridgeHandle::dummy_for_test(tx);
        let path = std::env::temp_dir().join("shot.png");
        assert!(!bridge.send_file_direct(" ".into(), None, path.clone(), None, ImFileKind::Image));
        assert!(!bridge.send_file_direct(
            "peer".into(),
            None,
            "relative".into(),
            None,
            ImFileKind::Auto
        ));
        assert!(bridge.send_file_direct(
            "peer".into(),
            None,
            path.clone(),
            Some("图片".into()),
            ImFileKind::Image
        ));
        let mut queue = VecDeque::new();
        stash_retryable_cmd(&mut queue, rx.try_recv().unwrap());
        assert!(
            matches!(queue.pop_front(), Some(ClientToBroker::SendFileDirect {
            to_user_id, path: queued_path, caption, kind: ImFileKind::Image, ..
        }) if to_user_id == "peer" && queued_path == path && caption.as_deref() == Some("图片"))
        );
    }

    #[test]
    fn stashes_only_retryable_outbound_and_reload_cmds_with_cap() {
        let mut q = VecDeque::new();
        stash_retryable_cmd(&mut q, ClientToBroker::Ping);
        assert!(q.is_empty());

        for i in 0..(MAX_PENDING_OUTBOUND + 4) {
            stash_retryable_cmd(
                &mut q,
                ClientToBroker::SendOutbound {
                    kind: OutboundKind::TurnReply,
                    text: format!("msg-{i}"),
                },
            );
        }
        assert_eq!(q.len(), MAX_PENDING_OUTBOUND);
        match q.front() {
            Some(ClientToBroker::SendOutbound { text, .. }) => assert_eq!(text, "msg-4"),
            other => panic!("unexpected front item: {other:?}"),
        }
    }
}
