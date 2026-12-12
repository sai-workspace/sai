//! 【Personal Agent】【无头定时任务执行器】负责在后台拉起临时隔离 [`BuiltinSession`]，
//! 按强制 [`BotRunProfile`]（只读巡检 / 零工具记忆整理 / 例行任务）实际驱动 LLM 回合执行到期任务，
//! 并自动把巡检建议投递至 `Needs You`、把记忆整理脱敏备份落盘或记录执行完成时间。

use std::sync::Arc;

use anyhow::{Result, bail};
use chrono::Utc;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::acp::{AcpEvent, SessionUpdate};
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::adapter_host::AdapterHost;
use crate::kernel::adapter_prompt_inspect::build_user_llm_message;
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::loop_runner::{LoopRuntime, run_agent_turn};
use crate::kernel::agent::runtime_config::SharedRuntimeConfig;
use crate::kernel::agent::{BuiltinSession, QueuedPromptEntry, TurnQueues};
use crate::kernel::ai::LlmClient;
use crate::kernel::jev::JevEvaluator;
use crate::kernel::session::SessionTree;
use crate::kernel::session::compaction::CompactionSettings;
use crate::kernel::tools::ToolRegistry;
use crate::kernel::tools::background::{BackgroundTaskCompleted, BackgroundTaskManager};
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::tools::web::WebRuntime;

