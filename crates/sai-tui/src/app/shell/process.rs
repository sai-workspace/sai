//! 【本地终端】【进程管理】通过 Alacritty 在独立线程处理伪终端读写、终端协议和回滚缓冲区。

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Osc52, RenderableContent, TermMode};
use alacritty_terminal::{Term, tty};
use tokio::sync::Notify;

use crate::kernel::tools::shell::ShellConfig;

#[derive(Default)]
struct Signals {
    redraw: Notify,
    exited: AtomicBool,
    writer: OnceLock<EventLoopSender>,
}

impl Signals {
    /// 【本地终端】【写入队列】将 msg 发往终端线程，通道关闭时通知前台回收进程，无返回值。
    fn send(&self, msg: Msg) {
        if let Some(tx) = self.writer.get()
            && tx.send(msg).is_err()
        {
            self.finish();
        }
    }

    /// 【本地终端】【退出通知】标记进程结束并唤醒前台，无参数和返回值。
    fn finish(&self) {
        self.exited.store(true, Ordering::Release);
        self.redraw.notify_one();
    }
}

struct Listener(Arc<Signals>);

impl EventListener for Listener {
    /// 【本地终端】【事件分发】接收终端内核的 event，仅响应绘制、退出及协议回写，无返回值。
    fn send_event(&self, event: Event) {
        match event {
            Event::Wakeup => self.0.redraw.notify_one(),
            Event::Exit => self.0.finish(),
            Event::PtyWrite(s) if !s.is_empty() => self.0.send(Msg::Input(s.into_bytes().into())),
            _ => {}
        }
    }
}

impl Drop for Listener {
    /// 【本地终端】【异常退出】终端线程因读写错误提前结束时也唤醒前台，无参数和返回值。
    fn drop(&mut self) {
        self.0.finish();
    }
}

#[derive(Clone, Copy)]
struct Size(WindowSize);

impl Size {
    /// 【本地终端】【窗口尺寸】根据文字区列数 cols 和行数 rows 返回可容纳宽字符的终端尺寸。
    fn new(cols: u16, rows: u16) -> Self {
        Self(WindowSize {
            num_cols: cols.max(2),
            num_lines: rows.max(1),
            cell_width: 0,
            cell_height: 0,
        })
    }
}

impl Dimensions for Size {
    /// 【本地终端】【初始行数】返回不含历史的窗口行数，无参数。
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    /// 【本地终端】【可见行数】返回窗口可见行数，无参数。
    fn screen_lines(&self) -> usize {
        self.0.num_lines.into()
    }

    /// 【本地终端】【可见列数】返回窗口可见列数，无参数。
    fn columns(&self) -> usize {
        self.0.num_cols.into()
    }
}

pub(crate) struct Shell {
    pub(super) visible: bool,
    terminal: Arc<FairMutex<Term<Listener>>>,
    signals: Arc<Signals>,
}

impl Shell {
    /// 【本地终端】【创建进程】在 cwd 按 config 启动 cols 列、rows 行的终端，返回实例或启动错误。
    pub(super) fn start(
        cwd: &Path,
        cols: u16,
        rows: u16,
        config: &ShellConfig,
    ) -> io::Result<Self> {
        // 1. 终端库遇到无效目录会沿用宿主目录，提前检查以免命令落在其他工作区
        if !std::fs::metadata(cwd)?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        let mut options = tty::Options {
            working_directory: Some(cwd.to_owned()),
            env: [
                ("TERM".into(), "xterm-256color".into()),
                ("COLORTERM".into(), "truecolor".into()),
                #[cfg(all(test, unix))]
                ("ENV".into(), "/dev/null".into()),
            ]
            .into(),
            ..Default::default()
        };
        configure_shell(&mut options, config)?;
        let size = Size::new(cols, rows);
        let pty = tty::new(&options, size.0, 0)?;

        // 2. 终端仅保留有限历史，禁用通过转义序列读写宿主剪贴板
        let signals = Arc::new(Signals::default());
        let config = Config {
            scrolling_history: 2000,
            osc52: Osc52::Disabled,
            ..Default::default()
        };
        let term = Term::new(config, &size, Listener(signals.clone()));
        let terminal = Arc::new(FairMutex::new(term));
        let events = EventLoop::new(
            terminal.clone(),
            Listener(signals.clone()),
            pty,
            true,
            false,
        )?;
        let _ = signals.writer.set(events.channel());
        // 3. 由终端线程持有伪终端，关闭通道后在线程内等待子进程退出
        drop(events.spawn());
        Ok(Self {
            visible: true,
            terminal,
            signals,
        })
    }

