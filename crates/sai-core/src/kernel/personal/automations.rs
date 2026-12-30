//! 【Personal Agent】【调度触发与硬隔离运行配置】支撑 `Up Next` 计划队列、
//! `Look around` 只读巡检、`Memory upkeep` 零工具夜间整理以及两级唤醒闸门（`Jev` 预筛）。

use chrono::{DateTime, Datelike, Duration, NaiveTime, TimeZone, Utc, Weekday};
use serde::{Deserialize, Serialize};

use super::policy::BotRunProfile;

/// 自动化触发器类型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleSpec {
    /// 固定分钟间隔（至少 5 分钟）
    IntervalMinutes { minutes: u32 },
    /// 每日定点（UTC 小时/分钟，可选仅工作日）
    DailyAt {
        hour: u8,
        minute: u8,
        #[serde(default)]
        weekdays_only: bool,
    },
    /// 一次性自唤醒时刻（对标 OpenAI dots 的模型自主休眠唤醒）
    WakeAt { at: DateTime<Utc> },
    /// 外部事件触发（`github.ci_failed` / `webhook` / `file_watch` / `channel.inbound`）
    Event {
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter: Option<String>,
    },
}

/// 自动化任务分类，决定运行时强制注入的 [`BotRunProfile`]。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationKind {
    /// 常规例行任务（如日报生成、Bug 调查、PR 审查）
    #[default]
    Routine,
    /// 只读巡检（强制绑定 `BotRunProfile::LookAroundReadOnly`）
    LookAround,
    /// 记忆整理（强制绑定 `BotRunProfile::MemoryUpkeepToolFree`）
    MemoryUpkeep,
}

impl AutomationKind {
    /// 返回该任务类型在内核执行层强制绑定的运行画像。
    ///
    /// 返回:
    /// - 对应的 [`BotRunProfile`]
    pub const fn forced_run_profile(self) -> BotRunProfile {
        match self {
            Self::Routine => BotRunProfile::Interactive,
            Self::LookAround => BotRunProfile::LookAroundReadOnly,
            Self::MemoryUpkeep => BotRunProfile::MemoryUpkeepToolFree,
        }
    }
}

/// 单条持久化例行任务定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationSpec {
    /// 例行任务唯一标识
    pub id: String,
    /// 展示标题（显示于 `Up Next` 列表）
    pub title: String,
    /// 任务指令或目标描述
    pub prompt: String,
    /// 任务类型（决定只读/零工具/常规运行画像）
    #[serde(default)]
    pub kind: AutomationKind,
    /// 触发计划或事件条件
    pub schedule: ScheduleSpec,
    /// 是否启用
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 电脑休眠错过触发点后，唤醒时是否自动补跑一次
    #[serde(default)]
    pub catch_up_on_wake: bool,
    /// 是否先经确定性预筛 / `Jev` 轻量闸门再决定是否唤醒主模型
    #[serde(default = "default_true")]
    pub use_wake_gate: bool,
    /// 上一次实际执行完成的 UTC 时间
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<DateTime<Utc>>,
}

/// `Look around` 只读主动巡检配置（默认工作日每 4 小时只读扫描，绝不擅自写文件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookAroundConfig {
    /// 是否启用只读巡检（新建 Bot 默认关闭，按需开启避免意外消耗额度）
    #[serde(default)]
    pub enabled: bool,
    /// 巡检间隔（小时，默认 4）
    #[serde(default = "default_look_around_hours")]
    pub interval_hours: u8,
    /// 仅在工作日执行
    #[serde(default = "default_true")]
    pub weekdays_only: bool,
    /// 【个人助手】【巡检起点】启用时间独立于真实执行记录，避免首次执行随每次轮询后移
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_at: Option<DateTime<Utc>>,
    /// 上次巡检时间
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<DateTime<Utc>>,
}

impl Default for LookAroundConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_hours: default_look_around_hours(),
            weekdays_only: true,
            enabled_at: None,
            last_run_at: None,
        }
    }
}

/// `Memory upkeep` 无工具夜间记忆整理配置（默认凌晨 3 点，离线错过则唤醒补跑）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryUpkeepConfig {
    /// 是否启用自动记忆整理（默认开启）
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 每日整理小时（UTC，默认 3）
    #[serde(default = "default_upkeep_hour")]
    pub hour_utc: u8,
    /// 休眠错过时唤醒后补跑
    #[serde(default = "default_true")]
    pub catch_up_on_wake: bool,
    /// 上次整理时间
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<DateTime<Utc>>,
}

impl Default for MemoryUpkeepConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            hour_utc: default_upkeep_hour(),
            catch_up_on_wake: true,
            last_run_at: None,
        }
    }
}

/// 两级唤醒闸门（确定性预检 / `Jev` System One）的输出决策。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeGateDecision {
    /// 无实质变化，直接静默忽略（零主模型 Token 消耗）
    Ignore { reason: String },
    /// 仅记入每日/周期简报摘要，不打扰用户也不拉起主代理
    RecordToBrief { summary: String },
    /// 需要立即唤醒主代理会话或派发 Worktree Worker 处理
    WakeMainAgent { reason: String },
}

