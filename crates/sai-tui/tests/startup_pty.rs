//! 【终端启动】【伪终端回归】用独立配置启动真实进程，不依赖测试宿主的终端能力。
#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Terminal {
    child: Child,
    master: File,
    root: PathBuf,
    output: Vec<u8>,
}

impl Terminal {
    /// 【终端启动】【创建会话】可选脚本 shell 作为子进程的 SHELL，返回独立伪终端和输出缓冲区。
    fn open(shell: Option<&str>) -> Self {
        Self::with_mode(shell, false)
    }

    /// 【终端启动】【选择宿主】按 shell 和 shared 构建隔离的真实终端，返回可交互实例。
    fn with_mode(shell: Option<&str>, shared: bool) -> Self {
        let root = std::env::temp_dir().join(format!("sai-startup-{:x}", rand::random::<u64>()));
        fs::create_dir(&root).unwrap();
        let size = libc::winsize {
            ws_row: 40,
            ws_col: 140,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let (mut master, mut slave) = (-1, -1);
        // 1. 【终端启动】【描述符】openpty 成功后两个独立描述符各移交一次，主端不传给子进程
        let (master, slave) = unsafe {
            assert_eq!(
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    &size
                ),
                0
            );
            let master = File::from_raw_fd(master);
            let slave = File::from_raw_fd(slave);
            assert_eq!(
                libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC),
                0
            );
            (master, slave)
        };
        let mut command = Command::new(env!("CARGO_BIN_EXE_sai"));
        if !shared {
            command.arg("--no-daemon");
        }
        command
            .arg("--builtin")
            .env_clear()
            .env("TERM", "xterm-256color")
            .env("HOME", &root)
            .env("PATH", "/usr/bin:/bin")
            .current_dir(&root)
            .stdin(slave.try_clone().unwrap())
            .stdout(slave)
            .stderr(Stdio::null());
        if let Some(script) = shell {
            let path = root.join("user shell");
            fs::write(&path, script).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            command.env("SHELL", path);
        }
        // 2. 【终端启动】【控制终端】子进程只调用系统函数，以标准输入作为控制终端
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        Self {
            child,
            master,
            root,
            output: Vec::new(),
        }
    }

    /// 【终端启动】【进程状态】仅向测试档案查询，返回命令管理入口。
    fn service(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sai"));
        command
            .env_clear()
            .env("HOME", &self.root)
            .env("PATH", "/usr/bin:/bin")
            .current_dir(&self.root)
            .arg("app-server");
        command
    }

    /// 【终端启动】【读取进程】返回隔离服务状态，查询本身不启动服务。
    fn status(&self) -> serde_json::Value {
        let output = self.service().args(["status", "--json"]).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    /// 【终端启动】【检查输出】按原始字节查找 needle，返回是否出现完整序列。
    fn contains(&self, needle: &[u8]) -> bool {
        self.output.windows(needle.len()).any(|w| w == needle)
    }

    /// 【终端启动】【读取帧】读取到 needle 或 deadline，超时则判定输入仍被探测阻塞，无返回值。
    fn until(&mut self, needle: &[u8], deadline: Instant) {
        let mut fd = libc::pollfd {
            fd: self.master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let mut buf = [0; 8192];
        while !self.contains(needle) {
            let left = deadline.saturating_duration_since(Instant::now());
            // 【终端启动】【等待输出】fd 指向当前作用域内有效的单个 pollfd
            let ready = unsafe { libc::poll(&mut fd, 1, left.as_millis() as i32) };
            if ready < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
                continue;
            }
            assert!(ready > 0, "终端不应答时未能及时输出 {needle:?}");
            let n = self.master.read(&mut buf).unwrap();
            assert_ne!(n, 0);
            self.output.extend_from_slice(&buf[..n]);
        }
    }
}

impl Drop for Terminal {
    /// 【终端启动】【清理会话】无参数，测试退出时回收子进程并移除本次临时目录，无返回值。
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = self.service().arg("stop").output();
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// 【终端启动】【探测与输入】无参数，验证没有终端应答时可绘制和输入，迟到的图形应答不污染正文，无返回值。
#[test]
fn silent_terminal_accepts_input_and_filters_late_graphics_reply() {
    let mut tty = Terminal::open(None);
    let deadline = Instant::now() + Duration::from_millis(1200);
    tty.until(b"\x1b[?2026l", deadline);
    assert!(!tty.contains(b"\x1b[?u\x1b[c"));
    tty.master
        .write_all(b"\x1b[200~earlytext\x1b[201~")
        .unwrap();
    tty.until(b"earlytext", deadline);
    tty.until(b"\x1b_Gi=314159265", deadline);
    tty.master
        .write_all(b"\x1b_Gi=314159265;OK\x1b\\\x1b[200~latertext\x1b[201~")
        .unwrap();
    tty.until(b"latertext", deadline);
    assert!(!tty.contains(b"314159265;OK"));
    assert_eq!(tty.status()["running"], false);
}

/// 【终端启动】【常驻服务】默认终端退出后服务进程仍然运行，手动停止才释放进程锁。
#[test]
fn default_terminal_keeps_service_until_explicit_stop() {
    let mut tty = Terminal::with_mode(None, true);
    let deadline = Instant::now() + Duration::from_secs(12);
    tty.until(b"\x1b[?2026l", deadline);
    let before = loop {
        let status = tty.status();
        if status["sessions"][0]["clients"] == 1 {
            break status;
        }
        assert!(Instant::now() < deadline, "{status}");
        std::thread::sleep(Duration::from_millis(30));
    };
    tty.child.kill().unwrap();
    tty.child.wait().unwrap();
    let after = tty.status();
    assert_eq!(after["running"], true);
    assert_eq!(before["pid"], after["pid"]);
    assert!(tty.service().arg("stop").output().unwrap().status.success());
    assert_eq!(tty.status()["running"], false);
}

/// 【终端启动】【默认 Shell】向真实客户端发送 Ctrl+/，确认使用当前用户的程序并能交互执行命令。
#[test]
fn ctrl_slash_uses_current_shell_by_default() {
    let mut tty = Terminal::open(Some(
        "#!/bin/sh\necho SAI_SHELL_FROM_ENV\nexec /bin/sh -i\n",
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    tty.until(b"\x1b[?2026l", deadline);
    tty.master.write_all(b"\x1f").unwrap();
    tty.until(b"SAI_SHELL_FROM_ENV", deadline);
    tty.master
        .write_all(b"printf 'SHELL_TEST_%s\\n' DONE\r")
        .unwrap();
    tty.until(b"SHELL_TEST_DONE", deadline);
}