    /// 【本地终端】【等待输出】合并连续输出通知，收到画面变化或退出事件后返回，无参数。
    pub(super) async fn changed(&self) {
        self.signals.redraw.notified().await;
    }

    /// 【本地终端】【进程状态】返回终端线程是否已经结束，无参数。
    pub(in crate::app) fn exited(&self) -> bool {
        self.signals.exited.load(Ordering::Acquire)
    }

    /// 【本地终端】【输入模式】返回应用光标、括号粘贴等终端模式，无参数。
    pub(super) fn mode(&self) -> TermMode {
        *self.terminal.lock().mode()
    }

    /// 【本地终端】【发送输入】将 bytes 写入伪终端，输入时回到最新输出，无返回值。
    pub(super) fn write(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            self.scroll(Scroll::Bottom);
            self.signals.send(Msg::Input(bytes.into()));
        }
    }

    /// 【本地终端】【查看历史】按 scroll 指定的方向和距离滚动当前终端，无返回值。
    pub(super) fn scroll(&self, scroll: Scroll) {
        self.terminal.lock().scroll_display(scroll);
    }

    /// 【本地终端】【滚动定位】将帧内首行 first 按当时可滚动的总行数 max_scroll 换算到当前历史，无返回值。
    pub(in crate::app) fn scroll_to(&self, first: usize, max_scroll: usize) {
        let mut term = self.terminal.lock();
        let history = term.history_size();
        // 1. 抓取期间可能有新输出，按当前历史长度换算距离底部的行数
        let target = history
            - (first.min(max_scroll) * history)
                .checked_div(max_scroll)
                .unwrap_or(0);
        let delta = target as i32 - term.grid().display_offset() as i32;
        term.scroll_display(Scroll::Delta(delta));
    }

    /// 【本地终端】【读取画面】按 cols 列、rows 行同步窗口，将同一帧的可见内容和历史行数交给 draw 并返回绘制结果。
    pub(crate) fn with_screen<R>(
        &self,
        cols: u16,
        rows: u16,
        draw: impl FnOnce(RenderableContent<'_>, usize) -> R,
    ) -> R {
        let mut term = self.terminal.lock();
        let size = Size::new(cols, rows);
        if term.columns() != size.columns() || term.screen_lines() != size.screen_lines() {
            term.resize(size);
            self.signals.send(Msg::Resize(size.0));
        }
        draw(term.renderable_content(), term.history_size())
    }
}

impl Drop for Shell {
    /// 【本地终端】【关闭进程】会话销毁时请求终端线程释放伪终端，无参数和返回值。
    fn drop(&mut self) {
        self.signals.send(Msg::Shutdown);
    }
}

/// 【本地终端】【交互参数】将 config 选定的程序写入 options，程序缺失时返回启动错误。
fn configure_shell(options: &mut tty::Options, config: &ShellConfig) -> io::Result<()> {
    // 1. 【本地终端】【系统登录】macOS 缺省沿用终端库的 login 启动流程
    #[cfg(all(test, unix))]
    if config.terminal.is_none() {
        options.shell = Some(tty::Shell::new("/bin/sh".into(), vec!["-i".into()]));
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if config.terminal.is_none() {
        return Ok(());
    }
    let spec = config.terminal_shell();
    if !spec.available() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            spec.program.to_string_lossy().into_owned(),
        ));
    }
    if spec.is_git_bash() {
        options.env.insert("CHERE_INVOKING".into(), "1".into());
    }
    let program = spec.program.to_string_lossy().into_owned();
    // 2. 【本地终端】【路径转义】ConPTY 仅转义参数，带空格的程序路径必须单独加引号
    #[cfg(windows)]
    let program = {
        options.escape_args = true;
        format!("\"{program}\"")
    };
    let args = spec
        .args
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    options.shell = Some(tty::Shell::new(program, args));
    Ok(())
}
