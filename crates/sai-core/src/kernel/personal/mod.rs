//! 【内置内核】【Personal Agent 底座】提供本地优先、安全可控的个人代理核心原语：
//! - `bot_store`: Bot-as-a-Folder 持久化存储（`bot.json` / `SOUL.md` / `MEMORY.md` + 备份回滚）
//! - `bot_import`: OpenClaw / Hermes / Markdown 目录安全导入与自动脱敏
//! - `policy`: 声明式权限策略、不可逆动作硬门禁、作用域授权、`BotRunProfile` 硬隔离与 Egress 出站域名门禁
//! - `secrets`: 独立 0600 密钥保险库（SecretsBroker）与输出实时脱敏
//! - `inbox`: 全局 `Needs You` 异步审批/提问/只读建议收件箱
//! - `automations`: `Up Next` 调度模型、唤醒补跑计算与两级唤醒闸门（`Jev` 预筛契约）
//! - `guard` / `scheduler` / `runner` / `channel`: 工具级运行时守卫、后台调度与外部通道抽象

mod action_policy;
mod approval_resume;
pub mod approvals;
pub mod automations;
pub mod bot_import;
pub mod bot_store;
pub mod channel;
pub mod coordinator;
pub mod execution;
pub mod guard;
pub mod headless_exec;
mod headless_session;
pub mod inbox;
pub mod items;
pub mod policy;
pub mod preferences;
pub mod runner;
pub mod scheduler;
pub mod secrets;
mod self_notes;
pub(crate) mod self_profile;
pub mod session_binding;
pub(crate) mod worker_access;
pub mod worker_protocol;
pub(crate) mod worker_quota;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_approvals;
#[cfg(test)]
mod tests_bash;
#[cfg(test)]
mod tests_coordinator;
#[cfg(test)]
mod tests_e2e_bot;
#[cfg(test)]
mod tests_execution;
#[cfg(test)]
mod tests_runtime;
#[cfg(test)]
mod tests_self;
#[cfg(test)]
mod tests_self_e2e;

pub use approval_resume::ApprovalBatch;
pub use automations::{
    AutomationKind, AutomationSpec, BotScheduleInput, LookAroundConfig, MemoryUpkeepConfig,
    ScheduleSpec, UpNextItem, WakeGateDecision, compute_next_fire, list_up_next,
};
pub use bot_import::{
    BotImportPlan, ImportSourceKind, execute_bot_import, is_sensitive_filename, plan_bot_import,
};
pub use bot_store::{
    BotConfig, BotMemoryBackup, BotProfile, BotRoleMode, BotStore, sanitize_bot_id,
};
pub use channel::{
    ChannelAdapter, ChannelApproveScope, ChannelDeliveryReceipt, ChannelFuture,
    ChannelInboundAction, ChannelKind, execute_channel_action, format_needs_you_card,
    parse_channel_inbox_command, short_inbox_id,
};
pub use coordinator::{
    COORDINATOR_DEFAULT_SELF_DENY, build_coordinator_system_instructions,
    build_coordinator_tool_policy, effective_coordinator_self_deny, format_active_workers_ledger,
    format_pre_compaction_memory_note, format_worker_event_wakeup,
};
pub use execution::{RunReceipt, RunStatus};
pub use guard::{BotExecutionGuard, BotPreflightOutcome};
pub use headless_exec::{
    HeadlessBotRunOutcome, run_headless_bot_automation, run_headless_bot_prompt,
};
pub use inbox::{
    InboxOption, InboxResolution, InboxResolutionKind, InboxStore, NeedsYouItem, NeedsYouKind,
    NeedsYouStatus,
};
pub use policy::{
    BotPermissionMode, BotRunProfile, EgressPolicy, GrantScope, IrreversibleAction, PolicyAction,
    PolicyDecision, PolicyEngine, PolicyRule, ScopedGrant, ToolCheckRequest,
};
pub use runner::{PersonalRunnerHandle, PersonalRuntimeEvent, spawn_personal_scheduler_loop};
pub use scheduler::{
    BotRuntimeScheduler, WakeGateInput, deterministic_wake_precheck, evaluate_wake_gate,
    is_sleeping_goal_due,
};
pub use secrets::{SecretsBroker, redact_secrets, redact_with_extra_values};
pub use session_binding::{
    apply_bot_to_session, apply_bot_to_session_with_tools, build_bot_persona_prompt,
    map_bot_permission_to_execution_mode,
};
pub use worker_protocol::{
    ENV_SAI_BOT_ID, ENV_SAI_WORKER_ID, ENV_SAI_WORKER_NAME, WORKER_PROTOCOL_PREFIX,
    build_worker_protocol_instruction, extract_bot_id_from_session_key,
};
