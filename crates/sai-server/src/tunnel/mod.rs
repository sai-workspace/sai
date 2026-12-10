//! 【远程网关】【隧道生命周期管理】协调 `cloudflared` 子进程启停、Quick Tunnel 域名提取、
//! 公网 `/health` 指向性自检、以及域名变更时向已配对手机推送 HMAC 签名通告。

pub mod cloudflared;
pub mod lan;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use tokio::sync::{mpsc, oneshot};

use crate::auth::AuthManager;
use crate::protocol::dto::{HealthResponse, TunnelMode};
use crate::push::PushQueueManager;

/// 隧道当前运行状态快照。
#[derive(Debug, Clone)]
pub struct TunnelStateSnapshot {
    pub mode: TunnelMode,
    pub state: String,
    pub public_url: Option<String>,
    pub public_url_verified: bool,
    pub error: Option<String>,
}

impl Default for TunnelStateSnapshot {
    fn default() -> Self {
        Self {
            mode: TunnelMode::LocalOnly,
            state: "stopped".to_owned(),
            public_url: None,
            public_url_verified: false,
            error: None,
        }
    }
}

struct TunnelRuntime {
    snapshot: TunnelStateSnapshot,
    stop_tx: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

/// 线程安全的 `cloudflared` 隧道管理器。
pub struct TunnelManager {
    explicit_binary: Option<PathBuf>,
    allow_auto_download: bool,
    auth: Arc<AuthManager>,
    push: Arc<PushQueueManager>,
    runtime: Arc<Mutex<TunnelRuntime>>,
}

impl TunnelManager {
    /// 创建隧道管理器实例。
    ///
    /// 参数:
    /// - `explicit_binary`: 可选自定义 `cloudflared` 二进制路径
    /// - `allow_auto_download`: 缺失时是否自动下载官方 `cloudflared`
    /// - `auth`: 共享认证管理器（用于公网校验成功后签名通告）
    /// - `push`: 共享推送队列管理器（用于推送域名变更通告）
    ///
    /// 返回:
    /// - 初始化后的 `TunnelManager`
    pub fn new(
        explicit_binary: Option<PathBuf>,
        allow_auto_download: bool,
        auth: Arc<AuthManager>,
        push: Arc<PushQueueManager>,
    ) -> Self {
        Self {
            explicit_binary,
            allow_auto_download,
            auth,
            push,
            runtime: Arc::new(Mutex::new(TunnelRuntime {
                snapshot: TunnelStateSnapshot::default(),
                stop_tx: None,
                task: None,
            })),
        }
    }

    /// 获取当前隧道状态快照。
    pub fn snapshot(&self) -> TunnelStateSnapshot {
        self.runtime
            .lock()
            .expect("TunnelManager 锁中毒")
            .snapshot
            .clone()
    }

    /// 停止当前运行中的 `cloudflared` 隧道（保留已配对设备，不撤销任何 Token）。
    pub fn stop(&self) {
        let mut guard = self.runtime.lock().expect("TunnelManager 锁中毒");
        if let Some(tx) = guard.stop_tx.take() {
            let _ = tx.send(());
        }
        guard.snapshot = TunnelStateSnapshot::default();
    }

    /// 【远程网关】【优雅关闭】停止当前 `cloudflared` 隧道并在限时内等待子进程完全终止，
    /// 超时则中止后台任务并依赖 `kill_on_drop(true)` 强制回收子进程。
    pub async fn stop_and_wait(&self) {
        // 1. 取出停止信号与后台任务句柄并重置状态快照
        let task = {
            let mut guard = self.runtime.lock().expect("TunnelManager 锁中毒");
            if let Some(tx) = guard.stop_tx.take() {
                let _ = tx.send(());
            }
            guard.snapshot = TunnelStateSnapshot::default();
            guard.task.take()
        };
        // 2. 限时等待子进程完成 kill 与回收，超时直接 abort 任务触发 kill_on_drop
        if let Some(mut handle) = task
            && tokio::time::timeout(Duration::from_secs(2), &mut handle)
                .await
                .is_err()
        {
            handle.abort();
        }
    }

    /// 启动 Quick Tunnel 或固定命名隧道，并在后台任务中监控进程输出与公网 `/health` 验证。
    ///
    /// 参数:
    /// - `gateway_port`: 仅绑定本机回环的网关端口
    /// - `mode`: 隧道模式（`QuickTunnel` 或 `NamedTunnel`）
    /// - `token`: 固定命名隧道 Token（仅 `NamedTunnel` 必填）
    /// - `fixed_public_url`: 固定命名隧道绑定的公网 HTTPS Origin（仅 `NamedTunnel` 必填）
    ///
    /// 返回:
    /// - 参数校验通过并成功派发后台任务时返回 `Ok(())`
    pub async fn start(
        &self,
        gateway_port: u16,
        mode: TunnelMode,
        token: Option<String>,
        fixed_public_url: Option<String>,
    ) -> Result<()> {
        // 1. 校验模式参数并先停止旧隧道
        if mode == TunnelMode::LocalOnly {
            self.stop_and_wait().await;
            return Ok(());
        }
        let normalized_fixed_url = if mode == TunnelMode::NamedTunnel {
            let tok = token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("固定命名隧道必须提供 Cloudflare Tunnel Token"))?;
            let _ = tok;
            let raw_url = fixed_public_url
                .as_deref()
                .map(str::trim)
                .filter(|s| s.starts_with("https://"))
                .ok_or_else(|| anyhow::anyhow!("固定命名隧道必须提供 https:// 公网地址"))?;
            Some(raw_url.trim_end_matches('/').to_owned())
        } else {
            None
        };

