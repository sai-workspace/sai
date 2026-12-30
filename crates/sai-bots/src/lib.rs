//! 【本机 Bot 服务】【对外入口】提供仅监听回环地址的常驻 Bot 服务，兼容 Winc server.lock 与
//! AttachClient 协议；启动时不自动启用 Bot、不领取计划、不自动重放操作，也不启动其他进程。

#![forbid(unsafe_code)]

pub mod auth;
pub mod http;
pub mod hub;
pub mod ipc;
pub mod personal;
pub mod protocol;
pub mod stream;
pub mod web_login;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use sai_core::kernel::BuiltinLaunchConfig;

use crate::auth::{AuthManager, now_ms};
use crate::http::{BoundPorts, ServerAppState, build_control_router, build_gateway_router};
use crate::hub::SessionHub;
use crate::ipc::{ServerLockGuard, ServerLockInfo, default_lock_path, ensure_lock_available};
use crate::personal::PersonalDaemonService;
use crate::personal::supervisor::BotSupervisor;
use crate::stream::ResumableStreamManager;
use crate::web_login::WebLoginManager;

/// 常驻本机 Bot 服务句柄。
pub struct BotService {
    port: u16,
    state: Arc<ServerAppState>,
    gateway_shutdown: Option<oneshot::Sender<()>>,
    control_shutdown: Option<oneshot::Sender<()>>,
    janitor_shutdown: Option<oneshot::Sender<()>>,
    lock_guard: Option<ServerLockGuard>,
}

