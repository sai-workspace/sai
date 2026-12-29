//! 【内置内核】【跨平台 Shell 适配】按实际解释器构建非交互命令，处理进程隔离和输出解码。

mod guidance;
mod selection;
#[cfg(any(windows, test))]
mod terminal;
#[cfg(any(windows, test))]
mod windows;

pub use selection::{ShellConfig, ShellSpec};

use std::ffi::{OsStr, OsString};

use base64::Engine;
use tokio::process::Command;

/// 【Shell】【命令语法】决定非交互参数和面向模型的命令说明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellFlavor {
    Cmd,
    PowerShell,
    Posix,
    Fish,
    Wsl,
    Unknown,
}

/// 【Shell】【启动参数】包含实际程序、非交互参数和命令语法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInvocation {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub flavor: ShellFlavor,
}

/// 【Shell】【识别语法】从 program 的文件名判断语法，兼容两种路径分隔符。
pub fn shell_flavor(program: &OsStr) -> ShellFlavor {
    let name = program_name(program);
    match name.strip_suffix(".exe").unwrap_or(&name) {
        "cmd" => ShellFlavor::Cmd,
        "pwsh" | "powershell" => ShellFlavor::PowerShell,
        "sh" | "bash" | "zsh" | "ksh" | "dash" | "ash" | "git-bash" => ShellFlavor::Posix,
        "fish" => ShellFlavor::Fish,
        "wsl" => ShellFlavor::Wsl,
        _ => ShellFlavor::Unknown,
    }
}

impl ShellSpec {
    /// 【Shell】【脚本调用】根据当前程序和 script 返回独立的命令参数，不执行终端配置中的启动脚本。
    pub fn invocation(&self, script: &str) -> ShellInvocation {
        let flavor = self.flavor();
        let mut args = Vec::new();
        // 1. 【Shell】【WSL 发行版】仅继承发行版和用户，避免启动交互命令或切换工作目录
        if flavor == ShellFlavor::Wsl {
            let mut iter = self.args.iter();
            while let Some(arg) = iter.next() {
                if matches!(
                    arg.to_str(),
                    Some("-d" | "--distribution" | "-u" | "--user")
                ) && let Some(value) = iter.next()
                {
                    args.extend([arg.clone(), value.clone()]);
                } else {
                    break;
                }
            }
        }
        // 2. 【Shell】【执行参数】按解释器语法封装整段脚本，避免二次分词
        args.extend(script_args(flavor, script));
        ShellInvocation {
            program: self.program.clone(),
            args,
            flavor,
        }
    }

    /// 【Shell】【创建进程】将 script 构造为隔离的异步命令，返回未启动的进程。
    pub fn command(&self, script: &str) -> Command {
        let inv = self.invocation(script);
        let mut cmd = Command::new(&inv.program);
        #[cfg(windows)]
        if inv.flavor == ShellFlavor::Cmd {
            // 【Shell】【原始引号】cmd /S /C 自行解析外层引号，避免 C 运行库转义破坏嵌套双引号
            use std::os::windows::process::CommandExt;
            cmd.args(&inv.args[..2])
                .as_std_mut()
                .raw_arg(format!("\"{}\"", inv.args[2].to_string_lossy()));
        } else {
            cmd.args(inv.args);
        }
        #[cfg(not(windows))]
        cmd.args(inv.args);
        isolate_command(&mut cmd);
        cmd
    }
}

/// 【Shell】【默认调用】为不带会话配置的调用方构造执行 script 的参数。
pub fn command_invocation(script: &str) -> ShellInvocation {
    ShellSpec::resolve(None).invocation(script)
}

/// 【Shell】【默认进程】为不带会话配置的调用方构造执行 script 的异步命令。
pub fn build_shell_command(script: &str) -> Command {
    ShellSpec::resolve(None).command(script)
}

/// 【Shell】【执行参数】根据 flavor 和脚本 script 返回非交互参数，未知解释器使用通用的 -c。
pub fn script_args(flavor: ShellFlavor, script: &str) -> Vec<OsString> {
    match flavor {
        ShellFlavor::Cmd => vec![
            "/S".into(),
            "/C".into(),
            format!("chcp 65001>nul & {script}").into(),
        ],
        ShellFlavor::Posix => vec!["-lc".into(), script.into()],
        ShellFlavor::Fish | ShellFlavor::Unknown => vec!["-c".into(), script.into()],
        ShellFlavor::Wsl => vec!["--exec".into(), "sh".into(), "-lc".into(), script.into()],
        ShellFlavor::PowerShell => vec![
            "-NoLogo".into(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-EncodedCommand".into(),
            powershell_encoded_command(script),
        ],
    }
}

/// 构造 PowerShell `-EncodedCommand` 所需的 UTF-16LE Base64 参数，并注入 UTF-8 输出前导。
///
/// 参数:
/// - `script`: 原始 PowerShell 脚本文本
///
/// 返回:
/// - Base64 编码后的命令字符串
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