use super::automations::{AutomationKind, UpNextItem, WakeGateDecision};
use super::bot_store::BotProfile;
use super::scheduler::{BotRuntimeScheduler, WakeGateInput, evaluate_wake_gate};
use super::session_binding::apply_bot_to_session_with_tools;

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
    MemoryUpkeepCompleted { backed_up: bool, memory_chars: usize },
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
    mut launch: BuiltinLaunchConfig,
    cwd: String,
    jev: Option<&dyn JevEvaluator>,
) -> Result<HeadlessBotRunOutcome> {
    // 1. 加载目标 Bot 配置并校验启用态
    let Some(profile) = scheduler.bots.load_bot(&due.bot_id)? else {
        bail!("未找到 Bot `{}`，无法执行到期任务", due.bot_id);
    };
    if !profile.config.enabled {
        return Ok(HeadlessBotRunOutcome::SkippedDisabled {
            reason: format!("Bot `{}` 当前已停用", due.bot_id),
        });
    }

    // 2. 确定任务提示词与是否启用两级唤醒闸门
    let (task_prompt, use_wake_gate) = build_automation_prompt(&profile, due);
    if use_wake_gate && jev.is_some() {
        let gate_input = WakeGateInput {
            bot_id: profile.config.id.clone(),
            source: format!("schedule:{}", due.automation_id),
            summary: format!("{} | {}", due.title, task_prompt),
            previous_fingerprint: None,
            current_fingerprint: format!(
                "{}:{}",
                due.automation_id,
                due.next_fire_at.timestamp()
            ),
        };
        let decision = evaluate_wake_gate(&gate_input, jev).await;
        match &decision {
            WakeGateDecision::Ignore { .. } => {
                scheduler.mark_run_completed(&due.bot_id, &due.automation_id, Utc::now())?;
                return Ok(HeadlessBotRunOutcome::SkippedByWakeGate { decision });
            }
            WakeGateDecision::RecordToBrief { summary } => {
                let _ = scheduler.enqueue_look_around_suggestion(
                    &profile.config.id,
                    &profile.config.name,
                    format!("[简报] {}", due.title),
                    summary.clone(),
                    None,
                );
                scheduler.mark_run_completed(&due.bot_id, &due.automation_id, Utc::now())?;
                return Ok(HeadlessBotRunOutcome::SkippedByWakeGate { decision });
            }
            WakeGateDecision::WakeMainAgent { .. } => {}
        }
    }

    // 3. 构造临时隔离无头 BuiltinSession 并绑定强隔离 BotExecutionGuard（unattended = true）
    launch.ephemeral = true;
    let config = SharedRuntimeConfig::new(launch.clone());
    let tools = Arc::new(ToolRegistry::coding_tools_with_im(
        launch.im_runtime.is_some(),
    ));
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<AcpEvent>();
    let (bg_tx, _bg_rx) = mpsc::unbounded_channel::<BackgroundTaskCompleted>();
    let host = Arc::new(AdapterHost::new(event_tx.clone()));
    let web_runtime = launch
        .web_runtime
        .clone()
        .unwrap_or_else(|| Arc::new(WebRuntime::from_shared_config(config.clone())));

    let (model, thinking) = config.with_registry(|reg| {
        let m = reg.default_model();
        let t = m.clamp_thinking(reg.default_thinking());
        (m, t)
    });

    let tree = SessionTree::new(cwd.clone(), None);
    let mut sess = BuiltinSession::with_runtime_policy(
        tree,
        None,
        cwd,
        model,
        thinking,
        ExecutionMode::Default,
        &tools,
        config.tool_policy(),
        config.skill_policy(),
        false,
        false,
    );
    apply_bot_to_session_with_tools(
        &mut sess,
        scheduler,
        Some(&profile.config.id),
        due.kind,
        Some(due.automation_id.clone()),
        true,
        &tools,
    )?;
    // 后台无头自动化回合不触发自动命名标题旁路请求，避免额外网络与 Token 开销
    sess.auto_title_attempted = true;

    let runtime = LoopRuntime {
        llm,
        tools,
        host,
        file_locks: Arc::new(FileLockTable::default()),
        background_tasks: BackgroundTaskManager::new(event_tx.clone(), bg_tx),
        store: None,
        event_tx,
        extra_env: Vec::new(),
        compaction: CompactionSettings::default(),
        config,
        jev_evaluator: None,
        memories_dir: launch
            .memories_dir
            .unwrap_or_else(crate::paths::kernel_memories_dir),
        worker_bridge: launch.worker_bridge,
        web_runtime,
        im_runtime: launch.im_runtime,
        worker_depth: 0,
    };

    // 4. 运行单轮无头 Agent 回合并收集模型最终文本输出
    let sess_arc = Arc::new(AsyncMutex::new(sess));
    let entry = QueuedPromptEntry {
        prompt_id: 1,
        message: build_user_llm_message(task_prompt, Vec::new()),
    };
    let queues = Arc::new(TurnQueues::default());
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    run_agent_turn(runtime, sess_arc, entry, queues, cancel_rx).await;

    let mut reply = String::new();
    while let Ok(ev) = event_rx.try_recv() {
        if let AcpEvent::Update {
            update: SessionUpdate::AgentMessageChunk(chunk),
            ..
        } = ev
        {
            reply.push_str(&chunk);
        }
    }
    let clean_reply = scheduler.secrets.redact_output(reply.trim());
    let completed_at = Utc::now();

    // 5. 按任务类型结算结果并更新完成时间戳
    match due.kind {
        AutomationKind::LookAround => {
            let no_issue = clean_reply.is_empty()
                || clean_reply.eq_ignore_ascii_case("NO_ISSUES")
                || clean_reply.contains("NO_ISSUES");
            let suggested = if !no_issue {
                scheduler.enqueue_look_around_suggestion(
                    &profile.config.id,
                    &profile.config.name,
                    format!("只读巡检发现：{}", due.title),
                    clean_reply.clone(),
                    Some(format!(
                        "根据巡检发现处理以下问题：\n{}",
                        clean_reply.chars().take(400).collect::<String>()
                    )),
                )?;
                true
            } else {
                false
            };
            scheduler.mark_run_completed(&due.bot_id, &due.automation_id, completed_at)?;
            Ok(HeadlessBotRunOutcome::LookAroundCompleted {
                suggested_to_inbox: suggested,
                summary: clean_reply,
            })
        }
        AutomationKind::MemoryUpkeep => {
            let backed_up = if !clean_reply.is_empty() {
                scheduler.apply_memory_upkeep_result(&due.bot_id, &clean_reply, completed_at)?
            } else {
                scheduler.mark_run_completed(&due.bot_id, &due.automation_id, completed_at)?;
                false
            };
            Ok(HeadlessBotRunOutcome::MemoryUpkeepCompleted {
                backed_up,
                memory_chars: clean_reply.chars().count(),
            })
        }
        AutomationKind::Routine => {
            scheduler.mark_run_completed(&due.bot_id, &due.automation_id, completed_at)?;
            Ok(HeadlessBotRunOutcome::RoutineCompleted {
                summary: clean_reply,
            })
        }
    }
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
    mut launch: BuiltinLaunchConfig,
    cwd: String,
) -> Result<String> {
    let Some(profile) = scheduler.bots.load_bot(bot_id)? else {
        bail!("未找到 Bot `{bot_id}`");
    };
    if !profile.config.enabled {
        bail!("Bot `{bot_id}` 当前已停用");
    }
    launch.ephemeral = true;
    let config = SharedRuntimeConfig::new(launch.clone());
    let tools = Arc::new(ToolRegistry::coding_tools_with_im(
        launch.im_runtime.is_some(),
    ));
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<AcpEvent>();
    let (bg_tx, _bg_rx) = mpsc::unbounded_channel::<BackgroundTaskCompleted>();
    let host = Arc::new(AdapterHost::new(event_tx.clone()));
    let web_runtime = launch
        .web_runtime
        .clone()
        .unwrap_or_else(|| Arc::new(WebRuntime::from_shared_config(config.clone())));
    let (model, thinking) = config.with_registry(|reg| {
        let m = reg.default_model();
        let t = m.clamp_thinking(reg.default_thinking());
        (m, t)
    });
    let tree = SessionTree::new(cwd.clone(), None);
    let mut sess = BuiltinSession::with_runtime_policy(
        tree,
        None,
        cwd,
        model,
        thinking,
        ExecutionMode::Default,
        &tools,
        config.tool_policy(),
        config.skill_policy(),
        false,
        false,
    );
    apply_bot_to_session_with_tools(
        &mut sess,
        scheduler,
        Some(&profile.config.id),
        AutomationKind::Routine,
        Some("channel_direct".into()),
        true,
        &tools,
    )?;
    sess.auto_title_attempted = true;

    let runtime = LoopRuntime {
        llm,
        tools,
        host,
        file_locks: Arc::new(FileLockTable::default()),
        background_tasks: BackgroundTaskManager::new(event_tx.clone(), bg_tx),
        store: None,
        event_tx,
        extra_env: Vec::new(),
        compaction: CompactionSettings::default(),
        config,
        jev_evaluator: None,
        memories_dir: launch
            .memories_dir
            .unwrap_or_else(crate::paths::kernel_memories_dir),
        worker_bridge: launch.worker_bridge,
        web_runtime,
        im_runtime: launch.im_runtime,
        worker_depth: 0,
    };
    let sess_arc = Arc::new(AsyncMutex::new(sess));
    let entry = QueuedPromptEntry {
        prompt_id: 1,
        message: build_user_llm_message(prompt, Vec::new()),
    };
    let queues = Arc::new(TurnQueues::default());
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    run_agent_turn(runtime, sess_arc, entry, queues, cancel_rx).await;

    let mut reply = String::new();
    while let Ok(ev) = event_rx.try_recv() {
        if let AcpEvent::Update {
            update: SessionUpdate::AgentMessageChunk(chunk),
            ..
        } = ev
        {
            reply.push_str(&chunk);
        }
    }
    Ok(scheduler.secrets.redact_output(reply.trim()))
}

fn build_automation_prompt(profile: &BotProfile, due: &UpNextItem) -> (String, bool) {
    match due.kind {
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
                profile.memory
            ),
            false,
        ),
        AutomationKind::Routine => {
            if let Some(spec) = profile
                .config
                .automations
                .iter()
                .find(|a| a.id == due.automation_id)
            {
                (spec.prompt.clone(), spec.use_wake_gate)
            } else {
                (format!("Execute scheduled routine: {}", due.title), true)
            }
        }
    }
}