impl BotService {
    /// 启动仅绑定本机回环地址的 Bot 服务，并写入 Winc 兼容 `server.lock`。
    ///
    /// 参数:
    /// - `cwd`: 默认工作区目录
    ///
    /// 返回:
    /// - 启动完成的 BotService 句柄
    pub async fn start(cwd: PathBuf) -> Result<Self> {
        // 1. 检查既有锁文件：活跃旧实例占用时拒绝覆盖，陈旧锁自动清理
        let lock_path = default_lock_path();
        ensure_lock_available(&lock_path).await?;
        let remote_dir = sai_core::paths::remote_server_dir();
        std::fs::create_dir_all(&remote_dir)
            .with_context(|| format!("创建本机服务配置目录失败: {}", remote_dir.display()))?;
        set_dir_owner_only(&remote_dir);

        // 2. 初始化认证、会话中枢、可续传流、Bot 监管器与隔离的个人助手服务
        let auth = Arc::new(AuthManager::load(
            remote_dir.join("bots_local_sessions.json"),
        )?);
        let streams = Arc::new(ResumableStreamManager::new());
        let launch = BuiltinLaunchConfig::default();
        let hub = SessionHub::new(cwd.clone(), Vec::new(), "builtin".to_owned());
        let personal = Arc::new(PersonalDaemonService::default_service());
        let bot_supervisor = BotSupervisor::new(
            personal.scheduler.clone(),
            Arc::clone(&hub),
            None,
            launch,
            cwd,
            450,
        );

        // 3. 绑定仅回环业务端口和本机控制端口
        let gateway_listener =
            TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .await
                .context("绑定本机 Bot 服务业务端口失败")?;
        let gateway_port = gateway_listener
            .local_addr()
            .context("读取业务端口失败")?
            .port();
        let control_listener =
            TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .await
                .context("绑定本机 Bot 服务控制端口失败")?;
        let control_port = control_listener
            .local_addr()
            .context("读取控制端口失败")?
            .port();

        let state = Arc::new(ServerAppState {
            auth: Arc::clone(&auth),
            hub: Arc::clone(&hub),
            streams: Arc::clone(&streams),
            personal: Arc::clone(&personal),
            bot_supervisor: Arc::clone(&bot_supervisor),
            web_login: Arc::new(WebLoginManager::new()),
            static_root: resolve_web_static_root(),
            gateway_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            ports: std::sync::Mutex::new(BoundPorts {
                gateway_port: Some(gateway_port),
                control_port: Some(control_port),
            }),
        });

        // 4. 写入本机 server.lock 前再次确认未被并发旧实例占用
        ensure_lock_available(&lock_path).await?;
        let info = ServerLockInfo {
            pid: std::process::id(),
            host_kind: "sai-bots".to_owned(),
            gateway_port,
            control_port,
            local_control_token: auth.local_control_token().to_owned(),
            gateway_id: auth.gateway_id().to_owned(),
            started_at: now_ms(),
        };
        let lock_guard = ServerLockGuard::write(lock_path, &info)?;

        // 5. 启动业务路由与控制面路由服务任务
        let (gateway_shutdown, gateway_rx) = oneshot::channel::<()>();
        let gateway_router = build_gateway_router(Arc::clone(&state));
        tokio::spawn(async move {
            let _ = axum::serve(gateway_listener, gateway_router)
                .with_graceful_shutdown(async move {
                    let _ = gateway_rx.await;
                })
                .await;
        });
        let (control_shutdown, control_rx) = oneshot::channel::<()>();
        let control_router = build_control_router(Arc::clone(&state));
        tokio::spawn(async move {
            let _ = axum::serve(control_listener, control_router)
                .with_graceful_shutdown(async move {
                    let _ = control_rx.await;
                })
                .await;
        });

        // 6. 启动过期设备与会话流清理任务
        let (janitor_shutdown, mut janitor_rx) = oneshot::channel::<()>();
        let janitor_state = Arc::clone(&state);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(15));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = &mut janitor_rx => break,
                    _ = tick.tick() => {
                        let expired_devices = janitor_state.auth.prune_and_collect_expired();
                        for dev_id in expired_devices {
                            janitor_state.streams.terminate_device(&dev_id);
                        }
                        janitor_state.streams.prune_expired();
                    }
                }
            }
        });

        Ok(Self {
            port: gateway_port,
            state,
            gateway_shutdown: Some(gateway_shutdown),
            control_shutdown: Some(control_shutdown),
            janitor_shutdown: Some(janitor_shutdown),
            lock_guard: Some(lock_guard),
        })
    }

    /// 返回当前业务监听端口。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 返回统一会话中枢句柄，供普通会话中枢注册与转发普通会话。
    pub fn hub(&self) -> Arc<SessionHub> {
        Arc::clone(&self.state.hub)
    }

    /// 返回常驻 Bot 生命周期监管器句柄，供 TUI 查询与传递常驻 Bot 能力。
    pub fn supervisor(&self) -> Arc<BotSupervisor> {
        Arc::clone(&self.state.bot_supervisor)
    }

    /// 签发一次性本机 Web 登录链接（随机 fragment，仅浏览器同源 HttpOnly Cookie 持有会话）。
    ///
    /// 返回:
    /// - 完整本机登录链接
    pub fn web_login(&self) -> Result<String> {
        issue_web_login(
            self.port,
            self.state.static_root.as_deref(),
            &self.state.web_login,
        )
    }

    /// 优雅关闭服务：停止监听、关闭常驻 Bot 与 Worker、释放锁文件。
    pub async fn shutdown(mut self) {
        // 1. 唤醒全部挂起等待并停止后台清理任务
        if let Some(tx) = self.janitor_shutdown.take() {
            let _ = tx.send(());
        }
        // 2. 停止监听端口
        if let Some(tx) = self.gateway_shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(tx) = self.control_shutdown.take() {
            let _ = tx.send(());
        }
        // 3. 关闭常驻 Bot、Worker 与托管后端并释放锁文件
        self.state.bot_supervisor.shutdown_and_wait().await;
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            self.state.hub.shutdown_managed_backends(),
        )
        .await;
        let _ = tokio::time::timeout(
            Duration::from_millis(500),
            self.state.hub.flush_bot_history(),
        )
        .await;
        self.lock_guard.take();
    }
}

impl Drop for BotService {
    fn drop(&mut self) {
        if let Some(tx) = self.janitor_shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(tx) = self.gateway_shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(tx) = self.control_shutdown.take() {
            let _ = tx.send(());
        }
        self.state.bot_supervisor.shutdown_all();
        self.lock_guard.take();
    }
}

/// Web 静态资源缺失时返回给调用方的统一构建说明。
pub(crate) const WEB_BUILD_HINT: &str = "未找到可用的 Web 静态产物；请在 sai 仓库根目录执行 `pnpm --dir apps/web build`，确认 `apps/web/dist/web/index.html` 已生成后重启服务；安装版请安装对应的 Web 资源目录";

/// 校验候选目录中是否存在完整且未越界的 `web/index.html`，返回规范化的静态根目录。
fn usable_web_root(dir: &Path) -> Option<PathBuf> {
    let root = dir.canonicalize().ok()?;
    let web = root.join("web").canonicalize().ok()?;
    let index = web.join("index.html").canonicalize().ok()?;
    if !web.starts_with(&root) || web == root || !index.starts_with(&web) || !index.is_file() {
        return None;
    }
    Some(root)
}

