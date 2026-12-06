//! 【微信接入】【诊断日志与健康快照】提供脱敏、限容轮转的守护进程日志（仅 INFO / ERROR 级别）
//! 以及可供 `agy-tui wechat status` 查询的运行时健康快照。

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::store::write_json_atomic;

const MAX_LOG_BYTES: u64 = 512 * 1024;
const LOG_FILE_NAME: &str = "daemon.log";
const OLD_LOG_FILE_NAME: &str = "daemon.log.old";
const HEALTH_FILE_NAME: &str = "health.json";

/// 守护进程运行时健康快照（持久化到 `health.json` 供状态诊断读取）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonHealth {
    pub pid: u32,
    pub account_id: String,
    pub status: String,
    pub last_ok_at: Option<String>,
    pub last_error: Option<String>,
    pub last_error_at: Option<String>,
    pub consecutive_failures: u32,
    pub poll_timeout_ms: u64,
    pub updated_at: String,
}

impl DaemonHealth {
    /// 构造刚启动时的初始健康快照。
    ///
    /// 参数:
    /// - `account_id`: 当前微信机器人账号 ID
    /// - `poll_timeout_ms`: 初始长轮询超时毫秒数
    ///
    /// 返回:
    /// - 状态为 `"starting"` 的健康快照
    pub fn starting(account_id: String, poll_timeout_ms: u64) -> Self {
        Self {
            pid: std::process::id(),
            account_id,
            status: "starting".to_string(),
            last_ok_at: None,
            last_error: None,
            last_error_at: None,
            consecutive_failures: 0,
            poll_timeout_ms,
            updated_at: chrono::Utc::now().to_rfc3339(),
        }
    }

    /// 标记一次长轮询或会话恢复成功。
    ///
    /// 参数:
    /// - `poll_timeout_ms`: 当前生效的长轮询超时毫秒数
    pub fn mark_running(&mut self, poll_timeout_ms: u64) {
        let now = chrono::Utc::now().to_rfc3339();
        self.status = "running".to_string();
        self.last_ok_at = Some(now.clone());
        self.consecutive_failures = 0;
        self.poll_timeout_ms = poll_timeout_ms;
        self.updated_at = now;
    }

    /// 标记一次错误或降级状态并记录最近错误摘要。
    ///
    /// 参数:
    /// - `status`: 状态标识（如 `"recovering"` / `"session_expired"` / `"error"`）
    /// - `error`: 错误摘要文本
    /// - `consecutive_failures`: 当前连续失败次数
    pub fn mark_failure(&mut self, status: &str, error: String, consecutive_failures: u32) {
        let now = chrono::Utc::now().to_rfc3339();
        self.status = status.to_string();
        self.last_error = Some(truncate_log_text(&error, 400));
        self.last_error_at = Some(now.clone());
        self.consecutive_failures = consecutive_failures;
        self.updated_at = now;
    }
}

/// 返回守护进程诊断日志文件路径。
///
/// 参数:
/// - `state_dir`: 微信状态目录
///
/// 返回:
/// - `<state_dir>/daemon.log`
pub fn daemon_log_path(state_dir: &Path) -> PathBuf {
    state_dir.join(LOG_FILE_NAME)
}

/// 返回守护进程健康快照文件路径。
///
/// 参数:
/// - `state_dir`: 微信状态目录
///
/// 返回:
/// - `<state_dir>/health.json`
pub fn health_path(state_dir: &Path) -> PathBuf {
    state_dir.join(HEALTH_FILE_NAME)
}

/// 【微信接入】【保存健康快照】原子写入守护进程最新运行健康状态。
///
/// 参数:
/// - `state_dir`: 微信状态目录
/// - `health`: 最新健康快照
///
/// 返回:
/// - 写入成功返回 `Ok(())`
pub fn save_daemon_health(state_dir: &Path, health: &DaemonHealth) -> Result<()> {
    std::fs::create_dir_all(state_dir)?;
    write_json_atomic(&health_path(state_dir), health)
}

/// 【微信接入】【读取健康快照】加载最近一次持久化的守护进程健康状态。
///
/// 参数:
/// - `state_dir`: 微信状态目录
///
/// 返回:
/// - 存在且可解析返回 `Ok(Some(DaemonHealth))`，不存在返回 `Ok(None)`
pub fn load_daemon_health(state_dir: &Path) -> Result<Option<DaemonHealth>> {
    let path = health_path(state_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("读取微信健康快照失败：{}", path.display()));
        }
    };
    Ok(serde_json::from_str::<DaemonHealth>(&raw).ok())
}

/// 【微信接入】【记录 INFO 日志】追加一条常规运行事件到限容轮转日志。
///
/// 参数:
/// - `state_dir`: 微信状态目录
/// - `action`: 具体动作标签（用于拼装双重方括号前缀）
/// - `message`: 日志正文
pub fn log_info(state_dir: &Path, action: &str, message: &str) {
    append_log(state_dir, "INFO", action, message, MAX_LOG_BYTES);
}

/// 【微信接入】【记录 ERROR 日志】追加一条异常或断链诊断事件到限容轮转日志。
///
/// 参数:
/// - `state_dir`: 微信状态目录
/// - `action`: 具体动作标签（用于拼装双重方括号前缀）
/// - `message`: 异常正文
pub fn log_error(state_dir: &Path, action: &str, message: &str) {
    append_log(state_dir, "ERROR", action, message, MAX_LOG_BYTES);
}

fn append_log(state_dir: &Path, level: &str, action: &str, message: &str, max_bytes: u64) {
    if std::fs::create_dir_all(state_dir).is_err() {
        return;
    }
    let path = daemon_log_path(state_dir);
    // 1. 超过单文件体积上限时轮转覆盖旧备份，避免后台日志无限增长
    if let Ok(meta) = std::fs::metadata(&path)
        && meta.len() >= max_bytes
    {
        let backup = state_dir.join(OLD_LOG_FILE_NAME);
        let _ = std::fs::remove_file(&backup);
        let _ = std::fs::rename(&path, &backup);
    }
    // 2. 以追加模式写入单行脱敏日志（禁止输出换行破坏逐行检索）
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    let clean = truncate_log_text(message, 800);
    let _ = writeln!(file, "[{ts}] [{level}] 【微信接入】【{action}】{clean}");
}

fn truncate_log_text(input: &str, max_chars: usize) -> String {
    let single_line = input.replace(['\r', '\n'], " ");
    let trimmed = single_line.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_health_snapshot_and_rotates_oversized_log() {
        let dir = std::env::temp_dir().join(format!(
            "agy_tui_wechat_diag_{}_{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let mut health = DaemonHealth::starting("bot@im.bot".into(), 40_000);
        health.mark_running(45_000);
        save_daemon_health(&dir, &health).unwrap();
        let loaded = load_daemon_health(&dir).unwrap().unwrap();
        assert_eq!(loaded.status, "running");
        assert_eq!(loaded.poll_timeout_ms, 45_000);

        append_log(&dir, "INFO", "测试", "line-one", 64);
        append_log(&dir, "ERROR", "测试", "line-two-after-rotation", 64);
        assert!(dir.join(OLD_LOG_FILE_NAME).exists());
        let current = std::fs::read_to_string(daemon_log_path(&dir)).unwrap();
        assert!(current.contains("[ERROR] 【微信接入】【测试】line-two-after-rotation"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
