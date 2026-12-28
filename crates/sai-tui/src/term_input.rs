//! 独立终端输入读取线程控制器（支持外部编辑器期间暂停释放 `/dev/tty` 与退出时优雅停机）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crossterm::event::{Event, poll, read};
use tokio::sync::mpsc;

/// 非阻塞事件排空超时：
/// 在 `crossterm` 的 `use-dev-tty` Unix 后端中，`Duration::ZERO` 会被 `while !t.is_zero()` 直接跳过；
/// 使用 `200µs` 既不会在构造 `PollTimeout` 到进入循环的极短时间内过期，又在底层 `filedescriptor::poll`
/// 中按毫秒截断为 `0ms` 纯非阻塞。
pub const NONBLOCK_POLL_TIMEOUT: Duration = Duration::from_micros(200);

struct TerminalInputControl {
    stop: AtomicBool,
    pause_requested: AtomicBool,
    paused: Mutex<bool>,
    cv: Condvar,
}

/// 终端输入异步转发器，负责把阻塞式 `crossterm::event::read` 转为 Tokio 通道事件。
pub struct TerminalInputReader {
    ctrl: Arc<TerminalInputControl>,
    pub rx: mpsc::UnboundedReceiver<Event>,
    #[cfg(not(windows))]
    graphics: crate::term_image::probe::GraphicsProbe,
}

impl TerminalInputReader {
    /// 启动后台阻塞输入线程，将终端事件转发至异步通道供 `tokio::select!` 即时消费。
    ///
    /// 返回:
    /// - 包含事件接收端与暂停控制器的 `TerminalInputReader`
    pub fn spawn() -> Self {
        let ctrl = Arc::new(TerminalInputControl {
            stop: AtomicBool::new(false),
            pause_requested: AtomicBool::new(false),
            paused: Mutex::new(false),
            cv: Condvar::new(),
        });
        let (tx, rx) = mpsc::unbounded_channel();
        let worker_ctrl = Arc::clone(&ctrl);

        std::thread::spawn(move || {
            loop {
                if worker_ctrl.stop.load(Ordering::Acquire) {
                    break;
                }
                // 1. 外部编辑器需要独占 /dev/tty 时，先确认暂停并等待恢复信号
                if worker_ctrl.pause_requested.load(Ordering::Acquire) {
                    let mut guard = worker_ctrl
                        .paused
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *guard = true;
                    worker_ctrl.cv.notify_all();
                    while worker_ctrl.pause_requested.load(Ordering::Acquire)
                        && !worker_ctrl.stop.load(Ordering::Acquire)
                    {
                        guard = worker_ctrl
                            .cv
                            .wait(guard)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                    *guard = false;
                    continue;
                }
                // 2. 以 40ms 轮询终端事件，收到事件后立即排空积压批量送入异步通道
                match poll(Duration::from_millis(40)) {
                    Ok(true) => {
                        if worker_ctrl.pause_requested.load(Ordering::Acquire)
                            || worker_ctrl.stop.load(Ordering::Acquire)
                        {
                            continue;
                        }
                        if let Ok(ev) = read() {
                            if tx.send(ev).is_err() {
                                break;
                            }
                            while !worker_ctrl.pause_requested.load(Ordering::Acquire)
                                && !worker_ctrl.stop.load(Ordering::Acquire)
                                && poll(NONBLOCK_POLL_TIMEOUT).unwrap_or(false)
                            {
                                match read() {
                                    Ok(next_ev) => {
                                        if tx.send(next_ev).is_err() {
                                            return;
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                        }
                    }
                    Ok(false) => {}
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        });

        Self {
            ctrl,
            rx,
            #[cfg(not(windows))]
            graphics: crate::term_image::probe::GraphicsProbe::start(),
        }
    }

    /// 【终端输入】【批量分发】无参数，返回本批用户事件和图像协议变更标志，输入线程关闭时返回空值。
    pub async fn next_batch(&mut self) -> Option<(Vec<Event>, bool)> {
        // 1. 【终端输入】【应答超时】只有可能属于协议的残片需要定时唤醒，取消等待不会丢掉已读按键
        #[cfg(not(windows))]
        let first = if let Some(wait) = self.graphics.remaining() {
            match tokio::time::timeout(wait, self.rx.recv()).await {
                Ok(event) => event?,
                Err(_) => return Some((self.graphics.expire(), false)),
            }
        } else {
            self.rx.recv().await?
        };
        #[cfg(windows)]
        let first = self.rx.recv().await?;
        // 2. 【终端输入】【顺序交付】从同一输入队列连续读取至多 512 项，不在处理批次时挂起
        let mut events = Vec::with_capacity(16);
        #[cfg(not(windows))]
        let mut changed = false;
        #[cfg(windows)]
        let changed = false;
        for event in std::iter::once(first)
            .chain(std::iter::from_fn(|| self.rx.try_recv().ok()))
            .take(512)
        {
            #[cfg(not(windows))]
            {
                changed |= self.graphics.push(event, &mut events);
            }
            #[cfg(windows)]
            events.push(event);
        }
        Some((events, changed))
    }

    /// 暂停输入线程并同步等待其彻底停止读取 `/dev/tty`（供 `$EDITOR` 外部编辑器安全接管终端）。
    pub fn pause(&mut self) {
        self.ctrl.pause_requested.store(true, Ordering::Release);
        let mut guard = self
            .ctrl
            .paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*guard {
            guard = self
                .ctrl
                .cv
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        while self.rx.try_recv().is_ok() {}
    }

    /// 恢复输入线程继续读取终端事件（外部编辑器退出后调用）。
    pub fn resume(&mut self) {
        while self.rx.try_recv().is_ok() {}
        let _guard = self
            .ctrl
            .paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.ctrl.pause_requested.store(false, Ordering::Release);
        self.ctrl.cv.notify_all();
    }

    /// 通知输入线程退出。
    pub fn stop(&self) {
        self.ctrl.stop.store(true, Ordering::Release);
        self.ctrl.pause_requested.store(false, Ordering::Release);
        self.ctrl.cv.notify_all();
    }
}
