//! 【共享服务】【生命周期】调用方按档案串行化启动、停止和重启，服务进程另持独占锁。
use super::*;
use anyhow::Context;
use sai_protocol::profile::lock_file;
use std::{
    fs::{File, TryLockError},
    path::Path,
    process::{Command, Stdio},
};
use tokio::time::sleep;

/// 【共享服务】【串行操作】无参数，限时取得档案操作锁，返回随作用域释放的文件句柄。
async fn operation() -> Result<File> {
    let lock = lock_file("lifecycle.lock")?;
    timeout(Duration::from_secs(40), async {
        loop {
            match lock.try_lock() {
                Ok(()) => return Ok(lock),
                Err(TryLockError::WouldBlock) => sleep(Duration::from_millis(50)).await,
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
    })
    .await
    .context("等待其他服务管理操作超时")?
}

/// 【共享服务】【进程归属】无参数，返回是否仍有进程独占当前档案，不依据可能复用的 PID 发送信号。
pub fn running() -> Result<bool> {
    match lock_file("instance.lock")?.try_lock() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

impl Client {
    /// 【共享服务】【按需启动】使用指定可执行程序 bin 和首个工作目录 cwd，返回完成握手的唯一实例。
    pub async fn ensure(bin: &Path, cwd: &Path) -> Result<Self> {
        let _guard = operation().await?;
        Self::start_locked(bin, cwd).await
    }
    /// 【共享服务】【重启】在同一管理锁内停止原实例，再按 bin 和 cwd 创建实例并返回新客户端。
    pub async fn restart(bin: &Path, cwd: &Path) -> Result<Self> {
        let _guard = operation().await?;
        Self::stop_locked().await?;
        Self::start_locked(bin, cwd).await
    }
    /// 【共享服务】【后台启动】已持有管理锁时调用，以 bin 和 cwd 启动独立进程，返回握手结果。
    async fn start_locked(bin: &Path, cwd: &Path) -> Result<Self> {
        if running()? {
            return Self::discover()
                .await
                .context("已有共享服务但无法连接，未创建第二个后端");
        }
        ensure!(cwd.is_dir(), "启动工作目录不存在");
        let mut command = Command::new(bin);
        command
            .args(["app-server", "serve"])
            .arg("--cwd")
            .arg(sai_core::paths::canonicalize_clean(cwd)?)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for var in [
            sai_core::worker::ENV_CTL_ADDR,
            sai_core::worker::ENV_CTL_TOKEN,
            sai_core::worker::ENV_CALLER_SESSION,
            sai_core::worker::ENV_WORKER_DEPTH,
        ] {
            command.env_remove(var);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: 子进程只在 exec 前调用异步信号安全的 setsid，不持有父进程的终端会话
            unsafe {
                command.pre_exec(|| {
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
            command.creation_flags(0x00000008 | 0x00000200);
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("无法启动 {}", bin.display()))?;
        timeout(Duration::from_secs(15), async {
            loop {
                if let Some(status) = child.try_wait()? {
                    bail!("共享服务启动失败（{status}），请以前台命令 app-server serve 检查原因");
                }
                if let Ok(client) = Self::discover().await
                    && client.endpoint.pid == child.id()
                {
                    // 1. 【共享服务】【回收子进程】客户端仍存活而服务先停止时，及时回收退出状态
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    return Ok(client);
                }
                sleep(Duration::from_millis(60)).await;
            }
        })
        .await
        .context("等待共享服务握手超时")?
    }
    /// 【共享服务】【手动停止】无参数，确认服务清理并释放实例锁，返回是否曾有服务运行。
    pub async fn stop() -> Result<bool> {
        let _guard = operation().await?;
        Self::stop_locked().await
    }
    /// 【共享服务】【等待停机】持锁发出停止请求，等待已认领的计划收尾；超时不强杀进程。
    async fn stop_locked() -> Result<bool> {
        if !running()? {
            return Ok(false);
        }
        let client = Self::discover().await?;
        ensure!(
            matches!(client.request(Request::Stop).await?, Reply::Ready),
            "服务未接受停止请求"
        );
        timeout(Duration::from_secs(30), async {
            while running()? {
                sleep(Duration::from_millis(50)).await;
            }
            Ok(true)
        })
        .await
        .context("服务仍在结算已有任务，未强制停止")?
    }
}