/// 供 TUI / Winc / 移动端展示的 `Up Next` 计划条目投影。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpNextItem {
    pub bot_id: String,
    pub bot_name: String,
    pub automation_id: String,
    pub title: String,
    pub kind: AutomationKind,
    pub next_fire_at: DateTime<Utc>,
    pub catch_up_due: bool,
}

/// 计算单条时间型调度规则在 `now` 之后的下一次触发时刻。
///
/// 参数:
/// - `spec`: 调度规则
/// - `last_run_at`: 上一次运行时间（可选）
/// - `now`: 当前 UTC 时刻
///
/// 返回:
/// - 存在计划触发时刻时返回 `Some(DateTime<Utc>)`；纯事件触发或已过期一次性唤醒返回 `None`
pub fn compute_next_fire(
    spec: &ScheduleSpec,
    last_run_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    match spec {
        ScheduleSpec::IntervalMinutes { minutes } => {
            interval_slot(*minutes, last_run_at, now, false)
        }
        ScheduleSpec::DailyAt {
            hour,
            minute,
            weekdays_only,
        } => {
            let h = u32::from((*hour).min(23));
            let m = u32::from((*minute).min(59));
            let target_time = NaiveTime::from_hms_opt(h, m, 0)?;
            let mut date = now.date_naive();
            for offset in 0..=8 {
                let d = date + Duration::days(offset);
                if *weekdays_only && matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {
                    continue;
                }
                let dt = Utc.from_utc_datetime(&d.and_time(target_time));
                if dt > now {
                    return Some(dt);
                }
            }
            date = now.date_naive() + Duration::days(1);
            Some(Utc.from_utc_datetime(&date.and_time(target_time)))
        }
        ScheduleSpec::WakeAt { at } => {
            if last_run_at.is_some_and(|last| last >= *at) {
                None
            } else {
                Some(*at)
            }
        }
        ScheduleSpec::Event { .. } => None,
    }
}

/// 判断启用 `catch_up_on_wake` 的计划任务在当前时刻是否错过触发窗口需要立即补跑。
///
/// 参数:
/// - `spec`: 调度规则
/// - `last_run_at`: 上一次运行时间
/// - `now`: 当前 UTC 时刻
///
/// 返回:
/// - 若已错过预期窗口需立即补跑返回 `true`
pub fn is_catch_up_due(
    spec: &ScheduleSpec,
    last_run_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> bool {
    match spec {
        ScheduleSpec::IntervalMinutes { minutes } => {
            let step = Duration::minutes(i64::from((*minutes).max(5)));
            last_run_at.is_some_and(|last| now - last >= step)
        }
        ScheduleSpec::DailyAt {
            hour,
            minute,
            weekdays_only,
        } => {
            if *weekdays_only && matches!(now.weekday(), Weekday::Sat | Weekday::Sun) {
                return false;
            }
            let Some(target_time) = NaiveTime::from_hms_opt(
                u32::from((*hour).min(23)),
                u32::from((*minute).min(59)),
                0,
            ) else {
                return false;
            };
            let today_slot = Utc.from_utc_datetime(&now.date_naive().and_time(target_time));
            now >= today_slot && last_run_at.is_none_or(|last| last < today_slot)
        }
        ScheduleSpec::WakeAt { at } => now >= *at && last_run_at.is_none_or(|last| last < *at),
        ScheduleSpec::Event { .. } => false,
    }
}

/// 【个人助手】【触发窗口】按规则、固定起点、当前时刻和补做开关返回稳定的计划时间及补做标记。
fn scheduled_slot(
    schedule: &ScheduleSpec,
    last: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    catch_up: bool,
) -> Option<(DateTime<Utc>, bool)> {
    let slot = match schedule {
        ScheduleSpec::DailyAt { hour, minute, .. } if is_catch_up_due(schedule, last, now) => {
            let today = now
                .date_naive()
                .and_hms_opt(u32::from(*hour), u32::from(*minute), 0)?
                .and_utc();
            if catch_up || now - today < Duration::minutes(1) {
                today
            } else {
                compute_next_fire(schedule, last, now)?
            }
        }
        ScheduleSpec::IntervalMinutes { minutes } => interval_slot(*minutes, last, now, catch_up)?,
        _ => compute_next_fire(schedule, last, now)?,
    };
    Some((slot, catch_up && now - slot >= Duration::minutes(1)))
}

/// 【个人助手】【间隔窗口】接收间隔、固定起点、当前时间与补做开关，返回最近到期或下一次计划时间。
fn interval_slot(
    minutes: u32,
    anchor: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    catch_up: bool,
) -> Option<DateTime<Utc>> {
    // 1. 只取最近一个周期，缺少档案时间的独立调用统一按 UTC 整点对齐
    let step = i64::from(minutes.max(5));
    let start = anchor.unwrap_or(DateTime::UNIX_EPOCH);
    let elapsed = (now - start).num_minutes().div_euclid(step).max(1);
    let slot = start.checked_add_signed(Duration::minutes(step * elapsed))?;
    if !catch_up && now - slot >= Duration::minutes(1) {
        slot.checked_add_signed(Duration::minutes(step))
    } else {
        Some(slot)
    }
}

/// 传给 [`list_up_next`] 的单个 Bot 调度汇总视图（避免冗长元组入参）。
#[derive(Debug, Clone, Copy)]
pub struct BotScheduleInput<'a> {
    pub bot_id: &'a str,
    pub bot_name: &'a str,
    pub enabled: bool,
    pub automations: &'a [AutomationSpec],
    pub look_around: &'a LookAroundConfig,
    pub memory_upkeep: &'a MemoryUpkeepConfig,
}

