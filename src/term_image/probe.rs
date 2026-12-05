//! 终端图形能力检测与单元格像素尺寸查询（参考 SAI `terminal_image/probe.rs`）。
//! 支持启动时对未知终端（如 Herdr 等带虚拟终端的复用器/工作区管理器）执行有界 Kitty `a=q` 与
//! CSI 16 t 格像素主动探测，并兼容 Kitty Graphics、iTerm2 Inline Image、Sixel 与通用真彩半块降级。

#[cfg(not(windows))]
use std::io::{self, IsTerminal, Write};
use std::sync::OnceLock;
#[cfg(not(windows))]
use std::time::{Duration, Instant};

#[cfg(not(windows))]
use crossterm::event;
use crossterm::event::Event;
#[cfg(not(windows))]
use crossterm::terminal;

#[cfg(not(windows))]
use super::probe_response::{ProbeReply, ProbeResponse};

const DEFAULT_CELL_WIDTH_PX: usize = 8;
const DEFAULT_CELL_HEIGHT_PX: usize = 16;

#[cfg(not(windows))]
const KITTY_QUERY_ID: u32 = 314_159_265;
#[cfg(not(windows))]
const KITTY_QUERY: &[u8] = b"\x1b_Gi=314159265,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";
#[cfg(not(windows))]
const PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// 启动探针缓存的终端图形能力与格像素尺寸。
#[derive(Clone, Copy, Default)]
struct ProbedCapabilities {
    kitty: Option<bool>,
    sixel: Option<bool>,
    cell_size: Option<(usize, usize)>,
}

static PROBED: OnceLock<ProbedCapabilities> = OnceLock::new();

/// 当前终端可用的图片显示协议。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageProtocol {
    Kitty,
    Iterm,
    Sixel,
    Halfblock,
}

impl ImageProtocol {
    /// 判断是否需要通过原生终端转义序列在同步帧提交层叠绘高清图片。
    pub const fn uses_native_graphics(self) -> bool {
        !matches!(self, Self::Halfblock)
    }
}

#[cfg(test)]
pub mod test_override {
    use std::cell::Cell;

    use super::ImageProtocol;

    thread_local! {
        static PROTOCOL: Cell<Option<ImageProtocol>> = const { Cell::new(None) };
    }

    /// 线程局部覆盖终端协议检测结果（仅用于单元测试，避免并行测试互相污染环境变量）。
    pub fn set(proto: Option<ImageProtocol>) {
        PROTOCOL.with(|c| c.set(proto));
    }

    pub fn get() -> Option<ImageProtocol> {
        PROTOCOL.with(Cell::get)
    }
}

/// 判断当前平台是否允许发送主动 VT 探针序列并通过 crossterm 事件流回收应答。
///
/// Windows 控制台通过 Win32 `ReadConsoleInputW` 读取事件，ConPTY 透传未知 CSI/APC 应答
/// （如 `\x1b[6;<h>;<w>t`、`\x1b_Gi=...;OK\x1b\\`）时，crossterm 会丢弃 `wVirtualKeyCode == 0`
/// 的 `ESC (0x1b)` 字节并将剩余可见字符上报为普通按键，导致启动时向输入框写入乱码。
///
/// 参数:
/// - `is_windows`: 当前是否为 Windows 平台
///
/// 返回:
/// - 非 Windows 平台返回 `true`，Windows 平台返回 `false`
pub const fn supports_active_vt_probe(is_windows: bool) -> bool {
    !is_windows
}

/// 在进入主事件循环和启动后台输入线程之前执行一次有界终端图形能力探测。
///
/// 对于剥离宿主环境变量（如 `TERM_PROGRAM=herdr`、`TERM=xterm-256color`）但支持 Kitty 图形协议的终端，
/// 在 Unix 平台上主动发送 Kitty `a=q` 探针确认真实支持，并在 `ioctl(TIOCGWINSZ)` 未上报像素尺寸时补查 CSI 16 t；
/// Windows 平台统一走环境变量识别与默认格尺寸，避免 ConPTY 应答被拆成普通字符落入输入框。
///
/// 返回:
/// - 探测窗口内用户提前输入的普通终端事件（交由调用方回放给事件循环）
pub fn initialize_terminal_graphics() -> Vec<Event> {
    // 1. Windows 平台跳过主动 VT 探针，避免 ConPTY 应答被 crossterm 丢弃 ESC 后作为普通字符输入
    if !supports_active_vt_probe(cfg!(windows)) {
        let _ = PROBED.set(ProbedCapabilities::default());
        return Vec::new();
    }
    #[cfg(not(windows))]
    {
        // 2. 已初始化、非交互 TTY、处于传统不透传复用器或已命中 iTerm2 时跳过主动探测
        if PROBED.get().is_some()
            || !io::stdin().is_terminal()
            || !io::stdout().is_terminal()
            || in_legacy_multiplexer()
            || supports_iterm_inline_image()
        {
            return Vec::new();
        }

        let need_kitty_probe = !known_kitty_graphics_env() && !supports_sixel_env();
        // crossterm 0.28 解析器会丢弃 CSI 16t 应答，Unix 格像素仅依赖 ioctl(TIOCGWINSZ) 与默认回退，
        // 避免无谓空等 120ms 启动超时。
        if !need_kitty_probe {
            let _ = PROBED.set(ProbedCapabilities::default());
            return Vec::new();
        }

        // 3. 在 raw mode 下同步完成有界 Kitty 探针（仅 200ms 上限），避免与后台读线程竞争 /dev/tty
        let mut response = ProbeResponse::new(KITTY_QUERY_ID);
        let mut caps = ProbedCapabilities::default();
        if let Ok(_guard) = RawModeGuard::enable() {
            caps.kitty = Some(run_kitty_query(&mut response).unwrap_or(false));
            response.finish_query();
        }
        let _ = PROBED.set(caps);
        response.into_input()
    }
    #[cfg(windows)]
    {
        Vec::new()
    }
}

