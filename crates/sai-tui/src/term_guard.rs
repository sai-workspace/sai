//! 【TUI 终端生命周期】【终端状态切换与进程级 stderr 隔离守卫】
//! 负责进入/恢复备用屏与原始模式，并在 TUI 独占屏幕期间将进程级 `stderr` 重定向至空设备
//! （Unix `/dev/null`、Windows `NUL`），防止 `ratex-unicode-font`、`resvg`/`fontdb` 等底层依赖
//! 直接调用 `eprintln!` 或 C 库写 `stderr` 破坏终端界面与输入框内容。
//! 挂起调用外部 `$EDITOR`、发生 `panic` 或正常退出时自动还原原始 `stderr`；调试期可设置
//! 环境变量 `SAI_KEEP_STDERR=1` 保留原始输出。

use std::io::{self, Write};
use std::sync::Mutex;

use anyhow::Result;
use crossterm::cursor;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture,
};
use crossterm::execute;
use crossterm::terminal::{
    EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode,
};

use crate::keyboard;

/// RAII 守卫：在离开作用域时确保还原进程级 `stderr`（可与 `restore_terminal` 幂等共存）。
pub struct StderrGuard;

impl Drop for StderrGuard {
    fn drop(&mut self) {
        restore_stderr();
    }
}

/// 【TUI 终端】【开启 stderr 隔离并返回 RAII 守卫】
/// 在进入备用屏后调用，确保任何提前返回路径都会在退出前恢复原始 `stderr`。
///
/// 返回:
/// - 离开作用域时自动调用 [`restore_stderr`] 的 [`StderrGuard`]
pub fn silence_stderr_guard() -> StderrGuard {
    silence_stderr();
    StderrGuard
}

/// 【TUI 终端】【恢复主屏与 stderr】退出备用屏、关闭鼠标/粘贴/增强键盘协议并还原原始 `stderr`。
///
/// 返回:
/// - 终端控制序列或 raw mode 退出失败时返回错误（即使失败仍会优先还原 `stderr`）
pub fn restore_terminal() -> Result<()> {
    let mut stdout = io::stdout();
    // 1. 必须在离开备用屏之前弹出 Kitty 键盘增强协议，并解除同步更新与光标隐藏
    keyboard::disable(&mut stdout);
    let exec_res = execute!(
        stdout,
        EndSynchronizedUpdate,
        cursor::Show,
        DisableFocusChange,
        DisableMouseCapture,
        DisableBracketedPaste,
        LeaveAlternateScreen
    );
    let _ = stdout.flush();
    let raw_res = disable_raw_mode();
    // 2. 无论终端恢复是否报错，均立即还原 stderr，确保报错信息与 panic 堆栈输出到主屏
    restore_stderr();
    exec_res?;
    raw_res?;
    Ok(())
}

/// 【TUI 终端】【从外部编辑器返回恢复 TUI】重新进入原始模式与备用屏，并重新隔离 `stderr`。
///
/// 参数:
/// - `mouse_capture`: 是否重新开启终端鼠标捕获
///
/// 返回:
/// - 终端控制序列或 raw mode 进入失败时返回错误
pub fn resume_terminal(mouse_capture: bool) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableFocusChange
    )?;
    if mouse_capture {
        execute!(stdout, EnableMouseCapture)?;
    }
    keyboard::enable(&mut stdout);
    silence_stderr();
    Ok(())
}

#[cfg(unix)]
mod platform {
    use std::fs::OpenOptions;
    use std::io::{self, Write};
    use std::os::fd::AsRawFd;

    use super::Mutex;

    static SAVED_STDERR_FD: Mutex<Option<i32>> = Mutex::new(None);

