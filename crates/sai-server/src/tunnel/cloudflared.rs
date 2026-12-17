//! 【远程网关】【cloudflared 进程与二进制定位】支持探测系统 `PATH`、自定义路径与
//! `~/.cache/sai-agent/bin/cloudflared` 缓存，并按需自动下载官方发布版；封装 Quick Tunnel 与固定命名隧道启动逻辑。

use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

/// 解析当前环境可用的 `cloudflared` 可执行文件路径。
/// 查找顺序：显式指定路径 -> `SAI_CLOUDFLARED_PATH` -> `PATH` -> `~/.cache/sai-agent/bin/cloudflared`。
///
/// 参数:
/// - `explicit`: 可选的用户显式配置路径
///
/// 返回:
/// - 找到可执行文件时返回 `Some(PathBuf)`
pub fn locate_cloudflared(explicit: Option<&Path>) -> Option<PathBuf> {
    // 1. 显式传入路径优先
    if let Some(p) = explicit
        && p.is_file()
    {
        return Some(p.to_path_buf());
    }
    // 2. 环境变量覆盖
    if let Ok(env_path) = std::env::var("SAI_CLOUDFLARED_PATH") {
        let p = PathBuf::from(env_path.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    // 3. 系统 PATH
    let bin_name = cloudflared_binary_name();
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    // 4. SAI 缓存目录
    let cached = sai_core::paths::remote_bin_cache_dir().join(bin_name);
    if cached.is_file() {
        return Some(cached);
    }
    None
}

/// 返回当前平台的 `cloudflared` 可执行文件名。
pub const fn cloudflared_binary_name() -> &'static str {
    if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    }
}

/// 返回当前平台对应的官方 GitHub Release 直链（Linux / Windows 单文件，macOS 需通过 Homebrew 安装或手动指定）。
pub fn official_download_url() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some(
            "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-amd64",
        ),
        ("linux", "aarch64") => Some(
            "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-arm64",
        ),
        ("windows", "x86_64") => Some(
            "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-amd64.exe",
        ),
        ("windows", "aarch64") => Some(
            "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-arm64.exe",
        ),
        _ => None,
    }
}

/// 若本地未安装 `cloudflared`，尝试将其自动下载到 `~/.cache/sai-agent/bin/`（原子写入并赋可执行权限）。
///
/// 参数:
/// - `explicit`: 可选显式路径
/// - `allow_auto_download`: 是否允许在线自动下载
///
/// 返回:
/// - 可用的 `cloudflared` 路径
pub async fn ensure_cloudflared(
    explicit: Option<&Path>,
    allow_auto_download: bool,
) -> Result<PathBuf> {
    if let Some(found) = locate_cloudflared(explicit) {
        return Ok(found);
    }
    if !allow_auto_download {
        anyhow::bail!("未找到 cloudflared，请安装后加入 PATH 或通过 --cloudflared 指定路径");
    }
    let Some(url) = official_download_url() else {
        anyhow::bail!(
            "当前平台暂不支持自动下载 cloudflared，请手动安装（如 brew install cloudflared）"
        );
    };

    // 1. 准备缓存目录与临时目标文件
    let cache_dir = sai_core::paths::remote_bin_cache_dir();
    tokio::fs::create_dir_all(&cache_dir)
        .await
        .with_context(|| format!("创建 cloudflared 缓存目录失败: {}", cache_dir.display()))?;
    let target = cache_dir.join(cloudflared_binary_name());
    let tmp = cache_dir.join(format!("{}.downloading", cloudflared_binary_name()));

    // 2. 流式下载二进制文件
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .context("初始化下载客户端失败")?;
    let resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("下载 cloudflared 失败: {url}"))?;
    if !resp.status().is_success() {
        anyhow::bail!("下载 cloudflared 返回异常状态码: {}", resp.status());
    }
    let bytes = resp.bytes().await.context("读取 cloudflared 安装包失败")?;
    if bytes.len() < 1024 * 1024 {
        anyhow::bail!("下载到的 cloudflared 文件体积异常偏小，已中止安装");
    }
    tokio::fs::write(&tmp, &bytes)
        .await
        .with_context(|| format!("写入临时 cloudflared 失败: {}", tmp.display()))?;
    mark_executable(&tmp)?;
    tokio::fs::rename(&tmp, &target)
        .await
        .with_context(|| format!("替换 cloudflared 二进制失败: {}", target.display()))?;
    Ok(target)
}

#[cfg(unix)]
fn mark_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("设置可执行权限失败: {}", path.display()))
}

#[cfg(not(unix))]
fn mark_executable(_path: &Path) -> Result<()> {
    Ok(())
}

/// 从 `cloudflared` 标准错误日志行中提取 Quick Tunnel 的 `https://<sub >.trycloudflare.com` Origin。
///
/// 参数:
/// - `line`: `cloudflared` 输出的单行日志
///
/// 返回:
/// - 命中合法临时域名时返回规范化 `https://...` Origin
pub fn extract_quick_tunnel_origin(line: &str) -> Option<String> {
    let idx = line.find("https://")?;
    let rest = &line[idx..];
    let candidate: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '/' | '.' | '-'))
        .collect();
    let trimmed = candidate.trim_end_matches('/');
    let host = trimmed.strip_prefix("https://")?;
    if host.ends_with(".trycloudflare.com")
        && host.len() > ".trycloudflare.com".len()
        && !host.contains('/')
    {
        Some(format!("https://{host}"))
    } else {
        None
    }
}

/// 启动 `cloudflared` 子进程（Quick Tunnel 或固定命名 Tunnel Token），并异步回传日志行。
///
/// 参数:
/// - `binary`: `cloudflared` 可执行路径
/// - `local_url`: 本机回环网关地址（如 `http://127.0.0.1:41234`）
/// - `named_token`: 若为 `Some`，以固定命名隧道模式运行；否则启动免账号 Quick Tunnel
/// - `log_tx`: 异步日志行发送端（用于解析 Quick Tunnel URL 或收集故障诊断）
///
/// 返回:
/// - 已启动的子进程句柄
pub fn spawn_cloudflared(
    binary: &Path,
    local_url: &str,
    named_token: Option<&str>,
    log_tx: mpsc::UnboundedSender<String>,
) -> Result<Child> {
    let mut cmd = Command::new(binary);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    if let Some(token) = named_token {
        cmd.args([
            "tunnel",
            "--no-autoupdate",
            "run",
            "--url",
            local_url,
            "--token",
            token.trim(),
        ]);
    } else {
        cmd.args([
            "tunnel",
            "--no-autoupdate",
            "--protocol",
            "http2",
            "--url",
            local_url,
        ]);
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("启动 cloudflared 子进程失败: {}", binary.display()))?;

    if let Some(stdout) = child.stdout.take() {
        let tx = log_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = tx.send(line);
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = log_tx.send(line);
            }
        });
    }

    Ok(child)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_quick_tunnel_origin_from_cloudflared_banner() {
        let sample = "2026-12-07T11:30:00Z INF |  https://quiet-river-42.trycloudflare.com  |";
        assert_eq!(
            extract_quick_tunnel_origin(sample).as_deref(),
            Some("https://quiet-river-42.trycloudflare.com")
        );
        assert!(extract_quick_tunnel_origin("https://example.com/foo").is_none());
    }
}
