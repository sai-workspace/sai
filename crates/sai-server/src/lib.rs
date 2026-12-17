//! 【远程网关】【统一对外库入口】提供同时支撑独立守护进程（`sai serve`）与桌面端内嵌（Winc）的
//! `SaiServerConfig` 与 `SaiServerHandle`，集成配对鉴权、可续传流、免 FCM 推送、`cloudflared` 隧道与 LAN 重定位。

#![forbid(unsafe_code)]

pub mod auth;
#[cfg(feature = "cli")]
pub mod cli;
pub mod http;
pub mod hub;
pub mod ipc;
pub mod personal;
pub mod protocol;
pub mod push;
pub mod qr;
pub mod stream;
pub mod tunnel;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::kernel::ai::LlmClient;
use sai_core::kernel::personal::{
    PersonalRunnerHandle, PersonalRuntimeEvent, spawn_personal_scheduler_loop,
};

use crate::auth::{AuthManager, now_ms};
use crate::http::{BoundPorts, ServerAppState, build_control_router, build_gateway_router};
use crate::hub::SessionHub;
use crate::ipc::{ServerLockGuard, ServerLockInfo, default_lock_path};
use crate::personal::PersonalDaemonService;
use crate::personal::supervisor::BotSupervisor;
use crate::protocol::auth::PairingCodeIssued;
use crate::protocol::dto::{GatewayStatusSnapshot, TunnelMode};
use crate::push::PushQueueManager;
use crate::stream::ResumableStreamManager;
use crate::tunnel::TunnelManager;
use crate::tunnel::lan::LanRelocateHandle;

/// 启动嵌入式或独立 `sai-server` 网关的配置参数。
#[derive(Clone)]
pub struct SaiServerConfig {
    /// 宿主来源名称（`"sai-serve"` 或 `"winc-embedded"`）
    pub host_kind: String,
    /// 网关绑定地址（默认 `0.0.0.0` 以同时支持局域网与 `cloudflared` 本地回环接入；也可设为 `127.0.0.1` 仅经隧道接入）
    pub bind_addr: IpAddr,
    /// 网关监听端口（`0` 表示由操作系统自动分配空闲端口）
    pub port: u16,
    /// 是否启动 `gateway_port + 1` 上的局域网重定位监听器
    pub enable_lan_relocate: bool,
    /// 是否将运行信息写入 `server.lock` 以便 `sai --attach` 自动发现
    pub write_lock_file: bool,
    /// 锁文件路径覆盖（测试可指定临时目录）
    pub lock_path: Option<PathBuf>,
    /// 已配对设备存储文件路径覆盖（默认 `~/.config/sai-agent/remote/devices.json`）
    pub device_store_path: Option<PathBuf>,
    /// Personal Agent 隔离数据目录覆盖（为空时使用默认用户配置路径）
    pub personal_root: Option<PathBuf>,
    /// Personal Agent 后台调度巡检周期覆盖（默认 20 秒，集成测试可缩短为毫秒级）
    pub personal_tick_interval: Option<Duration>,
    /// 可选自定义 LLM 客户端覆盖（供无头定时任务集成测试注入脚本化桩模型）
    pub llm_override: Option<Arc<dyn LlmClient>>,
    /// 静态站点目录覆盖，默认使用内嵌网页和移动端
    pub h5_dir: Option<PathBuf>,
    /// 默认工作区目录
    pub default_cwd: PathBuf,
    /// 额外允许访问的工作区目录列表
    pub extra_workspaces: Vec<PathBuf>,
    /// 默认新建会话使用的后端标识
    pub default_backend: String,
    /// 内置内核启动参数覆盖
    pub launch: BuiltinLaunchConfig,
    /// 启动时自动开启的隧道模式
    pub initial_tunnel_mode: TunnelMode,
    /// 固定命名隧道 Token（仅 `NamedTunnel` 模式）
    pub tunnel_token: Option<String>,
    /// 固定命名隧道绑定的公网 HTTPS Origin（仅 `NamedTunnel` 模式）
    pub public_url: Option<String>,
    /// 自定义 `cloudflared` 可执行路径（可选）
    pub cloudflared_path: Option<PathBuf>,
    /// 缺少 `cloudflared` 时是否自动下载到用户缓存目录
    pub auto_download_cloudflared: bool,
}

