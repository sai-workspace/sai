//! 【Shell】【Windows 程序定位】解析真实解释器，避免将 Git Bash 图形启动器作为命令工具。

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use super::selection::in_path;
use super::{ShellSpec, program_name, terminal};

/// 【Shell】【安装目录】把非空环境变量 key 转为目录路径。
fn directory(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// 【Shell】【定位解释器】按完整路径、PATH 和标准安装位置查找 program，返回可执行文件路径。
pub(super) fn executable(program: &OsStr) -> Option<PathBuf> {
    let mut path = PathBuf::from(program);
    if path.extension().is_none() {
        path.set_extension("exe");
    }
    if path.is_absolute() {
        return path.is_file().then_some(path);
    }
    if path.components().count() != 1 {
        return None;
    }
    if let Some(found) = in_path(path.as_os_str(), Path::is_file) {
        return Some(found);
    }
    let installed = match program_name(path.as_os_str()).as_str() {
        "pwsh.exe" => directory("ProgramFiles")?.join("PowerShell/7/pwsh.exe"),
        "powershell.exe" => {
            directory("SystemRoot")?.join("System32/WindowsPowerShell/v1.0/powershell.exe")
        }
        "cmd.exe" | "wsl.exe" => directory("SystemRoot")?.join("System32").join(path),
        _ => return None,
    };
    installed.is_file().then_some(installed)
}

/// 【Shell】【Git Bash】从安装根目录 root 定位命令行解释器，跳过会打开新窗口的启动器。
fn git_interpreter(root: &Path) -> Option<PathBuf> {
    ["bin/bash.exe", "usr/bin/bash.exe"]
        .into_iter()
        .map(|name| root.join(name))
        .find(|p| p.is_file())
}

/// 【Shell】【Git Bash】将 launcher 或 git-bash 别名解析到同一套 Git for Windows 的 bash.exe。
fn git_bash(launcher: &OsStr) -> Option<PathBuf> {
    let launcher = Path::new(launcher);
    if launcher.is_absolute() {
        return git_interpreter(launcher.parent()?);
    }
    if launcher.file_name() != Some(launcher.as_os_str()) {
        return None;
    }
    let from_launcher = in_path(OsStr::new("git-bash.exe"), Path::is_file);
    let from_git = in_path(OsStr::new("git.exe"), Path::is_file);
    [
        from_launcher
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_owned),
        from_git
            .as_deref()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .map(Path::to_owned),
        directory("ProgramFiles").map(|p| p.join("Git")),
        directory("ProgramFiles(x86)").map(|p| p.join("Git")),
        directory("LOCALAPPDATA").map(|p| p.join("Programs/Git")),
    ]
    .into_iter()
    .flatten()
    .find_map(|root| git_interpreter(&root))
}

/// 【Shell】【启动器识别】判断 program 是否为 Git Bash 别名或图形启动器。
pub(super) fn git_launcher(program: &OsStr) -> bool {
    matches!(
        program_name(program).as_str(),
        "git-bash" | "git-bash.exe" | "git bash"
    )
}

/// 【Shell】【解析别名】将配置 spec 的程序转换为实际路径，返回可供命令工具和伪终端使用的配置。
fn resolve(mut spec: ShellSpec) -> Option<ShellSpec> {
    if git_launcher(&spec.program) {
        spec.program = git_bash(&spec.program)?.into_os_string();
        spec.args = vec!["--login".into(), "-i".into()];
    } else {
        spec.program = executable(&spec.program)?.into_os_string();
    }
    Some(spec)
}

/// 【Shell】【手动选择】解析程序名或路径 value，显式配置不存在时保留错误，禁止静默更换语法。
pub(super) fn custom(value: &str) -> ShellSpec {
    let value = terminal::expand(value);
    let program = match value.to_ascii_lowercase().as_str() {
        "pwsh7" => "pwsh.exe",
        "pwsh5" => "powershell.exe",
        _ => &value,
    };
    resolve(ShellSpec::new(program)).unwrap_or_else(|| ShellSpec::new(program))
}