/// 按触发时间升序汇总全部已启用 Bot 的 `Up Next` 计划队列（含显式例行任务、只读巡检与夜间记忆整理）。
///
/// 参数:
/// - `bots`: 待汇总的 Bot 调度视图列表
/// - `now`: 当前 UTC 时刻
///
/// 返回:
/// - 按 `next_fire_at` 升序排列的 [`UpNextItem`] 列表
pub fn list_up_next(bots: &[BotScheduleInput<'_>], now: DateTime<Utc>) -> Vec<UpNextItem> {
    let mut items = Vec::new();
    for bot in bots {
        if !bot.enabled {
            continue;
        }
        let bot_id = bot.bot_id;
        let bot_name = bot.bot_name;
        let automations = bot.automations;
        let look_around = bot.look_around;
        let memory_upkeep = bot.memory_upkeep;
        // 1. 显式配置的例行任务
        for auto in automations {
            if !auto.enabled {
                continue;
            }
            let Some((next_fire_at, catch_up_due)) =
                scheduled_slot(&auto.schedule, auto.last_run_at, now, auto.catch_up_on_wake)
            else {
                continue;
            };
            items.push(UpNextItem {
                bot_id: bot_id.to_owned(),
                bot_name: bot_name.to_owned(),
                automation_id: auto.id.clone(),
                title: auto.title.clone(),
                kind: auto.kind,
                next_fire_at,
                catch_up_due,
            });
        }

        // 2. 内置只读巡检（Look around）
        if look_around.enabled {
            let spec = ScheduleSpec::IntervalMinutes {
                minutes: u32::from(look_around.interval_hours.max(1)) * 60,
            };
            let start = look_around.last_run_at.max(look_around.enabled_at);
            if let Some((mut next_fire_at, _)) = scheduled_slot(&spec, start, now, true) {
                // 【个人助手】【工作日巡检】周末不执行，周末首次到期的巡检顺延至周一零点
                if look_around.weekdays_only {
                    if matches!(now.weekday(), Weekday::Sat | Weekday::Sun) && next_fire_at < now {
                        next_fire_at = now;
                    }
                    while matches!(next_fire_at.weekday(), Weekday::Sat | Weekday::Sun) {
                        next_fire_at = (next_fire_at.date_naive() + Duration::days(1))
                            .and_time(NaiveTime::MIN)
                            .and_utc();
                    }
                }
                items.push(UpNextItem {
                    bot_id: bot_id.to_owned(),
                    bot_name: bot_name.to_owned(),
                    automation_id: "__look_around__".to_owned(),
                    title: "只读项目巡检 (Look around)".to_owned(),
                    kind: AutomationKind::LookAround,
                    next_fire_at,
                    catch_up_due: false,
                });
            }
        }

        // 3. 内置零工具夜间记忆整理（Memory upkeep）
        if memory_upkeep.enabled {
            let spec = ScheduleSpec::DailyAt {
                hour: memory_upkeep.hour_utc,
                minute: 0,
                weekdays_only: false,
            };
            let Some((next_fire_at, catch_up_due)) = scheduled_slot(
                &spec,
                memory_upkeep.last_run_at,
                now,
                memory_upkeep.catch_up_on_wake,
            ) else {
                continue;
            };
            items.push(UpNextItem {
                bot_id: bot_id.to_owned(),
                bot_name: bot_name.to_owned(),
                automation_id: "__memory_upkeep__".to_owned(),
                title: "记忆整理 (Memory upkeep)".to_owned(),
                kind: AutomationKind::MemoryUpkeep,
                next_fire_at,
                catch_up_due,
            });
        }
    }
    items.sort_by(|a, b| {
        a.next_fire_at
            .cmp(&b.next_fire_at)
            .then_with(|| a.bot_id.cmp(&b.bot_id))
            .then_with(|| a.automation_id.cmp(&b.automation_id))
    });
    items
}

fn default_true() -> bool {
    true
}

fn default_look_around_hours() -> u8 {
    4
}

fn default_upkeep_hour() -> u8 {
    3
}