impl Default for SaiServerConfig {
    fn default() -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self {
            host_kind: "sai-serve".to_owned(),
            bind_addr: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: 0,
            enable_lan_relocate: true,
            write_lock_file: true,
            lock_path: None,
            device_store_path: None,
            personal_root: None,
            personal_tick_interval: None,
            llm_override: None,
            h5_dir: None,
            default_cwd: cwd,
            extra_workspaces: Vec::new(),
            default_backend: "builtin".to_owned(),
            launch: BuiltinLaunchConfig::default(),
            initial_tunnel_mode: TunnelMode::LocalOnly,
            tunnel_token: None,
            public_url: None,
            cloudflared_path: None,
            auto_download_cloudflared: true,
        }
    }
}

/// 运行中的 `sai-server` 网关控制句柄（支持嵌入式调用与优雅关闭）。
pub struct SaiServerHandle {
    state: Arc<ServerAppState>,
    gateway_shutdown: Option<oneshot::Sender<()>>,
    control_shutdown: Option<oneshot::Sender<()>>,
    janitor_shutdown: Option<oneshot::Sender<()>>,
    personal_runner: Option<PersonalRunnerHandle>,
    lan_relocate: Option<LanRelocateHandle>,
    _lock_guard: Option<ServerLockGuard>,
}

impl SaiServerHandle {
    /// 【微信接入】【注册面板】传入宿主回调，仅在当前网关实例挂载一次。
    pub fn register_wechat(&self, controller: Arc<http::routes_wechat::Controller>) {
        let _ = self.state.wechat.set(controller);
    }

