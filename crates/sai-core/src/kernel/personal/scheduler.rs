//! 【Personal Agent】【后台调度与两级唤醒闸门】负责：
//! - 汇总到期例行任务（`Up Next` + 唤醒补跑）与到期休眠 `Goal::Sleeping`；
//! - 两级唤醒闸门（确定性指纹去重 + 可选 `Jev` System One 轻量分类），杜绝空转烧 Token；
//! - 只读巡检建议投递至 `Needs You` 与无工具记忆整理自动备份回滚落盘。

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};

use crate::acp::{ThreadGoal, ThreadGoalStatus};
use crate::kernel::jev::JevEvaluator;

use super::automations::{
    AutomationKind, BotScheduleInput, UpNextItem, WakeGateDecision, list_up_next,
};
use super::bot_store::{BotProfile, BotStore};
use super::guard::BotExecutionGuard;
use super::inbox::{InboxStore, NeedsYouItem, NeedsYouKind, NeedsYouStatus};
use super::secrets::SecretsBroker;

/// 传入两级唤醒闸门的待评估事件快照。
#[derive(Debug, Clone)]
pub struct WakeGateInput {
    pub bot_id: String,
    pub source: String,
    pub summary: String,
    /// 上一次处理时的内容指纹（如 ETag / git HEAD / 文本哈希）
    pub previous_fingerprint: Option<String>,
    /// 本次观察到的内容指纹
    pub current_fingerprint: String,
}

/// 确定性指纹预检：若观察到的状态指纹与上次完全一致，直接零成本静默跳过。
///
/// 参数:
/// - `input`: 待预检事件快照
///
/// 返回:
/// - 若可直接忽略返回 `Some(WakeGateDecision::Ignore)`；若存在实质变化需继续评估返回 `None`
pub fn deterministic_wake_precheck(input: &WakeGateInput) -> Option<WakeGateDecision> {
    if input.summary.trim().is_empty() {
        return Some(WakeGateDecision::Ignore {
            reason: "事件摘要为空，跳过唤醒".into(),
        });
    }
    if input
        .previous_fingerprint
        .as_deref()
        .is_some_and(|prev| !prev.is_empty() && prev == input.current_fingerprint)
    {
        return Some(WakeGateDecision::Ignore {
            reason: format!("事件源 {} 指纹未变化，零成本跳过", input.source),
        });
    }
    None
}

/// 两级唤醒闸门：先跑零成本指纹预检，再按需调用 `Jev` System One 判断应忽略、记入简报还是唤醒主模型。
///
/// 参数:
/// - `input`: 待评估事件快照
/// - `jev`: 可选 `Jev` 评估器（未配置时默认在指纹变化后进入 `WakeMainAgent`）
///
/// 返回:
/// - 分级唤醒决策 [`WakeGateDecision`]
pub async fn evaluate_wake_gate(
    input: &WakeGateInput,
    jev: Option<&dyn JevEvaluator>,
) -> WakeGateDecision {
    // 1. 第一级：确定性去重（零网络、零 Token）
    if let Some(skip) = deterministic_wake_precheck(input) {
        return skip;
    }

    // 2. 第二级：若已配置 Jev System One，以低成本三分类判定紧急程度
    let Some(evaluator) = jev else {
        return WakeGateDecision::WakeMainAgent {
            reason: format!("事件源 {} 检测到内容变化", input.source),
        };
    };

    let state = serde_json::json!({
        "kind": "personal_agent_wake_gate",
        "bot_id": input.bot_id,
        "source": input.source,
        "summary": input.summary,
    });
    let mut questions = serde_json::Map::new();
    questions.insert(
        "wake_action".into(),
        serde_json::json!({
            "type": "choice",
            "question": "Classify how the background scheduler should react to this event.",
            "choices": ["ignore", "brief", "wake"],
        }),
    );
    match evaluator
        .evaluate(&state, questions, std::time::Duration::from_secs(6))
        .await
    {
        Ok(reply) => {
            let parsed = reply
                .answers
                .get("wake_action")
                .and_then(|ans| crate::kernel::jev::client::parse_choice(ans, &["ignore", "brief", "wake"]).ok());
            match parsed {
                Some(verdict) if verdict.choice == "ignore" => WakeGateDecision::Ignore {
                    reason: format!("Jev 判定为低价值噪声 (p={:.2})", verdict.probability),
                },
                Some(verdict) if verdict.choice == "brief" => WakeGateDecision::RecordToBrief {
                    summary: format!("[{}] {}", input.source, input.summary.trim()),
                },
                Some(verdict) => WakeGateDecision::WakeMainAgent {
                    reason: format!("Jev 判定需立即唤醒主代理 (p={:.2})", verdict.probability),
                },
                None => WakeGateDecision::WakeMainAgent {
                    reason: format!("事件源 {} 发生变化（Jev 回答校验降级放行）", input.source),
                },
            }
        }
        Err(_) => WakeGateDecision::WakeMainAgent {
            reason: format!("事件源 {} 发生变化（Jev 评估降级放行）", input.source),
        },
    }
}