/// 【Shell】【回退顺序】由可用的 profile、解释器查找函数 find 和系统 comspec 返回首选程序。
fn select(
    profile: Option<ShellSpec>,
    find: impl Fn(&OsStr) -> Option<PathBuf>,
    comspec: Option<OsString>,
) -> ShellSpec {
    profile
        .and_then(resolve)
        .or_else(|| {
            ["pwsh.exe", "powershell.exe"]
                .into_iter()
                .find_map(|name| find(OsStr::new(name)))
                .map(ShellSpec::new)
        })
        .unwrap_or_else(|| {
            ShellSpec::new(
                comspec
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| "cmd.exe".into()),
            )
        })
}

/// 【Shell】【自动选择】读取 Windows Terminal 的默认配置，目标不存在时再尝试本机 PowerShell 和系统命令行。
pub(super) fn default_shell(local: Option<&Path>) -> ShellSpec {
    let profile = local.and_then(terminal::read_default);
    let comspec = std::env::var_os("COMSPEC")
        .and_then(|path| executable(&path))
        .map(PathBuf::into_os_string);
    select(profile, executable, comspec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// 【Shell】【原生命令】验证 cmd 的脚本引号、带空格的路径和组合命令可实际执行。
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_cmd_executes_quoted_command_in_workspace() {
        let root = std::env::temp_dir().join(format!("sai cmd {:x}", rand::random::<u64>()));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a b.txt"), "quoted-path-ok").unwrap();
        let out = custom("cmd.exe")
            .command(r#"type "a b.txt" && echo done"#)
            .current_dir(&root)
            .output()
            .await
            .unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("quoted-path-ok") && text.contains("done"),
            "{out:?}"
        );
    }

    /// 【Shell】【优先级】验证终端配置优先，程序不存在时依次选择 7、5、COMSPEC 和 cmd。
    #[test]
    fn terminal_profile_then_powershell_then_system_shell() {
        let comspec = || Some(OsString::from(r"C:\Windows\system32\cmd.exe"));
        let missing = Some(ShellSpec::new("missing-shell-00000.exe"));
        assert_eq!(
            select(missing, |p| Some(p.into()), comspec()).program,
            "pwsh.exe"
        );
        assert_eq!(
            select(
                None,
                |p| (p == "powershell.exe").then(|| p.into()),
                comspec()
            )
            .program,
            "powershell.exe"
        );
        assert_eq!(
            select(None, |_| None, comspec()).program,
            comspec().unwrap()
        );
        assert_eq!(select(None, |_| None, None).program, "cmd.exe");
        assert_eq!(
            select(None, |_| None, Some(OsString::new())).program,
            "cmd.exe"
        );
    }

    /// 【Shell】【Git 解释器】用临时安装目录验证别名和终端配置均指向同一个控制台程序。
    #[test]
    fn terminal_and_explicit_launcher_resolve_to_git_bash() {
        let root = std::env::temp_dir().join(format!("sai-shell-{:x}", rand::random::<u64>()));
        let git = root.join("Program Files/Git");
        let bash = git.join("bin/bash.exe");
        fs::create_dir_all(bash.parent().unwrap()).unwrap();
        fs::write(&bash, "").unwrap();
        let launcher = git.join("git-bash.exe");
        let settings = root.join("Microsoft/Windows Terminal");
        fs::create_dir_all(&settings).unwrap();
        let doc = serde_json::json!({"defaultProfile":"{abc}", "profiles":{"list":[{
            "guid":"{ABC}", "commandline":format!("\"{}\" --cd-to-home",launcher.display())
        }]}});
        fs::write(settings.join("settings.json"), doc.to_string()).unwrap();
        let shell = default_shell(Some(&root));
        assert_eq!(shell, custom(launcher.to_str().unwrap()));
        assert_eq!(shell.program, bash.as_os_str());
        assert_eq!(shell.args, ["--login", "-i"]);
        assert_eq!(shell.invocation("echo ok").args, ["-lc", "echo ok"]);
        assert!(shell.guidance().contains("Git Bash"));

        // 【Shell】【残缺安装】仅剩图形启动器时自动选择继续回退，手动配置不能启动图形窗口
        fs::remove_file(&bash).unwrap();
        fs::write(&launcher, "").unwrap();
        let profile = terminal::read_default(&root);
        assert_eq!(
            select(profile, |p| Some(p.into()), None).program,
            "pwsh.exe"
        );
        let invalid = custom(launcher.to_str().unwrap());
        assert_eq!(invalid.program, launcher.as_os_str());
        assert!(!invalid.available());
        fs::remove_dir_all(root).unwrap();
    }
}
