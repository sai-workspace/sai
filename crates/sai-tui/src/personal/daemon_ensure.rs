//! 【Personal Agent】【守护进程自动拉起 `ensure`】探活 `~/.config/sai-agent/remote/server.lock`；
//! 若本机尚未运行 `sai daemon`，则以无感后台进程方式拉起单一常驻守护进程并等待就绪，
//! 供 `sai bot start/status` 与 `sai --bot <id>` 共享同一单一真源，杜绝多进程争抢写锁与 IM 凭证。

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use sai_server::ipc::attach::AttachClient;

/// 确保本机 `sai daemon` 正在运行并返回已通过健康校验的 [`AttachClient`]。
///
/// 参数:
/// - `cwd`: 若需新拉起守护进程时使用的默认工作区目录
///
/// 返回:
/// - 已就绪的本机 [`AttachClient`]
pub async fn ensure_daemon_running(cwd: Option<&Path>) -> Result<AttachClient> {
    // 1. 优先复用已在运行的本机 sai daemon / Winc 内嵌网关
    if let Ok(client) = AttachClient::discover(None).await {
        return Ok(client);
    }

    // 2. 尚未运行时，在后台无感拉起单一常驻 sai daemon（本机回环 + 禁用公网隧道，自动连入已登录微信）
    let exe = std::env::current_exe().context("定位当前 sai 可执行文件路径失败")?;
    let mut cmd = Command::new(exe);
    cmd.args(["daemon", "--no-tunnel", "--loopback-only"]);
    if let Some(dir) = cwd {
        cmd.arg("--cwd").arg(dir);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _child = cmd
        .spawn()
        .context("后台自动拉起 sai daemon 守护进程失败")?;

    // 3. 轮询等待 server.lock 写就并通过 /health 校验（最长 8 秒）
    for _ in 0..64 {
        tokio::time::sleep(Duration::from_millis(125)).await;
        if let Ok(client) = AttachClient::discover(None).await {
            return Ok(client);
        }
    }

    bail!("自动拉起 sai daemon 超时，请手动运行 `sai daemon --no-tunnel` 查看输出日志")
}