    /// 启动远程网关监听、本机控制面、可选 LAN 重定位监听、后台清理任务与初始 `cloudflared` 隧道。
    ///
    /// 参数:
    /// - `config`: 网关配置
    ///
    /// 返回:
    /// - 启动完成的 `SaiServerHandle`
    pub async fn start(config: SaiServerConfig) -> Result<Self> {
        // 1. 初始化认证、推送、可续传流、隧道与统一会话中枢
        let store_path = config
            .device_store_path
            .unwrap_or_else(|| sai_core::paths::remote_server_dir().join("devices.json"));
        let auth = Arc::new(AuthManager::load(store_path)?);
        let push = Arc::new(PushQueueManager::new());
        let streams = Arc::new(ResumableStreamManager::new());
        let tunnel = Arc::new(TunnelManager::new(
            config.cloudflared_path.clone(),
            config.auto_download_cloudflared,
            Arc::clone(&auth),
            Arc::clone(&push),
        ));
        let hub = SessionHub::new(
            config.default_cwd.clone(),
            config.extra_workspaces.clone(),
            config.default_backend.clone(),
            config.launch.clone(),
            Arc::clone(&push),
        );

        let personal = Arc::new(match config.personal_root.clone() {
            Some(root) => PersonalDaemonService::with_root(root),
            None => PersonalDaemonService::default_service(),
        });
        let manifest_path = config
            .personal_root
            .as_ref()
            .map(|r| r.join("bot_runtime_manifest.json"))
            .unwrap_or_else(|| {
                sai_core::paths::remote_server_dir().join("bot_runtime_manifest.json")
            });
        let bot_supervisor = BotSupervisor::new(
            personal.scheduler.clone(),
            Arc::clone(&hub),
            config.llm_override.clone(),
            config.launch.clone(),
            config.default_cwd.clone(),
            manifest_path,
            if config.llm_override.is_some() {
                0
            } else {
                450
            },
        );
        let _auto_started = bot_supervisor.start_auto_bots();

        // 2. 绑定业务网关端口与仅回环本机控制面端口
        let gateway_listener = TcpListener::bind(SocketAddr::new(config.bind_addr, config.port))
            .await
            .with_context(|| {
                format!("绑定远程网关端口 {}:{} 失败", config.bind_addr, config.port)
            })?;
        let gateway_addr = gateway_listener
            .local_addr()
            .context("读取网关监听地址失败")?;
        let gateway_port = gateway_addr.port();
        let state = Arc::new(ServerAppState {
            wechat: Default::default(),
            auth: Arc::clone(&auth),
            hub: Arc::clone(&hub),
            streams: Arc::clone(&streams),
            push: Arc::clone(&push),
            tunnel: Arc::clone(&tunnel),
            personal: Arc::clone(&personal),
            bot_supervisor: Arc::clone(&bot_supervisor),
            h5_dir: config.h5_dir.clone(),
            gateway_ip: gateway_addr.ip(),
            ports: std::sync::Mutex::new(BoundPorts::default()),
        });

        let control_listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .context("绑定本机控制面回环端口失败")?;
        let control_port = control_listener
            .local_addr()
            .context("读取本机控制端口失败")?
            .port();

        // 3. 按需在系统分配的空闲端口启动局域网地址重定位监听
        // 不使用固定的 gateway_port + 1：Windows 允许 0.0.0.0 与已被具体地址占用的端口重复绑定，
        // 固定端口在端口复用场景下会被其他监听器接管，导致重定位请求收到空响应
        let lan_relocate = if config.enable_lan_relocate {
            LanRelocateHandle::try_start(0, Arc::clone(&auth)).await
        } else {
            None
        };
        let lan_locate_port = lan_relocate.as_ref().map(|h| h.port);

        {
            let mut ports = state.ports.lock().expect("BoundPorts 锁中毒");
            ports.gateway_port = Some(gateway_port);
            ports.control_port = Some(control_port);
            ports.lan_locate_port = lan_locate_port;
        }

        // 4. 启动网关路由与本机控制面服务任务
        let (gateway_shutdown, gw_rx) = oneshot::channel::<()>();
        let gw_router = build_gateway_router(Arc::clone(&state));
        tokio::spawn(async move {
            let _ = axum::serve(gateway_listener, gw_router)
                .with_graceful_shutdown(async move {
                    let _ = gw_rx.await;
                })
                .await;
        });

        let (control_shutdown, ctl_rx) = oneshot::channel::<()>();
        let ctl_router = build_control_router(Arc::clone(&state));
        tokio::spawn(async move {
            let _ = axum::serve(control_listener, ctl_router)
                .with_graceful_shutdown(async move {
                    let _ = ctl_rx.await;
                })
                .await;
        });

        // 5. 启动定期清理任务（淘汰过期设备与超窗可续传流）
        let (janitor_shutdown, mut jan_rx) = oneshot::channel::<()>();
        let jan_state = Arc::clone(&state);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(15));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = &mut jan_rx => break,
                    _ = tick.tick() => {
                        let expired_devices = jan_state.auth.prune_and_collect_expired();
                        for dev_id in expired_devices {
                            jan_state.streams.terminate_device(&dev_id);
                            jan_state.push.unregister(&dev_id);
                        }
                        jan_state.streams.prune_expired();
                    }
                }
            }
        });

        // 5.5 启动 Personal Agent 后台调度巡检循环：
        //     - 收到 DueAutomation 时由 AutomationExecutor 自动拉起无头隔离回合（LookAround / MemoryUpkeep / Routine）；
        //     - 收到 InboxPendingUpdated 时将新 Needs You 条目广播至免 FCM 移动端推送队列。
        let (personal_ev_tx, mut personal_ev_rx) = tokio::sync::mpsc::unbounded_channel();
        let personal_tick = config
            .personal_tick_interval
            .unwrap_or(Duration::from_secs(20));
        let personal_runner = spawn_personal_scheduler_loop(
            personal.scheduler.clone(),
            personal_tick,
            personal_ev_tx,
        );
        let personal_executor = crate::personal::executor::AutomationExecutor::new(
            config.llm_override.clone(),
            config.launch.clone(),
            config.default_cwd.to_string_lossy().into_owned(),
        );
        let push_for_personal = Arc::clone(&push);
        let personal_for_ev = Arc::clone(&personal);
        tokio::spawn(async move {
            let mut last_pushed_id: Option<String> = None;
            while let Some(ev) = personal_ev_rx.recv().await {
                match ev {
                    PersonalRuntimeEvent::DueAutomation(due) => {
                        personal_executor.dispatch_due(
                            Arc::clone(&personal_for_ev),
                            due,
                            Arc::clone(&push_for_personal),
                        );
                    }
                    PersonalRuntimeEvent::InboxPendingUpdated {
                        latest_pending_id: Some(latest_id),
                        ..
                    } if last_pushed_id.as_deref() != Some(latest_id.as_str()) => {
                        last_pushed_id = Some(latest_id.clone());
                        if let Ok(items) = personal_for_ev.scheduler.inbox.list_pending_now(None)
                            && let Some(item) = items.into_iter().find(|i| i.id == latest_id)
                        {
                            push_for_personal
                                .broadcast(crate::push::triggers::from_needs_you_item(&item));
                        }
                    }
                    _ => {}
                }
            }
        });

        // 6. 可选写入 0600 server.lock，便于 `sai --attach` 发现当前网关
        let lock_guard = if config.write_lock_file {
            let path = config.lock_path.unwrap_or_else(default_lock_path);
            let info = ServerLockInfo {
                pid: std::process::id(),
                host_kind: config.host_kind,
                gateway_port,
                control_port,
                local_control_token: auth.local_control_token().to_owned(),
                gateway_id: auth.gateway_id().to_owned(),
                started_at: now_ms(),
            };
            ServerLockGuard::write(path, &info).ok()
        } else {
            None
        };

        // 7. 按配置启动初始 cloudflared 隧道
        if config.initial_tunnel_mode != TunnelMode::LocalOnly {
            tunnel
                .start(
                    gateway_port,
                    config.initial_tunnel_mode,
                    config.tunnel_token,
                    config.public_url,
                )
                .await?;
        }

        Ok(Self {
            state,
            gateway_shutdown: Some(gateway_shutdown),
            control_shutdown: Some(control_shutdown),
            janitor_shutdown: Some(janitor_shutdown),
            personal_runner: Some(personal_runner),
            lan_relocate,
            _lock_guard: lock_guard,
        })
    }

    /// 返回底层 `SessionHub` 句柄（供 Winc 嵌入式宿主注入实时事件与绑定回调通道）。
    pub fn hub(&self) -> Arc<SessionHub> {
        Arc::clone(&self.state.hub)
    }

    /// 返回常驻 Personal Bot 生命周期监管器（供微信常驻桥接与嵌入式宿主直接交互）。
    pub fn bot_supervisor(&self) -> Arc<BotSupervisor> {
        Arc::clone(&self.state.bot_supervisor)
    }

    /// 返回当前网关监听端口。
    pub fn gateway_port(&self) -> u16 {
        self.state
            .ports
            .lock()
            .expect("BoundPorts 锁中毒")
            .gateway_port
            .unwrap_or(0)
    }

    /// 返回当前本机控制面端口。
    pub fn control_port(&self) -> u16 {
        self.state
            .ports
            .lock()
            .expect("BoundPorts 锁中毒")
            .control_port
            .unwrap_or(0)
    }

    /// 返回当前本机控制令牌。
    pub fn local_control_token(&self) -> &str {
        self.state.auth.local_control_token()
    }

    /// 返回当前完整状态快照（供 Winc 面板与 `sai serve` 展示）。
    pub fn status(&self) -> GatewayStatusSnapshot {
        self.state.status_snapshot()
    }

    /// 签发一个新的 5 分钟一次性 `#pair` 配对码与扫码 URL。
    pub fn issue_pairing(&self) -> PairingCodeIssued {
        let (primary, lan) = self.state.preferred_pair_origins();
        self.state.auth.issue_pairing_code(&primary, lan.as_deref())
    }

    /// 桌面端人工批准指定待审批设备。
    pub fn approve_pair(&self, id: &str) -> Result<()> {
        self.state
            .auth
            .decide_pair(id.trim(), true)
            .map_err(|_| anyhow::anyhow!("配对请求不存在或已过期"))
    }

    /// 桌面端人工拒绝指定待审批设备。
    pub fn reject_pair(&self, id: &str) -> Result<()> {
        self.state
            .auth
            .decide_pair(id.trim(), false)
            .map_err(|_| anyhow::anyhow!("配对请求不存在或已过期"))
    }

    /// 撤销指定已配对设备并立即断开其流与推送订阅。
    pub fn revoke_device(&self, id: &str) -> Result<bool> {
        let removed = self.state.auth.revoke_device(id.trim())?;
        self.state.streams.terminate_device(id.trim());
        self.state.push.unregister(id.trim());
        Ok(removed)
    }

    /// 启动或切换 `cloudflared` 隧道模式。
    pub async fn start_tunnel(
        &self,
        mode: TunnelMode,
        token: Option<String>,
        public_url: Option<String>,
    ) -> Result<()> {
        self.state
            .tunnel
            .start(self.gateway_port(), mode, token, public_url)
            .await
    }

    /// 停止 `cloudflared` 隧道（保留已配对设备）。
    pub fn stop_tunnel(&self) {
        self.state.tunnel.stop();
        self.state.auth.reset_pending_pairings();
    }

    /// 【远程网关】【优雅关闭】依次停止隧道、唤醒长轮询、停止调度器与监听端口、关闭常驻 Bot 与托管后端，并释放锁文件。
    pub async fn shutdown(mut self) {
        // 1. 停止 cloudflared 隧道并限时等待子进程回收，防止残留孤儿进程
        self.state.tunnel.stop_and_wait().await;
        // 2. 立即唤醒全部 25 秒挂起中的移动端长轮询请求
        self.state.push.shutdown_all();
        // 3. 停止局域网重定位监听与 Personal 后台调度器
        if let Some(mut lan) = self.lan_relocate.take() {
            lan.shutdown();
        }
        if let Some(runner) = self.personal_runner.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), runner.stop()).await;
        }
        // 4. 通知清理任务、业务网关与本机控制面停止接收新连接
        if let Some(tx) = self.janitor_shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(tx) = self.gateway_shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(tx) = self.control_shutdown.take() {
            let _ = tx.send(());
        }
        // 5. 关闭所有常驻 Bot 与托管后端，并立即释放 server.lock
        self.state.bot_supervisor.shutdown_all();
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            self.state.hub.shutdown_managed_backends(),
        )
        .await;
        if tokio::time::timeout(
            Duration::from_millis(500),
            self.state.hub.flush_bot_history(),
        )
        .await
        .is_err()
        {
            eprintln!("【个人助手】【关闭网关】等待聊天记录落盘超时");
        }
        self._lock_guard.take();
    }
}

impl Drop for SaiServerHandle {
    fn drop(&mut self) {
        self.state.bot_supervisor.shutdown_all();
        self.state.push.shutdown_all();
        self.state.tunnel.stop();
        if let Some(mut lan) = self.lan_relocate.take() {
            lan.shutdown();
        }
        if let Some(mut runner) = self.personal_runner.take() {
            runner.signal_stop();
        }
        if let Some(tx) = self.janitor_shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(tx) = self.gateway_shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(tx) = self.control_shutdown.take() {
            let _ = tx.send(());
        }
        self._lock_guard.take();
    }
}

#[cfg(test)]
mod integration_tests;