/// 判断处于 `ThreadGoalStatus::Sleeping` 状态的会话目标是否已到达预定唤醒时刻。
///
/// 参数:
/// - `goal`: 目标快照
/// - `now_epoch_ms`: 当前 UTC 毫秒时间戳
///
/// 返回:
/// - 已到达或超过唤醒时刻返回 `true`
pub fn is_sleeping_goal_due(goal: &ThreadGoal, now_epoch_ms: i64) -> bool {
    goal.status == ThreadGoalStatus::Sleeping
        && goal.wake_at.is_some_and(|wake_ms| now_epoch_ms >= wake_ms)
}

/// 面向全机 Bot 的个人代理调度协调器（聚合 `BotStore` / `InboxStore` / `SecretsBroker`）。
#[derive(Debug, Clone)]
pub struct BotRuntimeScheduler {
    pub bots: BotStore,
    pub inbox: InboxStore,
    pub secrets: SecretsBroker,
}

impl BotRuntimeScheduler {
    /// 以指定存储路径构造调度协调器。
    pub fn new(bots: BotStore, inbox: InboxStore, secrets: SecretsBroker) -> Self {
        Self {
            bots,
            inbox,
            secrets,
        }
    }

    /// 使用默认用户配置路径构造调度协调器。
    pub fn default_scheduler() -> Self {
        Self::new(
            BotStore::default_store(),
            InboxStore::default_store(),
            SecretsBroker::default_store(),
        )
    }

    /// 计算全机全部已启用 Bot 的 `Up Next` 计划列表（升序）。
    pub fn list_up_next(&self, now: DateTime<Utc>) -> Result<Vec<UpNextItem>> {
        let mut profiles = self.bots.list_bots()?;
        // 【个人助手】【兼容旧档案】仅在内存中为旧配置补上首次巡检的固定起点
        for profile in &mut profiles {
            let cfg = &mut profile.config;
            if cfg.look_around.last_run_at.is_none() {
                cfg.look_around.enabled_at.get_or_insert(cfg.created_at);
            }
        }
        let inputs: Vec<BotScheduleInput<'_>> = profiles
            .iter()
            .map(|p| BotScheduleInput {
                bot_id: &p.config.id,
                bot_name: &p.config.name,
                enabled: p.config.enabled,
                automations: &p.config.automations,
                look_around: &p.config.look_around,
                memory_upkeep: &p.config.memory_upkeep,
            })
            .collect();
        Ok(list_up_next(&inputs, now))
    }

    /// 使用当前 UTC 时刻计算全机全部已启用 Bot 的 `Up Next` 计划列表（升序）。
    pub fn list_up_next_now(&self) -> Result<Vec<UpNextItem>> {
        self.list_up_next(Utc::now())
    }

    /// 筛出在 `now` 时刻已到期（或唤醒补跑到期）的待执行计划条目。
    pub fn collect_due_runs(&self, now: DateTime<Utc>) -> Result<Vec<UpNextItem>> {
        Ok(self
            .list_up_next(now)?
            .into_iter()
            .filter(|item| item.catch_up_due || item.next_fire_at <= now)
            .collect())
    }

