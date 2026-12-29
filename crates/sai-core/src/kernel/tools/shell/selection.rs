//! 【Shell】【程序选择】两种用途分别读取覆盖项，缺省时共用平台的默认选择规则。

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{ShellFlavor, program_name, shell_flavor};

/// 【Shell】【用户配置】程序名或完整路径，空值表示自动选择。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal: Option<String>,
}

/// 【Shell】【启动配置】交互参数只用于终端，命令工具按实际解释器另行组装脚本参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellSpec {
    pub program: OsString,
    pub args: Vec<OsString>,
}

impl ShellConfig {
    /// 【Shell】【命令选择】返回内置工具使用的程序和配置参数。
    pub fn agent_shell(&self) -> ShellSpec {
        ShellSpec::resolve(self.agent.as_deref())
    }

    /// 【Shell】【终端选择】返回新建 Ctrl+/ 进程使用的程序和配置参数。
    pub fn terminal_shell(&self) -> ShellSpec {
        ShellSpec::resolve(self.terminal.as_deref())
    }
}

impl ShellSpec {
    /// 【Shell】【构造程序】将 program 转为无附加参数的启动配置。
    pub fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
        }
    }

    /// 【Shell】【解析配置】优先解析显式程序 configured，路径中的空格属于文件名。
    pub fn resolve(configured: Option<&str>) -> Self {
        let Some(value) = configured.map(str::trim).filter(|v| !v.is_empty()) else {
            return platform_default();
        };
        let value = value
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(value);
        #[cfg(windows)]
        {
            super::windows::custom(value)
        }
        #[cfg(unix)]
        {
            if let Some(rest) = value.strip_prefix("~/")
                && let Some(home) = std::env::var_os("HOME")
            {
                return Self::new(PathBuf::from(home).join(rest));
            }
            // 【Shell】【固定路径】先按宿主 PATH 定位，避免子进程切换工作区或覆盖 PATH 后执行同名程序
            Self::new(unix_program(OsStr::new(value)).unwrap_or_else(|| value.into()))
        }
    }

    /// 【Shell】【检查程序】返回可执行文件是否存在，供保存配置前校验。
    pub fn available(&self) -> bool {
        #[cfg(windows)]
        {
            !super::windows::git_launcher(&self.program)
                && super::windows::executable(&self.program).is_some()
        }
        #[cfg(unix)]
        {
            unix_program(&self.program).is_some()
        }
    }

    /// 【Shell】【脚本语法】返回程序实际使用的命令行风格。
    pub fn flavor(&self) -> ShellFlavor {
        shell_flavor(&self.program)
    }

    /// 【Shell】【环境标签】仅向模型提供程序名，不透露本地安装目录或配置参数。
    pub fn label(&self) -> String {
        let name = program_name(&self.program);
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        let name: String = name
            .chars()
            .filter(|c| c.is_alphanumeric() || "-_.+".contains(*c))
            .take(64)
            .collect();
        if name.is_empty() {
            "shell".into()
        } else {
            name
        }
    }
}

/// 【Shell】【搜索路径】按 PATH 顺序在绝对目录下定位 name，返回符合 valid 的首个文件。
pub(super) fn in_path(name: &OsStr, valid: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|p| p.is_absolute())
        .map(|dir| dir.join(name))
        .find(|p| valid(p))
}

/// 【Shell】【Windows 默认程序】优先采用 Windows Terminal 配置，缺失时按版本回退。
#[cfg(windows)]
fn platform_default() -> ShellSpec {
    let local = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    super::windows::default_shell(local.as_deref())
}

/// 【Shell】【可执行权限】检查 program 指向的文件或 PATH 内的同名程序，返回可执行文件的绝对路径。
#[cfg(unix)]
fn unix_program(program: &OsStr) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let valid = |path: &Path| {
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    let path = Path::new(program);
    if path.is_absolute() {
        return valid(path).then(|| path.to_owned());
    }
    if path.file_name() != Some(program) {
        return None;
    }
    in_path(program, valid)
}

/// 【Shell】【登录程序】读取当前用户账户记录，返回登录 Shell 路径。
#[cfg(unix)]
fn login_shell() -> Option<OsString> {
    use std::ffi::CStr;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;
    let mut entry = MaybeUninit::<libc::passwd>::uninit();
    let mut result = std::ptr::null_mut();
    let mut buf = vec![0u8; 16384];
    // SAFETY: getpwuid_r 使用独立缓冲区，仅在成功且指针有效时复制其中的字符串
    unsafe {
        if libc::getpwuid_r(
            libc::getuid(),
            entry.as_mut_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut result,
        ) != 0
            || result.is_null()
            || (*result).pw_shell.is_null()
        {
            return None;
        }
        Some(OsStr::from_bytes(CStr::from_ptr((*result).pw_shell).to_bytes()).to_owned())
    }
}

/// 【Shell】【Unix 默认程序】依次检查当前 SHELL、账户登录程序和系统备用程序，返回启动配置。
#[cfg(unix)]
fn platform_default() -> ShellSpec {
    unix_default(std::env::var_os("SHELL"), login_shell)
}

/// 【Shell】【用户程序】按顺序检查 current 和账户查询 login，跳过已卸载的程序并返回可用解释器。
#[cfg(unix)]
fn unix_default(current: Option<OsString>, login: impl FnOnce() -> Option<OsString>) -> ShellSpec {
    let program = current
        .as_deref()
        .and_then(unix_program)
        .or_else(|| login().as_deref().and_then(unix_program))
        .or_else(|| unix_program(OsStr::new("/bin/bash")))
        .unwrap_or_else(|| "/bin/sh".into());
    ShellSpec::new(program)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// 【Shell】【用户默认值】当前程序可用时不查账户，变量为空或失效时使用账户登录程序。
    #[test]
    fn unix_shell_follows_user_and_skips_missing_executables() {
        let program = unix_default(Some("/bin/sh".into()), || panic!("无需查询账户"));
        assert_eq!(program.program, "/bin/sh");
        for value in [None, Some("".into()), Some("/no-such-shell".into())] {
            assert_eq!(unix_default(value, || Some("/bin/sh".into())), program);
        }
        let config = ShellConfig::default();
        assert_eq!(config.agent_shell(), config.terminal_shell());
        let custom = ShellConfig {
            agent: Some("/bin/sh".into()),
            terminal: None,
        };
        assert_eq!(custom.agent_shell(), program);
        assert_eq!(custom.terminal_shell(), config.terminal_shell());
    }
}
