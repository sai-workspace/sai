//! 【用量统计】【历史读取】逐行投影请求元数据，忽略正文、图片、工具输出和回合累计值。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::Path;

use chrono::{DateTime, Local, Utc};
use serde::Deserialize;

use super::{Aggregate, Totals, UsageStats};
use crate::kernel::ai::LlmUsage;
use crate::kernel::session::SessionHeader;

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    timestamp: String,
    #[serde(default)]
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    role: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    usage: Option<LlmUsage>,
    #[serde(default)]
    timestamp: i64,
}

#[derive(Default)]
struct Scan {
    data: Aggregate,
    seen: HashSet<(String, DateTime<Utc>)>,
}

impl Scan {
    /// 【用量统计】【解析请求】投影单条 line，返回解析状态。仅普通助手消息参与统计。
    fn ingest(&mut self, line: &[u8]) -> Result<(), ()> {
        let entry: Entry = serde_json::from_slice(line).map_err(|_| ())?;
        if entry.kind != "message" {
            return Ok(());
        }
        let message = entry.message.ok_or(())?;
        if message.role != "assistant" {
            return Ok(());
        }
        let Some(value) = message.usage.and_then(Totals::request) else {
            return Ok(());
        };
        let at = entry
            .timestamp
            .parse::<DateTime<Utc>>()
            .ok()
            .or_else(|| {
                (message.timestamp > 0)
                    .then(|| DateTime::from_timestamp_millis(message.timestamp))
                    .flatten()
            })
            .ok_or(())?;
        if entry.id.is_empty() {
            return Err(());
        }
        // 1. 分叉会复制同一节点的原始编号和时间，兄弟分支后续独立请求仍各自保留
        if self.seen.insert((entry.id, at)) {
            self.data.record(
                at.with_timezone(&Local),
                label(&message.provider),
                label(&message.model),
                value,
            );
        }
        Ok(())
    }

    /// 【用量统计】【会话文件】从 path 校验会话头并逐行读取，返回文件读取状态，损坏行单独跳过。
    fn file(&mut self, path: &Path, cancelled: &impl Fn() -> bool) -> io::Result<()> {
        let mut input = BufReader::new(File::open(path)?);
        let mut buf = Vec::new();
        let mut header = false;
        while !cancelled() {
            buf.clear();
            if input.read_until(b'\n', &mut buf)? == 0 {
                break;
            }
            if buf.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            if !header {
                let valid = serde_json::from_slice::<SessionHeader>(&buf)
                    .is_ok_and(|h| h.record_type == "session" && !h.id.is_empty());
                if !valid {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                header = true;
            } else if self.ingest(&buf).is_err() {
                self.data.skipped += 1;
            }
        }
        Ok(())
    }

    /// 【用量统计】【枚举会话】读取 root 下会话分桶，cancelled 为真时提前停止，无目录视为首次使用。
    fn directory(&mut self, root: &Path, cancelled: &impl Fn() -> bool) -> io::Result<()> {
        let dirs = match fs::read_dir(root) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        for item in dirs {
            if cancelled() {
                break;
            }
            let Ok(item) = item else {
                self.data.skipped += 1;
                continue;
            };
            if !item.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let Ok(files) = fs::read_dir(item.path()) else {
                self.data.skipped += 1;
                continue;
            };
            for file in files {
                if cancelled() {
                    break;
                }
                let Ok(file) = file else {
                    self.data.skipped += 1;
                    continue;
                };
                let path = file.path();
                if path.extension().is_some_and(|s| s == "jsonl")
                    && file.file_type().is_ok_and(|t| t.is_file())
                    && self.file(&path, cancelled).is_err()
                {
                    self.data.skipped += 1;
                }
            }
        }
        Ok(())
    }
}

/// 【用量统计】【显示名称】清理 raw 中的终端控制字符，返回适合单行展示的模型或供应商名。
fn label(raw: &str) -> String {
    let value: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect();
    if value.is_empty() {
        "—".into()
    } else {
        value
    }
}

/// 【用量统计】【读取历史】从 root 读取全部本地会话，按 cancelled 信号停止，返回本地日期快照或错误。
pub(super) fn scan(root: &Path, cancelled: impl Fn() -> bool) -> io::Result<UsageStats> {
    let mut scan = Scan::default();
    scan.directory(root, &cancelled)?;
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(scan.data.finish(Local::now().date_naive()))
}
