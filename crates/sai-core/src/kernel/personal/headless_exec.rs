//! 【个人助手】【无头任务】处理计划的执行、唤醒判断和结果交付，不向聊天窗口注入请求。

use super::headless_session::HeadlessSession;
use super::scheduler::{WakeGateInput, evaluate_wake_gate};
use super::{AutomationKind, BotProfile, BotRuntimeScheduler, UpNextItem, WakeGateDecision};
use crate::kernel::{BuiltinLaunchConfig, ai::LlmClient, jev::JevEvaluator};
use anyhow::{Result, bail, ensure};
use chrono::{DateTime, Utc};
use std::sync::Arc;

/// 无头后台自动化任务执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadlessBotRunOutcome {
    /// 目标 Bot 已停用或任务已失效，跳过执行
    SkippedDisabled { reason: String },
    /// 被两级唤醒闸门（指纹去重或 Jev）判定为低价值噪声或仅记简报，未唤醒主模型
    SkippedByWakeGate { decision: WakeGateDecision },
    /// 只读巡检执行完毕（若有实质发现已自动写入 `Needs You` 收件箱）
    LookAroundCompleted {
        suggested_to_inbox: bool,
        summary: String,
    },
    /// 零工具夜间记忆整理完毕（已脱敏、保留旧快照供 Undo 并写回 `MEMORY.md`）
    MemoryUpkeepCompleted {
        backed_up: bool,
        memory_chars: usize,
    },
    /// 计划已提交审批，用户尚未授权原操作。
    AwaitingApproval { ids: Vec<String> },
    /// 常规例行任务执行完毕
    RoutineCompleted { summary: String },
}

/// 真实执行一条已到期的 [`UpNextItem`]（`LookAround` / `MemoryUpkeep` / `Routine`）。
///
/// 参数:
/// - `scheduler`: Personal Agent 调度协调器（读写 BotStore / InboxStore / SecretsBroker）
/// - `due`: 到期计划条目
/// - `llm`: 底层流式 LLM 客户端（生产传 `HttpLlmClient`，单测可注入 Mock）
/// - `launch`: 内核模型与策略配置
/// - `cwd`: 执行工作目录
/// - `jev`: 可选 `Jev` 轻量预筛评估器
///
/// 返回:
/// - 结构化执行结果 [`HeadlessBotRunOutcome`]
#[allow(clippy::too_many_arguments)]
pub async fn run_headless_bot_automation(
    scheduler: &BotRuntimeScheduler,
    due: &UpNextItem,
    llm: Arc<dyn LlmClient>,
    launch: BuiltinLaunchConfig,
    cwd: String,
    jev: Option<&dyn JevEvaluator>,
) -> Result<HeadlessBotRunOutcome> {
    match scheduler.execute_slot(due, llm, launch, &cwd, jev).await? {
        Some((_, result)) => result,
        None => Ok(HeadlessBotRunOutcome::SkippedDisabled {
            reason: "计划已失效、尚未到期或已经认领".into(),
        }),
    }
}