#[cfg(not(windows))]
fn run_kitty_query(response: &mut ProbeResponse) -> io::Result<bool> {
    let mut out = io::stdout();
    out.write_all(KITTY_QUERY)?;
    out.flush()?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if !event::poll(remaining)? {
            break;
        }
        if let Some(reply) = response.push(event::read()?) {
            if let ProbeReply::Kitty(supported) = reply {
                return Ok(supported);
            }
        }
    }
    Ok(false)
}

#[cfg(not(windows))]
struct RawModeGuard(bool);

#[cfg(not(windows))]
impl RawModeGuard {
    fn enable() -> io::Result<Self> {
        let changed = !terminal::is_raw_mode_enabled()?;
        if changed {
            terminal::enable_raw_mode()?;
        }
        Ok(Self(changed))
    }
}

#[cfg(not(windows))]
impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.0 {
            let _ = terminal::disable_raw_mode();
        }
    }
}

/// 检测当前终端支持的最佳图片渲染协议（优先级：启动实测 Kitty > 已知环境 Kitty > iTerm2 > Sixel > Halfblock）。
pub fn detect_protocol() -> ImageProtocol {
    #[cfg(test)]
    if let Some(proto) = test_override::get() {
        return proto;
    }
    #[cfg(not(test))]
    {
        static CACHED_ENV_PROTO: OnceLock<ImageProtocol> = OnceLock::new();
        if let Some(caps) = PROBED.get() {
            if caps.kitty == Some(true) {
                return ImageProtocol::Kitty;
            }
        }
        let env_proto = *CACHED_ENV_PROTO.get_or_init(detect_protocol_from_env);
        if env_proto != ImageProtocol::Halfblock {
            return env_proto;
        }
        if let Some(caps) = PROBED.get() {
            if caps.sixel == Some(true) {
                return ImageProtocol::Sixel;
            }
        }
        return ImageProtocol::Halfblock;
    }
    #[cfg(test)]
    {
        if let Some(caps) = PROBED.get() {
            if caps.kitty == Some(true) {
                return ImageProtocol::Kitty;
            }
        }
        let env_proto = detect_protocol_from_env();
        if env_proto != ImageProtocol::Halfblock {
            return env_proto;
        }
        if let Some(caps) = PROBED.get() {
            if caps.sixel == Some(true) {
                return ImageProtocol::Sixel;
            }
        }
        ImageProtocol::Halfblock
    }
}

fn detect_protocol_from_env() -> ImageProtocol {
    if known_kitty_graphics_env() {
        return ImageProtocol::Kitty;
    }
    if supports_iterm_inline_image() {
        return ImageProtocol::Iterm;
    }
    if supports_sixel_env() {
        return ImageProtocol::Sixel;
    }
    ImageProtocol::Halfblock
}

/// 判断是否处于默认不透传图形协议的终端复用器（tmux/zellij/screen）内。
pub const fn is_multiplexer_env(tmux: bool, tmux_pane: bool, zellij: bool, screen: bool) -> bool {
    tmux || tmux_pane || zellij || screen
}

fn in_legacy_multiplexer() -> bool {
    is_multiplexer_env(
        std::env::var_os("TMUX").is_some(),
        std::env::var_os("TMUX_PANE").is_some(),
        std::env::var_os("ZELLIJ").is_some() || std::env::var_os("ZELLIJ_SESSION_NAME").is_some(),
        std::env::var_os("STY").is_some(),
    )
}

