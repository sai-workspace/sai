//! 【内置内核】【跨平台 Shell 适配】参考 `sai/src/platform/shell_selection.rs` 与 `shell.rs`，
//! 在 Windows 下优先选用 `pwsh.exe` / `powershell.exe`，通过 `-NoLogo -NoProfile -NonInteractive
//! -EncodedCommand`（UTF-16LE Base64）注入 UTF-8 前导并消除二次转义，兼容 `cmd.exe /S /C` 回退、
//! `CREATE_NO_WINDOW` 防闪窗、`taskkill /T /F` 进程树清理以及跨块 UTF-8/系统代码页解码。

use std::ffi::{OsStr, OsString};
#[cfg(not(windows))]
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

#[cfg(any(windows, test))]
use base64::Engine;
use tokio::process::Command;

/// Shell 的参数与语法风格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellFlavor {
    /// 传统 Windows 命令解释器（`cmd.exe`）
    Cmd,
    /// PowerShell 7（`pwsh`）或 Windows PowerShell（`powershell.exe`）
    PowerShell,
    /// POSIX 兼容 Shell（`bash` / `zsh` / `sh` / `fish`）
    Posix,
    /// 未知 Shell 程序
    Unknown,
}

impl ShellFlavor {
    /// 判断执行脚本时是否应套用 PowerShell 语法。
    ///
    /// 返回:
    /// - Windows 未知 Shell 默认按 PowerShell 语法处理，避免误走 cmd 导致静默错解
    #[cfg(test)]
    pub const fn uses_powershell_syntax(self) -> bool {
        matches!(self, Self::PowerShell | Self::Unknown)
    }
}

/// 一次完整的 Shell 启动规格（可执行程序 + 参数列表 + 识别出的风格）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInvocation {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub flavor: ShellFlavor,
}

/// 按程序路径或文件名识别 Shell 风格（同时兼容 `/` 与 `\` 路径分隔符）。
///
/// 参数:
/// - `program`: Shell 程序名或完整路径
///
/// 返回:
/// - 对应的 `ShellFlavor`
pub fn shell_flavor(program: &OsStr) -> ShellFlavor {
    match program_name(program).as_str() {
        "cmd" | "cmd.exe" => ShellFlavor::Cmd,
        "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => ShellFlavor::PowerShell,
        "sh" | "sh.exe" | "bash" | "bash.exe" | "zsh" | "zsh.exe" | "fish" | "fish.exe" => {
            ShellFlavor::Posix
        }
        _ => ShellFlavor::Unknown,
    }
}

/// 构造当前平台用于执行脚本的 `ShellInvocation`。
///
/// 参数:
/// - `script`: 待执行的命令或脚本文本
///
/// 返回:
/// - 包含目标程序、参数与风格的 `ShellInvocation`
pub fn command_invocation(script: &str) -> ShellInvocation {
    let program = preferred_shell_program();
    let flavor = shell_flavor(&program);
    let args = script_args_for_platform(flavor, script);
    ShellInvocation {
        program,
        args,
        flavor,
    }
}

/// 构造可直接启动的异步 `tokio::process::Command`（自动附带平台进程隔离与隐藏控制台窗口）。
///
/// 参数:
/// - `script`: 待执行的命令或脚本文本
///
/// 返回:
/// - 已配置好程序、参数及平台隔离标志的 `Command`
pub fn build_shell_command(script: &str) -> Command {
    let inv = command_invocation(script);
    let mut cmd = Command::new(&inv.program);
    cmd.args(&inv.args);
    isolate_command(&mut cmd);
    cmd
}

/// 返回用于系统提示词的当前平台 Shell 简短描述标签。
///
/// 返回:
/// - 如 `"powershell"` / `"cmd"` / `"posix"`
pub fn prompt_shell_label() -> &'static str {
    let program = preferred_shell_program();
    match shell_flavor(&program) {
        ShellFlavor::PowerShell => "powershell",
        ShellFlavor::Cmd => "cmd",
        ShellFlavor::Posix => "posix",
        ShellFlavor::Unknown => {
            if cfg!(windows) {
                "powershell"
            } else {
                "posix"
            }
        }
    }
}

