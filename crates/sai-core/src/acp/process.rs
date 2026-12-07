//! ACP 子进程启动、平台进程隔离（Unix `setsid` / Windows `CREATE_NO_WINDOW`）与进程树优雅终止控制。

use std::process::Stdio;

use anyhow::{Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

/// Windows 进程创建标志：不创建可见控制台窗口（子进程与普通孙进程共享隐藏控制台）。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 已启动的 ACP 子进程句柄与 stdio 通道拆分。
pub(super) struct SpawnedChild {
    pub(super) child: Child,
    pub(super) child_pid: Option<u32>,
    pub(super) stdin: ChildStdin,
    pub(super) stdout: ChildStdout,
    pub(super) stderr_buf: std::sync::Arc<Mutex<Vec<String>>>,
}

/// 【ACP 进程】【拉起后端子进程】创建带独立进程组的 ACP 子进程并收集末尾 stderr 日志。
///
/// 参数:
/// - `program`: 可执行程序路径或名称
/// - `args`: 命令行参数
/// - `cwd`: 初始工作目录
/// - `extra_env`: 注入的环境变量键值对
///
/// 返回:
/// - 成功返回拆箱后的 stdio 与进程 PID
pub(super) fn spawn_child(
    program: &str,
    args: &[String],
    cwd: &str,
    extra_env: Vec<(String, String)>,
) -> Result<SpawnedChild> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .envs(extra_env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    // 1. Unix 下通过 setsid 脱离控制终端；Windows 下设置 CREATE_NO_WINDOW 抑制图形宿主弹出外部控制台窗口
    #[cfg(unix)]
    #[allow(unsafe_code)]
    // SAFETY: pre_exec 仅在 fork 后的子进程上下文调用异步信号安全的 libc::setsid。
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.as_std_mut().creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command
        .spawn()
        .with_context(|| format!("无法启动 ACP 后端进程：{program} {}", args.join(" ")))?;
    let child_pid = child.id();

    let stdin = child.stdin.take().context("无法获取 ACP stdin")?;
    let stdout = child.stdout.take().context("无法获取 ACP stdout")?;
    let stderr = child.stderr.take().context("无法获取 ACP stderr")?;

    // 2. 异步采集最近 20 行 stderr 用于断连诊断
    let stderr_buf = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
    let stderr_clone = stderr_buf.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let mut guard = stderr_clone.lock().await;
            if guard.len() >= 20 {
                guard.remove(0);
            }
            guard.push(line);
        }
    });

    Ok(SpawnedChild {
        child,
        child_pid,
        stdin,
        stdout,
        stderr_buf,
    })
}

/// 异步写入一行 JSON-RPC 2.0 消息并刷新。
pub(super) async fn send_json(writer: &mut ChildStdin, value: &serde_json::Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

/// 同步终止 ACP 子进程树（Unix 发送 `SIGTERM` 至独立进程组；Windows 拉起隐藏 `taskkill /T /F` 清理整棵进程树）。
///
/// 参数:
/// - `pid`: 子进程 PID（为空或 `0` 时直接忽略）
pub(super) fn terminate_process_group(pid: Option<u32>) {
    let Some(p) = pid.filter(|&id| id > 0) else {
        return;
    };
    #[cfg(unix)]
    send_signal_to_group(p, libc::SIGTERM);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut killer = std::process::Command::new("taskkill");
        killer
            .args(["/PID", &p.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let _ = killer.spawn();
    }
    #[cfg(not(any(unix, windows)))]
    let _ = p;
}

/// 异步终止 ACP 子进程树（Unix 先发 `SIGTERM` 等待后补发 `SIGKILL`；Windows 等待隐藏 `taskkill /T /F` 执行完毕）。
///
/// 参数:
/// - `pid`: 子进程 PID（为空或 `0` 时直接忽略）
pub(super) async fn terminate_process_tree_async(pid: Option<u32>) {
    let Some(p) = pid.filter(|&id| id > 0) else {
        return;
    };
    #[cfg(unix)]
    {
        send_signal_to_group(p, libc::SIGTERM);
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        send_signal_to_group(p, libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut killer = Command::new("taskkill");
        killer
            .args(["/PID", &p.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        killer.as_std_mut().creation_flags(CREATE_NO_WINDOW);
        let _ = killer.status().await;
    }
    #[cfg(not(any(unix, windows)))]
    let _ = p;
}

/// 向子进程所在进程组发送指定信号。
#[cfg(unix)]
fn send_signal_to_group(pid: u32, sig: libc::c_int) {
    if let Ok(pgid) = i32::try_from(pid)
        && pgid > 1
    {
        #[allow(unsafe_code)]
        // SAFETY: pgid > 1 为刚通过 Child::id() 获得的独立 setsid 进程组 ID。
        unsafe {
            let _ = libc::kill(-pgid, sig);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminate_helpers_ignore_empty_and_zero_pid() {
        terminate_process_group(None);
        terminate_process_group(Some(0));
    }
}
