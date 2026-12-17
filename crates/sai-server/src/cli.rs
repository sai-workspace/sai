//! 【远程网关】【守护进程 CLI 入口】实现 `sai serve` 子命令，支持一键启动本机/局域网 + `cloudflared` 隧道、
//! 在终端渲染 5 分钟一次性 `#pair` 配对二维码，并通过交互命令即时批准、拒绝或撤销手机设备。

use std::io::BufRead;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::Args;
use tokio::sync::mpsc;

use sai_core::kernel::BuiltinLaunchConfig;

use crate::protocol::dto::TunnelMode;
use crate::qr::QrMatrix;
use crate::{SaiServerConfig, SaiServerHandle};

/// `sai serve` 守护进程子命令参数。
#[derive(Args, Debug, Clone)]
pub struct ServeCliArgs {
    /// 网关监听端口（默认 0 自动分配，或指定如 4789）
    #[arg(long, default_value_t = 0)]
    pub port: u16,

    /// 仅绑定 127.0.0.1（不直接对局域网开放，仅经 cloudflared 隧道访问）
    #[arg(long)]
    pub loopback_only: bool,

    /// 禁用 cloudflared 公网隧道，仅启用局域网/本地模式
    #[arg(long)]
    pub no_tunnel: bool,

    /// 固定命名隧道使用的 Cloudflare Tunnel Token
    #[arg(long)]
    pub tunnel_token: Option<String>,

    /// 固定命名隧道绑定的公网 HTTPS Origin（如 https://sai.example.com）
    #[arg(long)]
    pub public_url: Option<String>,

    /// 自定义 cloudflared 可执行文件路径
    #[arg(long)]
    pub cloudflared: Option<PathBuf>,

    /// 禁止缺少 cloudflared 时自动下载官方二进制
    #[arg(long)]
    pub no_auto_download: bool,

    /// 静态站点目录覆盖，默认使用内嵌网页和移动端
    #[arg(long)]
    pub h5_dir: Option<PathBuf>,

    /// 默认工作区目录（默认当前目录）
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// 默认新建会话使用的后端（builtin / agy / codex / claude）
    #[arg(long, default_value = "builtin")]
    pub backend: String,
}

/// 运行 `sai serve` 常驻远程网关守护进程并进入终端交互管理循环。
///
/// 参数:
/// - `args`: 命令行参数
/// - `launch`: 内置内核启动参数覆盖
///
/// 返回:
/// - 正常退出返回 `Ok(())`
pub async fn run_serve(args: ServeCliArgs, launch: BuiltinLaunchConfig) -> Result<()> {
    run_serve_with_hook(args, launch, |_| ()).await
}

