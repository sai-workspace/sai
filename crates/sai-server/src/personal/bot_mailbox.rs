//! 【Personal Agent】【Bot 持久化信箱与熔断器】实现：
//! 1. 入站消息幂等去重环（防 IM 重连重推触发重复执行）；
//! 2. Worker 完工/审批事件持久化交付账本（`pending -> committed -> delivered`，先落盘再唤醒防丢防重）；
//! 3. 成本与死循环熔断器（单日 Worker 派生配额、连续失败停手阈值）；
//! 4. 自然语言待决审批意图快速识别（单卡挂起时直接解锁阻塞 Worker，零 LLM 往返）。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// 幂等去重环默认容量。
const DEFAULT_DEDUP_CAPACITY: usize = 256;

/// 有界 FIFO 幂等去重环（防止 IM 通道断线重连重推同一消息 ID）。
#[derive(Debug, Default)]
pub struct IdempotencyRing {
    capacity: usize,
    seen: VecDeque<String>,
}

impl IdempotencyRing {
    /// 【个人助手】【检查投递】接收消息键，返回是否已经成功登记，不占用新的去重位置。
    pub(crate) fn contains(&self, key: &str) -> bool {
        self.seen.iter().any(|existing| existing == key.trim())
    }

    /// 创建指定容量的去重环。
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(16),
            seen: VecDeque::new(),
        }
    }

    /// 尝试登记一条消息幂等键；若已存在返回 `false`（应直接丢弃重复投递）。
    ///
    /// 参数:
    /// - `key`: 可选外部消息唯一标识（为空时默认放行）
    ///
    /// 返回:
    /// - 首次见到返回 `true`，重复消息返回 `false`
    pub fn check_and_insert(&mut self, key: Option<&str>) -> bool {
        let Some(clean) = key.map(str::trim).filter(|s| !s.is_empty()) else {
            return true;
        };
        if self.contains(clean) {
            return false;
        }
        let cap = if self.capacity == 0 {
            DEFAULT_DEDUP_CAPACITY
        } else {
            self.capacity
        };
        if self.seen.len() >= cap {
            self.seen.pop_front();
        }
        self.seen.push_back(clean.to_owned());
        true
    }
}

/// 单条 Worker 交付记录的三态状态机（Commit-Before-LLM 防丢防重）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    /// 已落盘待写入 Bot 主会话历史
    Pending,
    /// 已原子追加进 Bot `SessionTree`，即使随后 LLM 中断也绝不重复派发
    Committed,
    /// 已向用户完成播报或已被本轮上下文消费
    Delivered,
}

/// 持久化在 `bots/<id>/runtime/deliveries.json` 中的单条 Worker 回执记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryRecord {
    pub id: String,
    pub worker_id: String,
    pub worker_name: String,
    pub kind: String,
    pub summary: String,
    #[serde(default)]
    pub changed_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_stat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_user_messages: Vec<String>,
    pub state: DeliveryState,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// 持久化交付账本（仅保留最近 128 条，避免无限增长）。
#[derive(Debug, Clone)]
pub struct DeliveryLedger {
    path: PathBuf,
    records: Vec<DeliveryRecord>,
}

impl DeliveryLedger {
    /// 从磁盘加载已有交付账本（文件不存在时初始化为空账本）。
    ///
    /// 参数:
    /// - `path`: `deliveries.json` 绝对路径
    ///
    /// 返回:
    /// - 已加载的 [`DeliveryLedger`]
    pub fn load(path: PathBuf) -> Self {
        let records = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<DeliveryRecord>>(&raw).ok())
            .unwrap_or_default();
        Self { path, records }
    }

    /// 原子追加一条 `Pending` 状态的 Worker 交付记录并立即落盘。
    ///
    /// 参数:
    /// - `record`: 待写入的交付记录
    ///
    /// 返回:
    /// - 落盘结果
    pub fn enqueue(&mut self, record: DeliveryRecord) -> Result<()> {
        if self.records.iter().any(|r| r.id == record.id) {
            return Ok(());
        }
        self.records.push(record);
        if self.records.len() > 128 {
            let drop_n = self.records.len() - 128;
            self.records.drain(..drop_n);
        }
        self.save()
    }

    /// 列出所有尚未写入主会话历史的 `Pending` 记录（用于重启恢复与空闲补发）。
    pub fn pending_records(&self) -> Vec<DeliveryRecord> {
        self.records
            .iter()
            .filter(|r| r.state == DeliveryState::Pending)
            .cloned()
            .collect()
    }

    /// 将指定交付记录状态原子推进为 `Committed` 或 `Delivered`。
    pub fn mark_state(&mut self, id: &str, state: DeliveryState) -> Result<()> {
        if let Some(rec) = self.records.iter_mut().find(|r| r.id == id) {
            rec.state = state;
            rec.updated_at = Utc::now();
            self.save()?;
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        write_json_atomic(&self.path, &self.records)
    }
}