/// 生成可信静态资源候选目录（可执行程序安装位置与受信构建位置），不读取用户当前工作目录。
fn trusted_web_candidates(exe: Option<&Path>, build_root: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(exe_dir) = exe.and_then(Path::parent) {
        // 便携包布局：<exe_dir>/web/index.html
        candidates.push(exe_dir.to_path_buf());
        if let Some(prefix) = exe_dir.parent() {
            // 标准安装布局：<prefix>/share/sai/web、<prefix>/lib/sai/web 或 macOS Resources
            candidates.push(prefix.join("share/sai"));
            candidates.push(prefix.join("share/sai-bots"));
            candidates.push(prefix.join("lib/sai"));
            candidates.push(prefix.join("Resources"));
        }
    }
    if let Some(root) = build_root {
        candidates.push(root.to_path_buf());
    }
    candidates
}

/// 从指定候选来源解析静态根目录，供启动流程与隔离测试复用。
fn resolve_web_static_root_from(exe: Option<&Path>, build_root: Option<&Path>) -> Option<PathBuf> {
    trusted_web_candidates(exe, build_root)
        .into_iter()
        .find_map(|dir| usable_web_root(&dir))
}

/// 定位受信构建位置或可执行程序安装位置下的 Web 静态根目录。
fn resolve_web_static_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    let build_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/web/dist");
    resolve_web_static_root_from(exe.as_deref(), Some(&build_root))
}

/// 在确认静态产物可访问后签发本机 Web 一次性登录链接，资源缺失时明确提示构建方式。
fn issue_web_login(
    port: u16,
    static_root: Option<&Path>,
    login: &WebLoginManager,
) -> Result<String> {
    if port == 0 {
        bail!("服务尚未监听端口");
    }
    if static_root.and_then(usable_web_root).is_none() {
        bail!(WEB_BUILD_HINT);
    }
    let code = login.issue();
    Ok(format!("http://127.0.0.1:{port}/auth/web#login={code}"))
}

#[cfg(unix)]
fn set_dir_owner_only(dir: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_dir_owner_only(_dir: &std::path::Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("sai_bots_{tag}_{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_web_root(root: &Path) {
        let web = root.join("web");
        std::fs::create_dir_all(&web).unwrap();
        std::fs::write(web.join("index.html"), "<!doctype html>").unwrap();
    }

    /// 【静态资源】【安装位置】验证可执行程序安装目录与受信构建目录可解析，当前目录不参与。
    #[test]
    fn trusted_static_candidates_use_install_and_build_locations() {
        let root = temp_root("static_install");
        let install = root.join("share/sai");
        fake_web_root(&install);
        let exe = root.join("bin/sai");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        let found = resolve_web_static_root_from(Some(&exe), None).unwrap();
        assert_eq!(found, install.canonicalize().unwrap());

        let build = temp_root("static_build");
        fake_web_root(&build);
        let found = resolve_web_static_root_from(None, Some(&build)).unwrap();
        assert_eq!(found, build.canonicalize().unwrap());

        let candidates = trusted_web_candidates(Some(&exe), Some(&build));
        assert!(candidates.contains(&install));
        assert!(candidates.contains(&build));
        let cwd = std::env::current_dir().unwrap();
        assert!(
            !candidates
                .iter()
                .any(|dir| dir == &cwd.join("apps/web/dist"))
        );
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(build);
    }

    /// 【静态资源】【路径隔离】无参数，验证网页目录和首页符号链接均不得指向安装目录外。
    #[cfg(unix)]
    #[test]
    fn web_root_and_entry_must_stay_inside_installation() {
        use std::os::unix::fs::symlink;
        let root = temp_root("static_link");
        fake_web_root(&root);
        let install = root.join("bin");
        std::fs::create_dir(&install).unwrap();
        let web = install.join("web");
        symlink(root.join("web"), &web).unwrap();
        assert!(usable_web_root(&install).is_none());
        std::fs::remove_file(&web).unwrap();
        std::fs::create_dir(&web).unwrap();
        symlink(root.join("web/index.html"), web.join("index.html")).unwrap();
        assert!(usable_web_root(&install).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    /// 【本机登录】【资源缺失】验证没有静态产物时不签发一次性登录码，并提示构建命令。
    #[test]
    fn web_login_requires_static_assets_and_explains_build() {
        let manager = WebLoginManager::new();
        let error = issue_web_login(4321, None, &manager).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("pnpm --dir apps/web build"));
        assert_eq!(manager.pending_count(), 0);

        let root = temp_root("login_asset");
        fake_web_root(&root);
        let url = issue_web_login(4321, Some(&root), &manager).unwrap();
        assert!(url.starts_with("http://127.0.0.1:4321/auth/web#login="));
        assert_eq!(manager.pending_count(), 1);
        let _ = std::fs::remove_dir_all(root);
    }
}
