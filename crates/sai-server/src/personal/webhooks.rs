//! 【Personal Agent】【HMAC-SHA256 Webhook 验签与离线事件队列】接收外部系统事件（GitHub / Linear /
//! CI / 自定义告警），强制校验 HMAC-SHA256 签名并在宿主休眠或目标 Bot 停用时原子持久化排队。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::auth::mac::ct_eq;

type HmacSha256 = Hmac<Sha256>;

/// Webhook 签名可接受的最大时钟偏移/重放窗口（5 分钟）。
pub const WEBHOOK_MAX_SKEW_SECS: i64 = 300;

/// 单条持久化排队的入站 Webhook 事件。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedWebhookEvent {
    pub id: String,
    pub bot_id: String,
    pub source: String,
    pub event_type: String,
    pub fingerprint: String,
    pub payload_summary: String,
    pub received_at: DateTime<Utc>,
    #[serde(default)]
    pub delivered: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct WebhookQueueFile {
    #[serde(default)]
    events: Vec<QueuedWebhookEvent>,
}

/// 离线 Webhook 事件持久化队列（支持宿主机休眠恢复后无损回放）。
#[derive(Debug, Clone)]
pub struct WebhookQueueStore {
    path: PathBuf,
}

impl WebhookQueueStore {
    /// 以指定文件路径构造队列存储。
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// 返回底层队列文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 将通过验签的 Webhook 事件原子写入离线队列。
    ///
    /// 参数:
    /// - `event`: 待排队事件
    ///
    /// 返回:
    /// - 写入后的完整事件记录
    pub fn enqueue(&self, event: QueuedWebhookEvent) -> Result<QueuedWebhookEvent> {
        let mut file = self.load()?;
        // 限制队列上限 200 条，自动裁剪最旧已投递条目避免无限膨胀
        if file.events.len() >= 200 {
            if let Some(pos) = file.events.iter().position(|e| e.delivered) {
                file.events.remove(pos);
            } else {
                file.events.remove(0);
            }
        }
        file.events.push(event.clone());
        self.save(&file)?;
        Ok(event)
    }

    /// 取出指定 Bot（或全部 Bot）尚未回放的离线 Webhook 事件，并标记为已投递。
    ///
    /// 参数:
    /// - `bot_filter`: 可选按 `bot_id` 过滤
    ///
    /// 返回:
    /// - 本次提取的未投递事件列表
    pub fn drain_pending(&self, bot_filter: Option<&str>) -> Result<Vec<QueuedWebhookEvent>> {
        let mut file = self.load()?;
        let mut drained = Vec::new();
        for ev in &mut file.events {
            if !ev.delivered && bot_filter.is_none_or(|b| ev.bot_id == b) {
                ev.delivered = true;
                drained.push(ev.clone());
            }
        }
        if !drained.is_empty() {
            self.save(&file)?;
        }
        Ok(drained)
    }

    /// 统计当前未投递的离线事件总数。
    pub fn pending_count(&self, bot_filter: Option<&str>) -> Result<usize> {
        let file = self.load()?;
        Ok(file
            .events
            .iter()
            .filter(|e| !e.delivered && bot_filter.is_none_or(|b| e.bot_id == b))
            .count())
    }

    fn load(&self) -> Result<WebhookQueueFile> {
        if !self.path.exists() {
            return Ok(WebhookQueueFile::default());
        }
        let raw = std::fs::read_to_string(&self.path)
            .with_context(|| format!("读取 Webhook 队列失败: {}", self.path.display()))?;
        serde_json::from_str(&raw).context("解析 Webhook 队列 JSON 失败")
    }

    fn save(&self, file: &WebhookQueueFile) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        let serialized = serde_json::to_string_pretty(file)?;
        std::fs::write(&tmp, serialized)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// 计算 HMAC-SHA256 十六进制签名（兼容 GitHub `sha256=<hex>` 与 `sai` 原生 Webhook 格式）。
///
/// 参数:
/// - `secret`: Webhook 共享密钥（来自 `SecretsBroker`）
/// - `body`: 原始 HTTP 请求体字节
///
/// 返回:
/// - `sha256=<64位小写hex>` 规范化签名头值
pub fn compute_webhook_signature(secret: &str, body: &[u8]) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC-SHA256 接受任意长度密钥");
    mac.update(body);
    let tag = mac.finalize().into_bytes();
    format!("sha256={}", hex::encode(tag))
}

/// 常量时间校验入站 Webhook 的 HMAC-SHA256 签名与可选时间戳防重放窗口。
///
/// 参数:
/// - `secret`: Bot 专属 Webhook 密钥
/// - `signature_header`: 请求头中的 `X-Sai-Signature` 或 `X-Hub-Signature-256`
/// - `timestamp_header`: 可选 Unix 秒级时间戳字符串（如 `X-Sai-Timestamp`）
/// - `body`: 原始 HTTP 请求体字节
/// - `now_unix_secs`: 当前 UTC Unix 秒时间戳
///
/// 返回:
/// - 验签与时间窗口全部通过返回 `Ok(())`，否则返回明确拒绝原因
pub fn verify_webhook_request(
    secret: &str,
    signature_header: Option<&str>,
    timestamp_header: Option<&str>,
    body: &[u8],
    now_unix_secs: i64,
) -> Result<(), &'static str> {
    if secret.trim().is_empty() {
        return Err("Bot 未配置 WEBHOOK_SECRET，拒绝未签名 Webhook");
    }
    let Some(sig) = signature_header.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err("缺少 X-Sai-Signature 或 X-Hub-Signature-256 签名头");
    };

    // 1. 若携带时间戳头，校验是否在防重放偏移窗口内
    if let Some(ts_raw) = timestamp_header.map(str::trim).filter(|s| !s.is_empty()) {
        let ts: i64 = ts_raw.parse().map_err(|_| "无效的 X-Sai-Timestamp 格式")?;
        if (now_unix_secs - ts).abs() > WEBHOOK_MAX_SKEW_SECS {
            return Err("Webhook 时间戳超出允许偏移窗口，疑似重放");
        }
    }

    // 2. 使用常量时间比较校验 HMAC-SHA256 签名（支持裸 hex 或 `sha256=` 前缀）
    let expected = compute_webhook_signature(secret, body);
    let normalized = if sig.starts_with("sha256=") {
        sig.to_ascii_lowercase()
    } else {
        format!("sha256={}", sig.to_ascii_lowercase())
    };
    if !ct_eq(&expected, &normalized) {
        return Err("Webhook HMAC-SHA256 签名校验失败");
    }
    Ok(())
}