        self.stop_and_wait().await;

        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        {
            let mut guard = self.runtime.lock().expect("TunnelManager 锁中毒");
            guard.stop_tx = Some(stop_tx);
            guard.snapshot = TunnelStateSnapshot {
                mode,
                state: "starting".to_owned(),
                public_url: normalized_fixed_url.clone(),
                public_url_verified: false,
                error: None,
            };
        }

        // 2. 在后台异步定位/下载 cloudflared 并拉起子进程
        let runtime = self.runtime.clone();
        let auth = self.auth.clone();
        let push = self.push.clone();
        let explicit = self.explicit_binary.clone();
        let allow_dl = self.allow_auto_download;
        let local_url = format!("http://127.0.0.1:{gateway_port}");

        let handle = tokio::spawn(async move {
            let binary = tokio::select! {
                _ = &mut stop_rx => return,
                res = cloudflared::ensure_cloudflared(explicit.as_deref(), allow_dl) => match res {
                    Ok(p) => p,
                    Err(err) => {
                        set_tunnel_error(&runtime, err.to_string());
                        return;
                    }
                },
            };

            let (log_tx, mut log_rx) = mpsc::unbounded_channel::<String>();
            let mut child = match cloudflared::spawn_cloudflared(
                &binary,
                &local_url,
                token.as_deref().filter(|_| mode == TunnelMode::NamedTunnel),
                log_tx,
            ) {
                Ok(c) => c,
                Err(err) => {
                    set_tunnel_error(&runtime, err.to_string());
                    return;
                }
            };

            // 固定隧道已知目标域名，立即启动异步公网可达性探测
            if let Some(fixed) = normalized_fixed_url.clone() {
                spawn_verify_origin(fixed, auth.clone(), push.clone(), runtime.clone());
            }

            let mut discovered_quick = false;
            loop {
                tokio::select! {
                    _ = &mut stop_rx => {
                        let _ = child.kill().await;
                        break;
                    }
                    maybe_line = log_rx.recv() => {
                        let Some(line) = maybe_line else { break; };
                        if mode == TunnelMode::QuickTunnel
                            && !discovered_quick
                            && let Some(origin) = cloudflared::extract_quick_tunnel_origin(&line)
                        {
                            discovered_quick = true;
                            {
                                let mut g = runtime.lock().expect("TunnelManager 锁中毒");
                                g.snapshot.public_url = Some(origin.clone());
                                g.snapshot.state = "verifying".to_owned();
                            }
                            spawn_verify_origin(origin, auth.clone(), push.clone(), runtime.clone());
                        }
                    }
                    exit = child.wait() => {
                        let reason = match exit {
                            Ok(status) => format!("cloudflared 进程已退出（{status}）"),
                            Err(err) => format!("等待 cloudflared 进程失败: {err}"),
                        };
                        set_tunnel_error(&runtime, reason);
                        break;
                    }
                }
            }
        });

        {
            let mut guard = self.runtime.lock().expect("TunnelManager 锁中毒");
            guard.task = Some(handle);
        }

        Ok(())
    }
}

/// 异步探测 `origin/health` 确认公网隧道已路由至本机当前 `gateway_id` 实例。
fn spawn_verify_origin(
    origin: String,
    auth: Arc<AuthManager>,
    push: Arc<PushQueueManager>,
    runtime: Arc<Mutex<TunnelRuntime>>,
) {
    tokio::spawn(async move {
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            .build()
        {
            Ok(c) => c,
            Err(_) => return,
        };
        let health_url = format!("{origin}/health");
        let expected_id = auth.gateway_id().to_owned();

        // 最多重试 12 次（覆盖 Cloudflare 新子域名 DNS 传播延迟）
        for _ in 0..12 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let still_same = {
                let g = runtime.lock().expect("TunnelManager 锁中毒");
                g.snapshot.public_url.as_deref() == Some(origin.as_str())
            };
            if !still_same {
                return;
            }
            if let Ok(resp) = client.get(&health_url).send().await
                && resp.status().is_success()
                && let Ok(body) = resp.json::<HealthResponse>().await
                && body.gateway_id == expected_id
            {
                let updates = auth.confirm_verified_public_origin(&origin);
                if !updates.is_empty() {
                    push.announce_origin_updates(updates);
                }
                let mut g = runtime.lock().expect("TunnelManager 锁中毒");
                if g.snapshot.public_url.as_deref() == Some(origin.as_str()) {
                    g.snapshot.public_url_verified = true;
                    g.snapshot.state = "ready".to_owned();
                    g.snapshot.error = None;
                }
                return;
            }
        }

        // 若 DNS 仍未在本机解析通过，允许保留公网地址并标记为 unverified（手机端仍可能直连）
        let mut g = runtime.lock().expect("TunnelManager 锁中毒");
        if g.snapshot.public_url.as_deref() == Some(origin.as_str())
            && !g.snapshot.public_url_verified
        {
            g.snapshot.state = "ready".to_owned();
        }
    });
}

fn set_tunnel_error(runtime: &Arc<Mutex<TunnelRuntime>>, message: String) {
    let mut g = runtime.lock().expect("TunnelManager 锁中毒");
    g.snapshot.state = "error".to_owned();
    g.snapshot.public_url_verified = false;
    g.snapshot.error = Some(message);
}