    /// 为指定 Bot 与自动化类型构建强制安全守卫 [`BotExecutionGuard`]。
    ///
    /// 参数:
    /// - `profile`: 目标 Bot 档案
    /// - `kind`: 自动化运行类型（自动强制绑定对应 `BotRunProfile`）
    /// - `routine_id`: 可选例行任务标识
    /// - `unattended`: 是否为后台无人值守运行
    ///
    /// 返回:
    /// - 装配完成的 [`BotExecutionGuard`]
    pub fn build_guard_for_run(
        &self,
        profile: &BotProfile,
        kind: AutomationKind,
        routine_id: Option<String>,
        unattended: bool,
    ) -> BotExecutionGuard {
        BotExecutionGuard {
            bot_id: profile.config.id.clone(),
            bot_name: profile.config.name.clone(),
            bot_store: (!unattended && kind == AutomationKind::Routine && routine_id.is_none())
                .then(|| self.bots.clone()),
            task_key: String::new(),
            owner_request: !unattended && routine_id.is_none(),
            max_concurrent_workers: profile.config.max_concurrent_workers,
            max_daily_worker_spawns: profile.config.max_daily_worker_spawns,
            workspaces: profile.config.workspaces.clone(),
            state_root: self
                .inbox
                .path()
                .parent()
                .and_then(|p| crate::paths::canonicalize_clean(p).ok()),
            routine_id,
            run_profile: kind.forced_run_profile(),
            policy: profile.config.policy_engine(),
            secrets: self.secrets.clone(),
            inbox: self.inbox.clone(),
            unattended,
        }
    }

    /// 记录某项自动化任务执行完成时间戳并写回 `bot.json`。
    pub fn mark_run_completed(
        &self,
        bot_id: &str,
        automation_id: &str,
        completed_at: DateTime<Utc>,
    ) -> Result<()> {
        let Some(mut profile) = self.bots.load_bot(bot_id)? else {
            anyhow::bail!("Bot `{bot_id}` 不存在");
        };
        match automation_id {
            "__look_around__" => {
                profile.config.look_around.last_run_at = Some(completed_at);
            }
            "__memory_upkeep__" => {
                profile.config.memory_upkeep.last_run_at = Some(completed_at);
            }
            other => {
                if let Some(auto) = profile
                    .config
                    .automations
                    .iter_mut()
                    .find(|a| a.id == other)
                {
                    auto.last_run_at = Some(completed_at);
                }
            }
        }
        self.bots.save_config(&mut profile.config)
    }

    /// 将 `Look around` 只读巡检产出的可执行建议投递到全局 `Needs You` 收件箱。
    pub fn enqueue_look_around_suggestion(
        &self,
        bot_id: &str,
        bot_name: &str,
        title: impl Into<String>,
        detail: impl Into<String>,
        suggested_prompt: Option<String>,
    ) -> Result<NeedsYouItem> {
        let now = Utc::now();
        self.inbox.enqueue(NeedsYouItem {
            id: String::new(),
            bot_id: bot_id.to_owned(),
            bot_name: bot_name.to_owned(),
            session_id: None,
            routine_id: Some("__look_around__".to_owned()),
            title: title.into(),
            detail: detail.into(),
            payload: NeedsYouKind::Suggestion { suggested_prompt },
            status: NeedsYouStatus::Pending,
            created_at: now,
            expires_at: Some(now + Duration::hours(48)),
            resolution: None,
        })
    }

    /// 应用夜间零工具 `Memory upkeep` 产出的新记忆：先脱敏、自动保留旧快照（供一键 Undo），再标记完成时间。
    pub fn apply_memory_upkeep_result(
        &self,
        bot_id: &str,
        proposed_memory: &str,
        completed_at: DateTime<Utc>,
    ) -> Result<bool> {
        let clean = self.secrets.redact_output(proposed_memory);
        let backed_up = self
            .bots
            .update_memory_with_backup(bot_id, &clean, 10)?
            .is_some();
        self.mark_run_completed(bot_id, "__memory_upkeep__", completed_at)?;
        Ok(backed_up)
    }
}