/// 按风格构造脚本执行参数（Windows 与跨平台单元测试复用同一核心实现）。
///
/// 参数:
/// - `flavor`: 目标 Shell 风格
/// - `script`: 原始脚本文本
///
/// 返回:
/// - 传递给 Shell 进程的参数向量
#[cfg(any(windows, test))]
pub fn script_args(flavor: ShellFlavor, script: &str) -> Vec<OsString> {
    match flavor {
        // 1. cmd 使用 /S 保留引号原样，并在执行前切换 UTF-8 代码页避免中文乱码
        ShellFlavor::Cmd => vec![
            OsString::from("/S"),
            OsString::from("/C"),
            OsString::from(format!("chcp 65001>nul & {script}")),
        ],
        // 2. POSIX 兼容 Shell 走登录命令模式
        ShellFlavor::Posix => vec![OsString::from("-lc"), OsString::from(script)],
        // 3. PowerShell 关闭横幅/用户配置/交互提示，用 UTF-16LE Base64 消除二次参数解析
        ShellFlavor::PowerShell | ShellFlavor::Unknown => vec![
            OsString::from("-NoLogo"),
            OsString::from("-NoProfile"),
            OsString::from("-NonInteractive"),
            OsString::from("-EncodedCommand"),
            powershell_encoded_command(script),
        ],
    }
}

fn script_args_for_platform(flavor: ShellFlavor, script: &str) -> Vec<OsString> {
    #[cfg(windows)]
    {
        script_args(flavor, script)
    }
    #[cfg(not(windows))]
    {
        let _ = flavor;
        vec![OsString::from("-lc"), OsString::from(script)]
    }
}

/// 构造 PowerShell `-EncodedCommand` 所需的 UTF-16LE Base64 参数，并注入 UTF-8 输出前导。
///
/// 参数:
/// - `script`: 原始 PowerShell 脚本文本
///
/// 返回:
/// - Base64 编码后的命令字符串
#[cfg(any(windows, test))]
pub fn powershell_encoded_command(script: &str) -> OsString {
    // 1. 统一设置控制台输入输出与管道编码为无 BOM UTF-8，确保原生命令与 PowerShell 均不乱码
    let wrapped = format!(
        "[Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false); \
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); \
$OutputEncoding = [System.Text.UTF8Encoding]::new($false); \
{script}"
    );
    // 2. 按 PowerShell 约定转为 UTF-16LE 字节流
    let mut utf16le = Vec::with_capacity(wrapped.len() * 2);
    for unit in wrapped.encode_utf16() {
        utf16le.extend_from_slice(&unit.to_le_bytes());
    }
    // 3. Base64 仅包含命令行安全字符，避免空格、引号、反斜杠与中文再次被解析
    base64::engine::general_purpose::STANDARD
        .encode(utf16le)
        .into()
}

/// 根据 Windows 候选环境按优先级决定非交互脚本 Shell。
///
/// 参数:
/// - `shell_env`: `SHELL` 环境变量
/// - `pwsh_available`: PATH 中是否存在 `pwsh.exe`
/// - `powershell_available`: PATH 中是否存在 `powershell.exe`
/// - `comspec`: `COMSPEC` 环境变量
///
/// 返回:
/// - 最终选中的 Shell 程序名或路径
#[cfg(any(windows, test))]
pub fn select_windows_shell(
    shell_env: Option<&OsStr>,
    pwsh_available: bool,
    powershell_available: bool,
    comspec: Option<&OsStr>,
) -> OsString {
    // 1. 优先尊重显式配置的 SHELL 环境变量
    if let Some(shell) = shell_env.filter(|v| !v.is_empty()) {
        return shell.to_owned();
    }
    // 2. 优先 PowerShell 7 (pwsh.exe)，其次系统自带 Windows PowerShell (powershell.exe)
    if pwsh_available {
        return OsString::from("pwsh.exe");
    }
    if powershell_available {
        return OsString::from("powershell.exe");
    }
    // 3. 最后回退 COMSPEC 或 cmd.exe
    comspec
        .filter(|v| !v.is_empty())
        .map(OsStr::to_owned)
        .unwrap_or_else(|| OsString::from("cmd.exe"))
}