/// 结合环境变量判断当前宿主终端是否原生支持 Kitty 图形协议。
///
/// 参数:
/// - `kitty_window_id`: 是否存在 `KITTY_WINDOW_ID`
/// - `multiplexer`: 是否处于终端复用器内
/// - `term`: `TERM` 环境变量值
/// - `term_program`: `TERM_PROGRAM` 环境变量值
///
/// 返回:
/// - 已知支持 Kitty 图形协议时返回 `true`
pub fn known_kitty_graphics_from_env(
    kitty_window_id: bool,
    multiplexer: bool,
    term: Option<&str>,
    term_program: Option<&str>,
) -> bool {
    // 1. tmux/zellij/screen 默认不透传图形 APC，必须先于 KITTY_WINDOW_ID 拦截并降级为真彩半块
    if multiplexer {
        return false;
    }
    // 2. 显式 KITTY_WINDOW_ID 直接命中
    if kitty_window_id {
        return true;
    }
    // 3. 识别 Kitty / Ghostty 专用 terminfo（注意：foot 仅支持 Sixel，不支持 Kitty Graphics）
    if let Some(term) = term.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = term.to_ascii_lowercase();
        if lower == "kitty"
            || lower.contains("xterm-kitty")
            || lower.starts_with("xterm-ghostty")
        {
            return true;
        }
    }
    // 4. 大小写不敏感匹配已知原生支持 Kitty 图形协议的现代终端（含 WezTerm 与 ELYTerminal）
    let Some(program) = term_program.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    matches!(
        program.to_ascii_lowercase().as_str(),
        "elyterminal" | "ghostty" | "kitty" | "wezterm" | "konsole" | "rio"
    )
}

fn known_kitty_graphics_env() -> bool {
    let term = std::env::var("TERM").ok();
    let term_program = std::env::var("TERM_PROGRAM").ok();
    known_kitty_graphics_from_env(
        std::env::var_os("KITTY_WINDOW_ID").is_some(),
        in_legacy_multiplexer(),
        term.as_deref(),
        term_program.as_deref(),
    )
}

fn supports_iterm_inline_image() -> bool {
    if in_legacy_multiplexer() {
        return false;
    }
    std::env::var("TERM_PROGRAM")
        .map(|p| matches!(p.as_str(), "iTerm.app"))
        .unwrap_or(false)
}

fn supports_sixel_env() -> bool {
    if in_legacy_multiplexer() {
        return false;
    }
    if std::env::var_os("WT_SESSION").is_some() {
        return true;
    }
    if std::env::var("TERM")
        .map(|t| t.to_ascii_lowercase().starts_with("foot"))
        .unwrap_or(false)
    {
        return true;
    }
    std::env::var("TERM_PROGRAM")
        .map(|p| {
            p.eq_ignore_ascii_case("Windows_Terminal")
                || p.eq_ignore_ascii_case("mintty")
                || p.eq_ignore_ascii_case("foot")
        })
        .unwrap_or(false)
}

#[cfg(unix)]
fn ioctl_cell_pixel_size() -> Option<(usize, usize)> {
    use std::os::unix::io::AsRawFd;

    let mut ws = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let ret = unsafe { libc::ioctl(std::io::stdout().as_raw_fd(), libc::TIOCGWINSZ, &mut ws) };
    if ret == 0 && ws.ws_col > 0 && ws.ws_row > 0 && ws.ws_xpixel > 0 && ws.ws_ypixel > 0 {
        let cw = usize::from(ws.ws_xpixel) / usize::from(ws.ws_col);
        let ch = usize::from(ws.ws_ypixel) / usize::from(ws.ws_row);
        if (2..=128).contains(&cw) && (4..=256).contains(&ch) {
            return Some(normalize_mono_cell_pixels(cw, ch));
        }
    }
    None
}

#[cfg(not(unix))]
fn ioctl_cell_pixel_size() -> Option<(usize, usize)> {
    None
}

/// 查询当前终端单个字符格的像素宽高（优先 `TIOCGWINSZ`，其次启动 CSI 16 t 实测，失败回退 `8x16`）。
///
/// 返回:
/// - `(cell_width_px, cell_height_px)`
pub fn cell_pixel_size() -> (usize, usize) {
    if let Some(size) = ioctl_cell_pixel_size() {
        return size;
    }
    if let Some(size) = PROBED.get().and_then(|c| c.cell_size) {
        return size;
    }
    (DEFAULT_CELL_WIDTH_PX, DEFAULT_CELL_HEIGHT_PX)
}

/// 校正异常的单元格高宽比（正常等宽字体约 2:1，超出 1.4~2.6 时钳位回 2:1 避免图片拉伸）。
#[cfg(not(windows))]
pub fn normalize_mono_cell_pixels(cell_pw: usize, cell_ph: usize) -> (usize, usize) {
    let cw = cell_pw.max(1);
    let ch = cell_ph.max(1);
    let lo = (cw * 7 / 5).max(1);
    let hi = (cw * 13 / 5).max(lo);
    if ch < lo || ch > hi {
        (cw, cw * 2)
    } else {
        (cw, ch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kitty_probe_blocks_multiplexer_excludes_foot_and_includes_wezterm() {
        // 1. 即使存在 KITTY_WINDOW_ID，复用器（tmux/screen）环境下也必须禁用原生 Kitty
        assert!(!known_kitty_graphics_from_env(
            true,
            true,
            Some("xterm-kitty"),
            Some("kitty"),
        ));
        // 2. foot 仅支持 Sixel，不得被误判为 Kitty
        assert!(!known_kitty_graphics_from_env(
            false,
            false,
            Some("foot"),
            Some("foot"),
        ));
        // 3. WezTerm 原生支持 Kitty Graphics 协议
        assert!(known_kitty_graphics_from_env(
            false,
            false,
            Some("xterm-256color"),
            Some("WezTerm"),
        ));
    }
}