    /// 将当前进程 `STDERR_FILENO` 原子重定向至 `/dev/null`，并保存原句柄以便还原。
    pub(super) fn silence_stderr() {
        if std::env::var_os("SAI_KEEP_STDERR").is_some() {
            return;
        }
        let mut guard = SAVED_STDERR_FD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_some() {
            return;
        }
        // 1. 先冲刷已有 stderr 缓冲，避免残留内容在切换后错位输出
        let _ = io::stderr().flush();
        let Ok(null_file) = OpenOptions::new().write(true).open("/dev/null") else {
            return;
        };
        // 2. 复制原始 stderr 描述符并标记 FD_CLOEXEC，防止泄露给子进程
        let saved = unsafe { libc::dup(libc::STDERR_FILENO) };
        if saved < 0 {
            return;
        }
        unsafe {
            let _ = libc::fcntl(saved, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        // 3. 原子将 fd 2 指向 /dev/null；失败时关闭 saved 保持原状
        let dup_rc = unsafe { libc::dup2(null_file.as_raw_fd(), libc::STDERR_FILENO) };
        if dup_rc < 0 {
            unsafe {
                let _ = libc::close(saved);
            }
            return;
        }
        *guard = Some(saved);
    }

    /// 将此前保存的原始 `STDERR_FILENO` 原子还原并关闭备份句柄。
    pub(super) fn restore_stderr() {
        let mut guard = SAVED_STDERR_FD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(saved) = guard.take() else {
            return;
        };
        let _ = io::stderr().flush();
        unsafe {
            let _ = libc::dup2(saved, libc::STDERR_FILENO);
            let _ = libc::close(saved);
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::fs::{File, OpenOptions};
    use std::io::{self, Write};
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;

    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, SetStdHandle};

    use super::Mutex;

    static SAVED_STDERR_HANDLE: Mutex<Option<isize>> = Mutex::new(None);
    static NUL_SINK: OnceLock<File> = OnceLock::new();

    /// 将当前进程 `STD_ERROR_HANDLE` 重定向至 `NUL` 设备，并保存原句柄以便还原。
    pub(super) fn silence_stderr() {
        if std::env::var_os("SAI_KEEP_STDERR").is_some() {
            return;
        }
        let mut guard = SAVED_STDERR_HANDLE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_some() {
            return;
        }
        let _ = io::stderr().flush();
        let nul_file = match NUL_SINK.get() {
            Some(f) => f,
            None => {
                let Ok(opened) = OpenOptions::new().write(true).open("NUL") else {
                    return;
                };
                let _ = NUL_SINK.set(opened);
                let Some(f) = NUL_SINK.get() else {
                    return;
                };
                f
            }
        };
        let orig = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
        let ok = unsafe { SetStdHandle(STD_ERROR_HANDLE, nul_file.as_raw_handle()) };
        if ok != 0 {
            *guard = Some(orig as isize);
        }
    }

    /// 将此前保存的原始 `STD_ERROR_HANDLE` 还原至进程标准错误句柄。
    pub(super) fn restore_stderr() {
        let mut guard = SAVED_STDERR_HANDLE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(orig) = guard.take() else {
            return;
        };
        let _ = io::stderr().flush();
        unsafe {
            let _ = SetStdHandle(STD_ERROR_HANDLE, orig as *mut core::ffi::c_void);
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    pub(super) fn silence_stderr() {}
    pub(super) fn restore_stderr() {}
}

/// 隔离进程级 `stderr` 输出（幂等，重复调用安全）。
pub fn silence_stderr() {
    platform::silence_stderr();
}

/// 还原进程级 `stderr` 输出（幂等，重复调用安全）。
pub fn restore_stderr() {
    platform::restore_stderr();
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs::File;
    use std::io::Read;
    use std::os::fd::FromRawFd;

    use super::*;

    #[test]
    fn silence_stderr_blocks_dependency_eprintln_and_restores_cleanly() {
        // 1. 构造管道临时接管进程 fd 2，验证 silence 期间无任何字节泄漏、restore 后立即恢复
        let mut pipe_fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let orig_real_stderr = unsafe { libc::dup(libc::STDERR_FILENO) };
        assert!(orig_real_stderr >= 0);

        // 先确保没有残留隔离态，再将 fd 2 接到测试管道写端
        restore_stderr();
        assert_eq!(
            unsafe { libc::dup2(pipe_fds[1], libc::STDERR_FILENO) },
            libc::STDERR_FILENO
        );
        unsafe {
            let _ = libc::close(pipe_fds[1]);
        }

        // 2. 开启隔离（并验证二次调用幂等），向 OS fd 2 写入模拟的 ratex 日志
        {
            let _guard = silence_stderr_guard();
            silence_stderr();
            let _ =
                io::stderr().write_all(b"[ratex-unicode-font] found via system-fonts: test.ttf\n");
            let _ = io::stderr().flush();
        }

        // 3. 守卫退出后 stderr 自动还原至管道，此时写入应正常送达
        let _ = io::stderr().write_all(b"after-restore-ok\n");
        let _ = io::stderr().flush();

        // 4. 恢复真实进程 stderr 并关闭管道写端，读取全部捕获输出
        assert_eq!(
            unsafe { libc::dup2(orig_real_stderr, libc::STDERR_FILENO) },
            libc::STDERR_FILENO
        );
        unsafe {
            let _ = libc::close(orig_real_stderr);
        }

        let mut reader = unsafe { File::from_raw_fd(pipe_fds[0]) };
        let mut captured = String::new();
        reader.read_to_string(&mut captured).unwrap();

        assert!(
            !captured.contains("ratex-unicode-font"),
            "silenced stderr must not leak dependency logs: {captured:?}"
        );
        assert!(
            captured.contains("after-restore-ok"),
            "restored stderr must resume normal output: {captured:?}"
        );
    }
}
