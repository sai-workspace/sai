//! ACP 子进程启动、独立进程组隔离（`setsid`）与优雅终止控制。

use std::process::Stdio;

use anyhow::{Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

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

    // 1. Unix 下通过 setsid 让 ACP 子进程脱离控制终端，避免争抢终端状态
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

/// 终止独立会话进程组（Unix 下 `setsid()` 后的 PID 即 PGID）。
pub(super) fn terminate_process_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(p) = pid {
        send_signal_to_group(p, libc::SIGTERM);
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// 向子进程所在进程组发送指定信号。
#[cfg(unix)]
pub(super) fn send_signal_to_group(pid: u32, sig: libc::c_int) {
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