/// 【个人助手】【执行计划】接收已认领的档案、任务、模型、工作区和上次窗口，返回本次交付结果或未完成原因。
#[allow(clippy::too_many_arguments)]
pub(super) async fn execute(
    scheduler: &BotRuntimeScheduler,
    profile: &BotProfile,
    due: &UpNextItem,
    llm: Arc<dyn LlmClient>,
    launch: BuiltinLaunchConfig,
    cwd: &str,
    jev: Option<&dyn JevEvaluator>,
    previous: Option<DateTime<Utc>>,
) -> Result<HeadlessBotRunOutcome> {
    let id = &due.automation_id;
    let bot = &due.bot_id;
    let (prompt, use_gate) = build_automation_prompt(profile, due)?;
    // 1. 不将原始记忆、凭据或模型回复作为唤醒授权
    if use_gate {
        let gate_input = WakeGateInput {
            bot_id: bot.clone(),
            source: format!("schedule:{id}"),
            summary: scheduler
                .secrets
                .redact_output(&format!("{} | {}", due.title, prompt)),
            previous_fingerprint: previous.map(|slot| slot.to_rfc3339()),
            current_fingerprint: due.next_fire_at.to_rfc3339(),
        };
        let decision = evaluate_wake_gate(&gate_input, jev).await;
        if !matches!(decision, WakeGateDecision::WakeMainAgent { .. }) {
            if let WakeGateDecision::RecordToBrief { summary } = &decision {
                scheduler.enqueue_look_around_suggestion(
                    bot,
                    &profile.config.name,
                    format!("[简报] {}", due.title),
                    scheduler.secrets.redact_output(summary),
                    None,
                )?;
            }
            return Ok(HeadlessBotRunOutcome::SkippedByWakeGate { decision });
        }
    }
    // 2. 只使用工具执行结束后的最终回复；待审动作单独交付，不能报告已执行
    let run = HeadlessSession::new(
        scheduler,
        profile,
        due.kind,
        Some(id.clone()),
        llm,
        launch,
        cwd,
    )?;
    let sid = run.sid.clone();
    let reply = run.prompt(scheduler.secrets.redact_output(&prompt)).await?;
    let clean = scheduler.secrets.redact_output(&reply);
    let ids: Vec<_> = scheduler
        .inbox
        .bot_actions(bot)?
        .into_iter()
        .filter(|(item, action)| {
            item.session_id.as_deref() == Some(&sid) || action.routine.as_ref() == Some(id)
        })
        .map(|(item, _)| item.id)
        .collect();
    if !ids.is_empty() {
        return Ok(HeadlessBotRunOutcome::AwaitingApproval { ids });
    }
    // 3. 校验模型等待期间的配置与记忆；记忆整理和用户的笔记操作共用锁
    let _lock = if due.kind == AutomationKind::MemoryUpkeep {
        Some(super::bot_store::lock_profile(&profile.dir, ".self.lock")?)
    } else {
        None
    };
    let current = scheduler
        .bots
        .load_bot(bot)?
        .ok_or_else(|| anyhow::anyhow!("Bot 已移除"))?;
    ensure!(
        current.config == profile.config,
        "Bot 配置已变化，未提交旧计划结果"
    );
    let outcome = match due.kind {
        AutomationKind::LookAround => {
            let suggested = !clean.eq_ignore_ascii_case("NO_ISSUES");
            if suggested {
                scheduler.enqueue_look_around_suggestion(
                    bot,
                    &profile.config.name,
                    format!("只读巡检发现：{}", due.title),
                    clean.clone(),
                    Some(format!(
                        "根据巡检发现处理以下问题：\n{}",
                        clean.chars().take(400).collect::<String>()
                    )),
                )?;
            }
            HeadlessBotRunOutcome::LookAroundCompleted {
                suggested_to_inbox: suggested,
                summary: clean,
            }
        }
        AutomationKind::MemoryUpkeep => {
            ensure!(
                current.memory == profile.memory,
                "记忆已变化，未覆盖最新内容"
            );
            let backed_up = scheduler
                .bots
                .update_memory_with_backup(bot, &clean, 10)?
                .is_some();
            HeadlessBotRunOutcome::MemoryUpkeepCompleted {
                backed_up,
                memory_chars: clean.chars().count(),
            }
        }
        AutomationKind::Routine => HeadlessBotRunOutcome::RoutineCompleted { summary: clean },
    };
    scheduler.complete_plan(current.config, id, Utc::now())?;
    Ok(outcome)
}

/// 面向外部通道（如微信 `@<bot_id> <任务>`）执行单轮无头 Bot 对话，不改写 `bot.json` 自动化清单。
///
/// 参数:
/// - `scheduler`: Personal Agent 调度协调器
/// - `bot_id`: 目标 Bot 标识
/// - `prompt`: 用户从外部通道发来的消息正文
/// - `llm`: 底层流式 LLM 客户端
/// - `launch`: 内核配置
/// - `cwd`: 执行工作目录
///
/// 返回:
/// - 脱敏后的模型最终回复文本
pub async fn run_headless_bot_prompt(
    scheduler: &BotRuntimeScheduler,
    bot_id: &str,
    prompt: String,
    llm: Arc<dyn LlmClient>,
    launch: BuiltinLaunchConfig,
    cwd: String,
) -> Result<String> {
    let Some(profile) = scheduler.bots.load_bot(bot_id)? else {
        bail!("未找到 Bot `{bot_id}`");
    };
    let session = HeadlessSession::new(
        scheduler,
        &profile,
        AutomationKind::Routine,
        Some("channel_direct".into()),
        llm,
        launch,
        &cwd,
    )?;
    Ok(scheduler
        .secrets
        .redact_output(&session.prompt(prompt).await?))
}

/// 【个人助手】【计划指令】从档案和有效计划读取任务指令与预筛标志，缺少原请求时拒绝推测。
fn build_automation_prompt(profile: &BotProfile, due: &UpNextItem) -> Result<(String, bool)> {
    Ok(match due.kind {
        AutomationKind::LookAround => (
            "Perform a concise, strictly read-only workspace inspection based on your SOUL and MEMORY. \
             If you find actionable issues, summarize them concisely for human review; \
             if nothing needs attention, reply exactly `NO_ISSUES`."
                .to_owned(),
            true,
        ),
        AutomationKind::MemoryUpkeep => (
            format!(
                "Consolidate and deduplicate the following MEMORY.md into a cleaner, concise Markdown document. \
                 Do not invoke any tools and never include secrets or tokens. Return only the updated MEMORY.md content.\n\n{}",
                super::redact_secrets(&profile.memory)
            ),
            false,
        ),
        AutomationKind::Routine => {
            let spec = profile.config.automations.iter()
                .find(|spec| spec.id == due.automation_id && spec.enabled)
                .ok_or_else(|| anyhow::anyhow!("计划不存在或已停用"))?;
            ensure!(!spec.prompt.trim().is_empty(), "计划指令为空");
            (spec.prompt.clone(), spec.use_wake_gate)
        }
    })
}
