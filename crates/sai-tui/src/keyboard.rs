//! 终端键盘增强协议（Kitty Keyboard Protocol）探测与生命周期管理。
//!
//! Linux / macOS 下的 Kitty、Ghostty、WezTerm 等终端在默认传统模式中，
//! 会将 `Shift+Enter` 编码为与普通 `Enter` 相同的 `\r` (0x0D)，导致直接提交消息。
//! 进入备用屏时直接压入 `DISAMBIGUATE_ESCAPE_CODES`，退出前成对弹出，不等待能力查询。

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(not(windows))]
use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
#[cfg(not(windows))]
use crossterm::execute;

#[cfg(any(not(windows), test))]
static ENHANCEMENT_ACTIVE: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
static RESTORE_WINDOWS_VT_INPUT: AtomicBool = AtomicBool::new(false);

/// 【终端启动】【键盘模式】无参数，返回是否可以对交互终端发送成对的协议栈指令。
#[cfg(not(windows))]
fn use_keyboard_stack() -> bool {
    use std::io::{self, IsTerminal};
    !cfg!(test)
        && io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && !std::env::var("TERM").is_ok_and(|term| term == "dumb")
}

/// 清除 Windows 控制台输入句柄上继承自父 Shell 的 `ENABLE_VIRTUAL_TERMINAL_INPUT` 标志位。
///
/// `crossterm` 在 Windows 下通过 `ReadConsoleInputW` 解析按键，不会解析 VT 字节流；
/// 若输入句柄开启了该标志，焦点通知（`\x1b[I`）或方向键等序列会被剥离 ESC 后作为普通字符输入。
#[cfg(windows)]
fn disable_windows_vt_input() {
    use std::fs::OpenOptions;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, SetConsoleMode,
    };

    if cfg!(test) {
        return;
    }
    // 1. 打开活动控制台输入句柄并读取当前模式
    let Ok(console) = OpenOptions::new().read(true).write(true).open("CONIN$") else {
        return;
    };
    let handle = console.as_raw_handle();
    let mut mode = 0u32;
    if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
        return;
    }
    // 2. 若继承了 VT 输入位则关闭并记录，退出时还原给宿主 Shell
    if (mode & ENABLE_VIRTUAL_TERMINAL_INPUT) != 0 {
        let next_mode = mode & !ENABLE_VIRTUAL_TERMINAL_INPUT;
        if unsafe { SetConsoleMode(handle, next_mode) } != 0 {
            RESTORE_WINDOWS_VT_INPUT.store(true, Ordering::SeqCst);
        }
    }
}

/// 还原退出前曾由本进程临时关闭的 Windows `ENABLE_VIRTUAL_TERMINAL_INPUT` 标志位。
#[cfg(windows)]
fn restore_windows_vt_input() {
    use std::fs::OpenOptions;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, SetConsoleMode,
    };

    if cfg!(test) || !RESTORE_WINDOWS_VT_INPUT.swap(false, Ordering::SeqCst) {
        return;
    }
    // 1. 打开活动控制台输入句柄并补回原始 VT 输入位
    let Ok(console) = OpenOptions::new().read(true).write(true).open("CONIN$") else {
        return;
    };
    let handle = console.as_raw_handle();
    let mut mode = 0u32;
    if unsafe { GetConsoleMode(handle, &mut mode) } != 0 {
        let _ = unsafe { SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_INPUT) };
    }
}

/// 在已开启 raw mode 且进入备用屏后，按需压入 Kitty 键盘增强协议（Windows 下同步关闭残留 VT 输入模式）。
///
/// 参数:
/// - `writer`: 终端输出流（通常为 stdout）
///
/// 返回:
/// - 实际压入协议栈时返回 `true`，跳过或失败时返回 `false`
pub fn enable<W: Write>(writer: &mut W) -> bool {
    #[cfg(windows)]
    {
        // 1. Windows 控制台原生区分 Shift+Enter，无需压入 Kitty 协议，仅需确保关闭残留 VT 输入位
        let _ = writer;
        disable_windows_vt_input();
        false
    }
    #[cfg(not(windows))]
    {
        // 1. 【终端启动】【键盘模式】未知私有 CSI 由终端忽略，不调用会阻塞输入队列的同步查询
        if ENHANCEMENT_ACTIVE.load(Ordering::SeqCst) || !use_keyboard_stack() {
            return false;
        }
        // 2. 仅压入 Level 1 消歧义标志，精准区分 Shift+Enter / Ctrl+Enter / Alt+Enter 且不影响普通字符
        if execute!(
            writer,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
        .is_ok()
        {
            ENHANCEMENT_ACTIVE.store(true, Ordering::SeqCst);
            return true;
        }
        false
    }
}

/// 在离开备用屏前弹出已压入的 Kitty 键盘增强协议（Windows 下同步还原原始 VT 输入模式），避免残留到主屏影响 Shell。
///
/// 参数:
/// - `writer`: 终端输出流（通常为 stdout）
///
/// 返回:
/// - 无
pub fn disable<W: Write>(writer: &mut W) {
    #[cfg(windows)]
    {
        let _ = writer;
        restore_windows_vt_input();
    }
    #[cfg(not(windows))]
    {
        if ENHANCEMENT_ACTIVE.swap(false, Ordering::SeqCst) {
            let _ = execute!(writer, PopKeyboardEnhancementFlags);
        }
    }
}

/// 查询当前是否处于键盘增强协议激活状态（供测试与状态诊断使用）。
///
/// 返回:
/// - 已压入且尚未弹出时返回 `true`
#[cfg(test)]
pub fn is_active() -> bool {
    ENHANCEMENT_ACTIVE.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disable_is_noop_when_not_enabled() {
        let mut buf = Vec::new();
        assert!(!is_active());
        disable(&mut buf);
        assert!(buf.is_empty());
        assert!(!is_active());
    }

    #[test]
    fn enable_skips_probing_in_unit_tests() {
        let mut buf = Vec::new();
        assert!(!enable(&mut buf));
        assert!(buf.is_empty());
        assert!(!is_active());
    }
}