fn preferred_shell_program() -> OsString {
    #[cfg(windows)]
    {
        select_windows_shell(
            non_empty_env("SHELL").as_deref(),
            executable_in_path("pwsh.exe").is_some(),
            executable_in_path("powershell.exe").is_some(),
            non_empty_env("COMSPEC").as_deref(),
        )
    }
    #[cfg(not(windows))]
    {
        non_empty_env("SHELL").unwrap_or_else(|| {
            if Path::new("/bin/bash").exists() {
                OsString::from("/bin/bash")
            } else if Path::new("/bin/zsh").exists() {
                OsString::from("/bin/zsh")
            } else {
                OsString::from("/bin/sh")
            }
        })
    }
}

/// 为子进程附加平台隔离属性：Unix 下 `setsid` 建立独立进程组；Windows 下隐藏控制台窗口。
pub fn isolate_command(cmd: &mut Command) {
    #[cfg(unix)]
    #[allow(unsafe_code)]
    // SAFETY: pre_exec 仅在 fork 后的子进程执行 async-signal-safe 的 setsid()。
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.as_std_mut().creation_flags(CREATE_NO_WINDOW);
    }
}

/// 终止子进程及其派生的整棵进程树（Unix 发送进程组信号；Windows 使用 `taskkill /PID /T /F`）。
pub async fn kill_process_tree(pid: Option<u32>, child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(p) = pid
        && let Ok(pgid) = i32::try_from(p)
        && pgid > 1
    {
        #[allow(unsafe_code)]
        // SAFETY: pgid > 1 来自 Child::id() 且属于 isolate_command 建立的独立进程组。
        unsafe {
            let _ = libc::kill(-pgid, libc::SIGTERM);
        }
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        #[allow(unsafe_code)]
        // SAFETY: pgid > 1 来自 Child::id() 且属于 isolate_command 建立的独立进程组。
        unsafe {
            let _ = libc::kill(-pgid, libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    if let Some(p) = pid {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut killer = Command::new("taskkill");
        killer
            .args(["/PID", &p.to_string(), "/T", "/F"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        killer.as_std_mut().creation_flags(CREATE_NO_WINDOW);
        let _ = killer.status().await;
    }
    let _ = child.kill().await;
}

/// 将命令输出字节解码为 UTF-8 字符串；Windows 上遇到非 UTF-8 输出时自动回退系统 ACP 代码页（如 GBK）。
///
/// 参数:
/// - `bytes`: 原始输出字节切片
///
/// 返回:
/// - 解码后的字符串
pub fn decode_shell_output(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    #[cfg(windows)]
    {
        if let Some(decoded) = decode_windows_acp(bytes) {
            return decoded;
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// 跨读取块保持多字节 UTF-8 字符边界的流式输出解码器，避免 4KB 切片截断中文产生乱码。
#[derive(Default)]
pub struct StreamOutputDecoder {
    pending: Vec<u8>,
}

impl StreamOutputDecoder {
    /// 推入一块原始管道字节，返回所有已完整的字符文本，未完整尾部留在内部缓冲。
    pub fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        match std::str::from_utf8(&self.pending) {
            Ok(text) => {
                let out = text.to_owned();
                self.pending.clear();
                out
            }
            Err(err) if err.error_len().is_none() => {
                let valid = err.valid_up_to();
                let out = decode_shell_output(&self.pending[..valid]);
                self.pending.drain(..valid);
                out
            }
            Err(_) => {
                let out = decode_shell_output(&self.pending);
                self.pending.clear();
                out
            }
        }
    }

    /// 冲刷流末尾尚未组成完整字符的残余字节。
    pub fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            String::new()
        } else {
            let out = decode_shell_output(&self.pending);
            self.pending.clear();
            out
        }
    }
}

#[cfg(windows)]
fn decode_windows_acp(bytes: &[u8]) -> Option<String> {
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
    if bytes.is_empty() {
        return Some(String::new());
    }
    let len = i32::try_from(bytes.len()).ok()?;
    #[allow(unsafe_code)]
    // SAFETY: bytes 指针与 len 在当前作用域完全有效，目标缓冲传入 null 仅查询长度。
    let needed =
        unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    #[allow(unsafe_code)]
    // SAFETY: wide 已精确按 needed 分配，写入长度严格小于等于容量。
    let written =
        unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), needed) };
    if written <= 0 {
        return None;
    }
    wide.truncate(written as usize);
    Some(String::from_utf16_lossy(&wide))
}

fn non_empty_env(name: &str) -> Option<OsString> {
    std::env::var_os(name).filter(|v| !v.is_empty())
}

#[cfg(windows)]
fn executable_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn program_name(program: &OsStr) -> String {
    program
        .to_string_lossy()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_flavor_classifies_powershell_cmd_posix_and_unknown() {
        for ps in [
            "pwsh",
            "pwsh.exe",
            "powershell",
            "powershell.exe",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
        ] {
            assert_eq!(shell_flavor(OsStr::new(ps)), ShellFlavor::PowerShell);
        }
        assert_eq!(
            shell_flavor(OsStr::new(r"C:\Windows\System32\cmd.exe")),
            ShellFlavor::Cmd
        );
        assert_eq!(shell_flavor(OsStr::new("/bin/bash")), ShellFlavor::Posix);
        assert_eq!(shell_flavor(OsStr::new("zsh.exe")), ShellFlavor::Posix);
        assert_eq!(shell_flavor(OsStr::new("nu.exe")), ShellFlavor::Unknown);
        assert!(ShellFlavor::Unknown.uses_powershell_syntax());
    }

    #[test]
    fn windows_shell_selection_prefers_env_then_pwsh_then_powershell_then_comspec() {
        assert_eq!(
            select_windows_shell(
                Some(OsStr::new(r"C:\Git\bin\bash.exe")),
                true,
                true,
                Some(OsStr::new("cmd.exe")),
            ),
            OsString::from(r"C:\Git\bin\bash.exe")
        );
        assert_eq!(
            select_windows_shell(None, true, true, Some(OsStr::new("cmd.exe"))),
            OsString::from("pwsh.exe")
        );
        assert_eq!(
            select_windows_shell(None, false, true, Some(OsStr::new("cmd.exe"))),
            OsString::from("powershell.exe")
        );
        assert_eq!(
            select_windows_shell(None, false, false, Some(OsStr::new(r"C:\Windows\cmd.exe"))),
            OsString::from(r"C:\Windows\cmd.exe")
        );
        assert_eq!(
            select_windows_shell(None, false, false, None),
            OsString::from("cmd.exe")
        );
    }

    #[test]
    fn powershell_script_args_encode_utf16le_with_utf8_preamble() {
        let script = r#"Get-ChildItem 'C:\Program Files\工具' | Select-Object -First 3"#;
        let args = script_args(ShellFlavor::PowerShell, script);
        assert_eq!(args[0], OsString::from("-NoLogo"));
        assert_eq!(args[1], OsString::from("-NoProfile"));
        assert_eq!(args[2], OsString::from("-NonInteractive"));
        assert_eq!(args[3], OsString::from("-EncodedCommand"));

        let b64 = args[4].to_string_lossy();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.as_ref())
            .expect("Base64 必须有效");
        assert_eq!(bytes.len() % 2, 0);
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let decoded = String::from_utf16(&units).expect("必须为有效 UTF-16LE");
        assert!(decoded.contains("[Console]::OutputEncoding"));
        assert!(decoded.contains("$OutputEncoding"));
        assert!(decoded.ends_with(script));
    }

    #[test]
    fn cmd_script_args_preserve_quotes_and_set_utf8_codepage() {
        let args = script_args(ShellFlavor::Cmd, r#""C:\Program Files\app.exe" --ver"#);
        assert_eq!(args[0], OsString::from("/S"));
        assert_eq!(args[1], OsString::from("/C"));
        assert_eq!(
            args[2],
            OsString::from(r#"chcp 65001>nul & "C:\Program Files\app.exe" --ver"#)
        );
    }

    #[test]
    fn stream_output_decoder_preserves_multibyte_utf8_across_chunk_boundaries() {
        let raw = "中文路径与输出测试".as_bytes();
        let mut decoder = StreamOutputDecoder::default();
        let mut out = String::new();
        for chunk in raw.chunks(2) {
            out.push_str(&decoder.push(chunk));
        }
        out.push_str(&decoder.finish());
        assert_eq!(out, "中文路径与输出测试");
    }
}
