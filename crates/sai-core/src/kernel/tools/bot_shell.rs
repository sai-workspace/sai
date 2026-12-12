//! 【个人助手】【命令隔离】仅对参数可解析的本地查询和构建使用隔离工作副本，其他命令交给审批。

use serde_json::Value;
use std::path::{Path, PathBuf};
use tokio::process::Command;

/// 【个人助手】【识别命令】接收 Bash 参数，返回可直接执行的程序和参数，拒绝 Shell 组合与重定向。
fn words(args: &Value) -> Option<Vec<&str>> {
    let command = args["command"].as_str()?;
    if args["is_daemon"].as_bool() == Some(true)
        || !command
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" _-.,/:=+".contains(&b))
    {
        return None;
    }
    let parts: Vec<_> = command.split_ascii_whitespace().collect();
    if parts
        .iter()
        .any(|s| s.starts_with('/') || s.contains("..") || s.contains(":/") || s.contains("=/"))
    {
        return None;
    }
    match parts.as_slice() {
        ["pwd"]
        | ["ls" | "cat" | "head" | "tail" | "wc" | "rg" | "grep", ..]
        | [
            "git",
            "diff" | "status" | "log" | "show" | "ls-files" | "rev-parse",
            ..,
        ]
        | ["cargo", "build" | "check" | "test" | "clippy", ..]
        | ["go", "test" | "build" | "vet", ..]
        | ["python" | "python3", "-m", "pytest" | "unittest", ..]
        | ["pytest" | "make", ..]
        | [
            "npm" | "pnpm" | "yarn",
            "test" | "build" | "typecheck" | "lint",
            ..,
        ]
        | [
            "npm" | "pnpm" | "yarn",
            "run",
            "test" | "build" | "typecheck" | "lint",
            ..,
        ]
        | ["node", "--test", ..] => Some(parts),
        _ => None,
    }
}

/// 【个人助手】【识别隔离环境】接收工具参数及工作目录，返回能否使用固定系统程序和隔离副本。
pub(crate) fn eligible(args: &Value, cwd: &Path) -> bool {
    use_isolation(args) && workspace(cwd).is_some()
}

/// 【个人助手】【隔离选择】接收参数，返回当前进程的固定隔离选择，避免运行期间环境变化回退到宿主。
pub(crate) fn use_isolation(args: &Value) -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| cfg!(target_os = "linux") && Path::new("/usr/bin/bwrap").is_file())
        && words(args).is_some()
}

/// 【个人助手】【工作目录】接收工作目录，返回规范目录，避免把系统目录、用户主目录或整个磁盘当作项目。
fn workspace(cwd: &Path) -> Option<PathBuf> {
    let root = cwd.canonicalize().ok()?;
    if !root.is_dir()
        || root.parent()?.parent().is_none()
        || ["/usr", "/etc", "/dev", "/proc", "/sys", "/boot", "/run"]
            .iter()
            .any(|p| root.starts_with(p))
        || std::env::var_os("HOME")
            .and_then(|home| PathBuf::from(home).canonicalize().ok())
            .is_some_and(|home| home.starts_with(&root))
    {
        return None;
    }
    Some(root)
}

/// 【个人助手】【启动隔离】接收已分类的参数和工作区，返回命令。挂载或隔离失败时绝不改在宿主机重试。
pub(super) fn isolated(args: &Value, cwd: &Path) -> Option<Command> {
    let parts = words(args)?;
    let root = workspace(cwd)?;
    let mut cmd = Command::new("/usr/bin/bwrap");
    // 1. 将系统工具只读挂载，隔离网络、进程和环境变量，构建产生的文件只写入临时层
    cmd.env_clear().args([
        "--die-with-parent",
        "--unshare-all",
        "--clearenv",
        "--ro-bind",
        "/usr",
        "/usr",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
        "--dir",
        "/home/bot",
        "--setenv",
        "HOME",
        "/home/bot",
        "--setenv",
        "PATH",
        "/usr/bin:/bin",
        "--setenv",
        "LANG",
        "C.UTF-8",
        "--setenv",
        "CARGO_NET_OFFLINE",
        "true",
    ]);
    for path in ["/bin", "/lib", "/lib64", "/etc/ld.so.cache"] {
        if Path::new(path).exists() {
            cmd.args(["--ro-bind", path, path]);
        }
    }
    // 2. 只读复用 Rust 工具链和依赖缓存，不投影宿主环境或账户配置
    if parts[0] == "cargo"
        && let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
    {
        for sub in [
            ".rustup/toolchains",
            ".rustup/settings.toml",
            ".cargo/registry",
            ".cargo/git",
        ] {
            let path = home.join(sub);
            if path.exists() {
                cmd.arg("--ro-bind")
                    .arg(path)
                    .arg(Path::new("/home/bot").join(sub));
            }
        }
    }
    cmd.arg("--overlay-src")
        .arg(&root)
        .arg("--tmp-overlay")
        .arg(&root);
    // 3. 隐藏项目根目录下的私密文件和个人配置目录
    for name in [
        ".env",
        ".env.local",
        ".npmrc",
        ".netrc",
        ".ssh",
        ".aws",
        ".gnupg",
        ".sai",
        "sai-agent",
        ".config",
        "secrets.vault.json",
    ] {
        let path = root.join(name);
        if path.is_symlink() {
            continue;
        }
        if path.is_dir() {
            cmd.arg("--tmpfs").arg(path);
        } else if path.is_file() {
            cmd.args(["--ro-bind", "/dev/null"]).arg(path);
        }
    }
    cmd.arg("--chdir")
        .arg(&root)
        .arg("--")
        .arg(Path::new("/usr/bin").join(parts[0]))
        .args(&parts[1..]);
    super::shell::isolate_command(&mut cmd);
    Some(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 【个人助手】【命令分类】无参数，验证单条本地操作和需额外授权的命令边界。
    #[test]
    fn accepts_only_local_commands() {
        for value in [
            "git status --short",
            "cargo test --offline",
            "pnpm run build",
            "ls -la src",
        ] {
            assert!(words(&json!({"command":value})).is_some());
        }
        for value in [
            "git push",
            "ls; pwd",
            "cat ../note",
            "ls /tmp",
            "cargo test && echo ok",
            "ls >file",
            "pwd\nls",
            "make install && true",
        ] {
            assert!(words(&json!({"command":value})).is_none());
        }
    }

    /// 【个人助手】【隔离验证】无参数，在临时项目执行本地测试，验证构建文件和环境均与宿主隔离。
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn builds_are_disposable() {
        let dir = std::env::temp_dir().join(format!("sai-isolated-{:x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let args = json!({"command":"make test"});
        if eligible(&args, &dir) {
            std::fs::write(
                dir.join("Makefile"),
                "test:\n\t@echo hello > result\n\t@cat result\n\t@echo $$HOME\n",
            )
            .unwrap();
            let out = isolated(&args, &dir).unwrap().output().await.unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n/home/bot\n");
            assert!(!dir.join("result").exists());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