/// 运行 `sai serve` 常驻远程网关守护进程，并在网关与 `BotSupervisor` 就绪后执行宿主扩展钩子
/// （例如挂载常驻微信双向桥接，返回值守卫在网关退出时自动释放）。
///
/// 参数:
/// - `args`: 命令行参数
/// - `launch`: 内置内核启动参数覆盖
/// - `on_ready`: 网关就绪回调，可读取 `SaiServerHandle::bot_supervisor()` 并返回生命周期守卫
///
/// 返回:
/// - 正常退出返回 `Ok(())`
pub async fn run_serve_with_hook<F, G>(
    args: ServeCliArgs,
    launch: BuiltinLaunchConfig,
    on_ready: F,
) -> Result<()>
where
    F: FnOnce(&SaiServerHandle) -> G,
{
    let cwd = args
        .cwd
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let initial_tunnel_mode = if args.no_tunnel {
        TunnelMode::LocalOnly
    } else if args.tunnel_token.is_some() {
        TunnelMode::NamedTunnel
    } else {
        TunnelMode::QuickTunnel
    };

    let config = SaiServerConfig {
        host_kind: "sai-serve".to_owned(),
        bind_addr: if args.loopback_only {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        } else {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        },
        port: args.port,
        enable_lan_relocate: !args.loopback_only,
        h5_dir: args.h5_dir,
        default_cwd: cwd,
        default_backend: args.backend,
        launch,
        initial_tunnel_mode,
        tunnel_token: args.tunnel_token,
        public_url: args.public_url,
        cloudflared_path: args.cloudflared,
        auto_download_cloudflared: !args.no_auto_download,
        ..SaiServerConfig::default()
    };

    let handle = SaiServerHandle::start(config).await?;
    let host_guard = on_ready(&handle);
    let mut signals = ShutdownSignals::new();
    let online_bots = handle.bot_supervisor().online_im_bot_ids();
    println!(
        "【远程网关】【启动完成】本地端口: {}，控制端口: {}，常驻在线 Bot: {}",
        handle.gateway_port(),
        handle.control_port(),
        if online_bots.is_empty() {
            "无".to_owned()
        } else {
            online_bots.join(", ")
        }
    );

    // 1. 若开启了公网隧道，最多等待 12 秒拿到公网域名后再打印首个二维码；期间随时响应退出信号
    if initial_tunnel_mode != TunnelMode::LocalOnly {
        println!("正在建立 cloudflared 公网隧道...");
        for _ in 0..24 {
            let st = handle.status();
            if st.public_url.is_some() || st.tunnel_state == "error" {
                break;
            }
            tokio::select! {
                _ = signals.wait() => {
                    println!("\n收到退出信号，正在优雅关闭远程网关...");
                    shutdown_gateway_with_fallback(handle, host_guard, &mut signals).await;
                    return Ok(());
                }
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
        }
    }

    print_status_and_qr(&handle, true);
    print_help();

    // 2. 启动脱离 Tokio blocking 线程池的独立 OS 线程读取标准输入，避免阻塞 Runtime::drop 导致 Ctrl+C 无法退出
    let mut stdin_rx = spawn_detached_stdin_reader();
    let mut stdin_open = true;
    let mut poll_tick = tokio::time::interval(Duration::from_secs(2));
    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut seen_pending: Vec<String> = Vec::new();

    // 3. 交互命令行循环：轮询新配对申请并支持 approve/reject/revoke/pair/status/quit
    loop {
        tokio::select! {
            _ = signals.wait() => {
                println!("\n收到退出信号，正在优雅关闭远程网关...");
                break;
            }
            _ = poll_tick.tick() => {
                let st = handle.status();
                for p in &st.pending {
                    if !seen_pending.contains(&p.id) {
                        seen_pending.push(p.id.clone());
                        println!(
                            "\n[新配对请求] 设备: {} ({:?})  ID: {}\n输入 `approve {}` 批准，或 `reject {}` 拒绝。",
                            p.name, p.client_type, p.id, p.id, p.id
                        );
                    }
                }
                seen_pending.retain(|id| st.pending.iter().any(|p| &p.id == id));
            }
            maybe_line = stdin_rx.recv(), if stdin_open => {
                match maybe_line {
                    Some(line) => {
                        if !handle_interactive_command(&handle, line.trim()) {
                            println!("正在优雅关闭远程网关...");
                            break;
                        }
                    }
                    None => {
                        // 非交互后台运行（stdin 关闭）时持续驻留，等待退出信号
                        stdin_open = false;
                    }
                }
            }
        }
    }

    // 4. 限时执行优雅关闭，并监听二次退出信号兜底
    shutdown_gateway_with_fallback(handle, host_guard, &mut signals).await;
    Ok(())
}

/// 进程级退出信号监听器（Unix 同时响应 SIGINT 与 SIGTERM，其余平台响应 Ctrl+C）。
struct ShutdownSignals {
    #[cfg(unix)]
    sigint: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    sigterm: Option<tokio::signal::unix::Signal>,
}

impl ShutdownSignals {
    /// 创建退出信号监听器，确保启动阶段与主循环不遗漏任何信号。
    ///
    /// 返回:
    /// - 初始化后的 `ShutdownSignals`
    fn new() -> Self {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Self {
                sigint: signal(SignalKind::interrupt()).ok(),
                sigterm: signal(SignalKind::terminate()).ok(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {}
        }
    }

    /// 挂起等待下一次退出信号触发。
    async fn wait(&mut self) {
        #[cfg(unix)]
        {
            match (self.sigint.as_mut(), self.sigterm.as_mut()) {
                (Some(sigint), Some(sigterm)) => {
                    tokio::select! {
                        _ = sigint.recv() => {}
                        _ = sigterm.recv() => {}
                    }
                }
                (Some(sigint), None) => {
                    let _ = sigint.recv().await;
                }
                (None, Some(sigterm)) => {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {}
                        _ = sigterm.recv() => {}
                    }
                }
                (None, None) => {
                    let _ = tokio::signal::ctrl_c().await;
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

/// 在独立 OS 线程中逐行读取标准输入并转发至无界异步通道。
/// 不使用 `tokio::io::stdin()`，避免阻塞态 `read(0)` 滞留在 Tokio blocking 线程池中导致运行时析构卡死。
///
/// 返回:
/// - 标准输入行异步接收端；遇到 EOF 或读取错误时通道自动关闭
fn spawn_detached_stdin_reader() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel::<String>();
    let _ = std::thread::Builder::new()
        .name("sai-serve-stdin".to_owned())
        .spawn(move || {
            let stdin = std::io::stdin();
            for line_res in stdin.lock().lines() {
                match line_res {
                    Ok(line) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
    rx
}

/// 释放宿主扩展守卫并限时执行网关优雅关闭；若期间再次收到退出信号则立即强制退出进程。
///
/// 参数:
/// - `handle`: 运行中的网关句柄
/// - `host_guard`: 宿主扩展生命周期守卫（如常驻微信桥接）
/// - `signals`: 进程退出信号监听器
async fn shutdown_gateway_with_fallback<G>(
    handle: SaiServerHandle,
    host_guard: G,
    signals: &mut ShutdownSignals,
) {
    // 1. 先释放宿主扩展守卫，通知微信桥接等外围组件停止
    drop(host_guard);

    // 2. 限时 3 秒完成网关优雅关闭，同时监听二次中断信号即时兜底
    tokio::select! {
        res = tokio::time::timeout(Duration::from_secs(3), handle.shutdown()) => {
            if res.is_err() {
                println!("优雅关闭超时，已强制结束剩余后台任务。");
            } else {
                println!("远程网关已关闭。");
            }
        }
        _ = signals.wait() => {
            println!("\n收到二次退出信号，立即强制退出远程网关。");
            std::process::exit(130);
        }
    }
}

fn handle_interactive_command(handle: &SaiServerHandle, line: &str) -> bool {
    if line.is_empty() {
        return true;
    }
    let mut parts = line.split_whitespace();
    let cmd = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("");
    match cmd {
        "pair" | "qr" => {
            print_status_and_qr(handle, true);
        }
        "status" | "st" => {
            print_status_and_qr(handle, false);
        }
        "approve" | "ok" => {
            let target = resolve_pending_target(handle, arg);
            match target {
                Some(id) => match handle.approve_pair(&id) {
                    Ok(()) => println!("已批准设备配对请求: {id}"),
                    Err(err) => println!("批准失败: {err}"),
                },
                None => println!("当前没有可批准的待处理配对请求"),
            }
        }
        "reject" | "no" => {
            let target = resolve_pending_target(handle, arg);
            match target {
                Some(id) => match handle.reject_pair(&id) {
                    Ok(()) => println!("已拒绝设备配对请求: {id}"),
                    Err(err) => println!("拒绝失败: {err}"),
                },
                None => println!("当前没有可拒绝的待处理配对请求"),
            }
        }
        "revoke" => {
            if arg.is_empty() {
                println!("用法: revoke <device_id>");
            } else {
                match handle.revoke_device(arg) {
                    Ok(true) => println!("已撤销设备并断开其连接: {arg}"),
                    Ok(false) => println!("未找到设备: {arg}"),
                    Err(err) => println!("撤销失败: {err}"),
                }
            }
        }
        "help" | "?" => print_help(),
        "quit" | "exit" => return false,
        other => println!("未知命令 `{other}`，输入 `help` 查看可用命令。"),
    }
    true
}

fn resolve_pending_target(handle: &SaiServerHandle, arg: &str) -> Option<String> {
    if !arg.is_empty() {
        return Some(arg.to_owned());
    }
    let st = handle.status();
    if st.pending.len() == 1 {
        Some(st.pending[0].id.clone())
    } else {
        None
    }
}

fn print_status_and_qr(handle: &SaiServerHandle, issue_new_qr: bool) {
    let st = handle.status();
    println!("------------------------------------------------------------");
    println!("隧道模式: {:?}  状态: {}", st.tunnel_mode, st.tunnel_state);
    if let Some(pub_url) = &st.public_url {
        println!(
            "公网地址: {} ({})",
            pub_url,
            if st.public_url_verified {
                "已校验可达"
            } else {
                "等待 DNS/连通性验证"
            }
        );
    }
    if let Some(err) = &st.tunnel_error {
        println!("隧道提示: {err}");
    }
    println!("本机主页: http://127.0.0.1:{}/web/", handle.gateway_port());
    if !st.lan_urls.is_empty() {
        println!("局域网地址: {}", st.lan_urls.join(" , "));
    }
    println!(
        "在线会话: {}  待决策: {}  已配对设备: {}  待审批: {}",
        st.active_sessions,
        st.pending_decisions,
        st.devices.len(),
        st.pending.len()
    );
    for dev in &st.devices {
        println!(
            "  - [已配对] {} (id: {}, 类型: {:?})",
            dev.name, dev.id, dev.client_type
        );
    }
    if issue_new_qr {
        let issued = handle.issue_pairing();
        if issued.pair_url.starts_with("http://127.0.0.1:") {
            println!("此配对链接仅可在运行网关的电脑上打开。");
        }
        println!("\n5 分钟一次性配对链接:\n  {}", issued.pair_url);
        if let Some(lan) = &issued.lan_pair_url {
            println!("局域网备用链接:\n  {lan}");
        }
        if let Ok(matrix) = QrMatrix::encode(&issued.pair_url) {
            println!("\n{}", matrix.render_terminal_utf8());
        }
    }
    println!("------------------------------------------------------------");
}

fn print_help() {
    println!(
        "可用命令: pair(刷新二维码) | approve [id] | reject [id] | revoke <id> | status | quit"
    );
}