/// 单 Bot 防失控熔断计数器（单日派生限额 + 连续失败停手阈值）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CircuitBreakerState {
    pub day_key: String,
    pub spawns_today: usize,
    pub consecutive_failures: usize,
}

impl Default for CircuitBreakerState {
    fn default() -> Self {
        Self {
            day_key: current_day_key(),
            spawns_today: 0,
            consecutive_failures: 0,
        }
    }
}

impl CircuitBreakerState {
    /// 校验并递增当日 Worker 派生计数；达到上限时返回拒绝原因。
    ///
    /// 参数:
    /// - `max_daily_spawns`: 配置允许的单日最大派生次数
    ///
    /// 返回:
    /// - 允许派生返回 `Ok(())`，触发熔断返回 `Err(String)`
    pub fn try_record_spawn(&mut self, max_daily_spawns: usize) -> Result<(), String> {
        let today = current_day_key();
        if self.day_key != today {
            self.day_key = today;
            self.spawns_today = 0;
        }
        if max_daily_spawns > 0 && self.spawns_today >= max_daily_spawns {
            return Err(format!(
                "已达到单日 Worker 派生上限（{}/{}），已熔断以防无限循环消耗额度",
                self.spawns_today, max_daily_spawns
            ));
        }
        self.spawns_today += 1;
        Ok(())
    }

    /// 记录一次 Worker 终态结果，返回是否触发连续失败熔断（默认连续失败 3 次告警）。
    ///
    /// 参数:
    /// - `succeeded`: 本次 Worker 是否成功完成
    ///
    /// 返回:
    /// - 若连续失败次数达到 3 次返回 `true`
    pub fn record_outcome(&mut self, succeeded: bool) -> bool {
        if succeeded {
            self.consecutive_failures = 0;
            false
        } else {
            self.consecutive_failures += 1;
            self.consecutive_failures >= 3
        }
    }
}

/// 识别用户在单条 Worker 权限卡挂起时的极简自然语言批复（零 LLM 延迟直通解锁）。
///
/// 参数:
/// - `raw`: 用户在微信/TUI/Winc 输入的原始消息
///
/// 返回:
/// - `Some(true)` 表示明确同意放行，`Some(false)` 表示明确拒绝，`None` 表示非简单批复（交由 Bot 正常理解）
pub fn parse_natural_approval_reply(raw: &str) -> Option<bool> {
    let norm = raw
        .trim()
        .trim_end_matches(['。', '.', '!', '！', '，', ','])
        .to_ascii_lowercase();
    match norm.as_str() {
        "同意" | "批准" | "允许" | "放行" | "可以" | "好" | "好的" | "行" | "确认" | "继续"
        | "yes" | "y" | "ok" | "okay" | "approve" | "allow" | "/allow" | "/approve" => Some(true),
        "拒绝" | "不同意" | "不允许" | "不行" | "禁止" | "算了" | "取消" | "停" | "no" | "n"
        | "deny" | "reject" | "/deny" => Some(false),
        _ => None,
    }
}

/// 原子写入 JSON 配置文件。
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    let raw = serde_json::to_vec_pretty(value)?;
    std::fs::write(&tmp, raw)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn current_day_key() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}
