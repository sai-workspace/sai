//! 【Personal Agent】【会话 Bot 绑定】负责将指定 Bot 档案（`SOUL.md`、`MEMORY.md`、`skills/*.md`）
//! 装配为受控人设提示词，并将对应的 [`BotExecutionGuard`] 与权限模式实时挂载到 [`BuiltinSession`]。

use std::sync::Arc;

use anyhow::{Result, bail};

use crate::kernel::agent::BuiltinSession;
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::session::SessionEntryKind;
use crate::kernel::tools::ToolRegistry;

use super::automations::AutomationKind;
use super::bot_store::BotProfile;
use super::coordinator::{build_coordinator_system_instructions, build_coordinator_tool_policy};
use super::policy::BotPermissionMode;
use super::scheduler::BotRuntimeScheduler;
use super::secrets::redact_secrets;

/// 单个 Bot 技能文件注入人设的最大字符数上限，避免超大技能挤占上下文窗口。
const MAX_BOT_SKILL_CHARS: usize = 6_000;
/// Bot 整段人设提示词总字符上限。
const MAX_BOT_PERSONA_CHARS: usize = 24_000;

/// 将 [`BotPermissionMode`] 映射为内置内核会话的基础 [`ExecutionMode`]。
///
/// 参数:
/// - `mode`: Bot 权限模式
///
/// 返回:
/// - 对应的内置会话执行模式（注意不可逆动作与 Egress 仍由 `BotExecutionGuard` 二次硬把关）
pub const fn map_bot_permission_to_execution_mode(mode: BotPermissionMode) -> ExecutionMode {
    match mode {
        BotPermissionMode::ReadOnly => ExecutionMode::Plan,
        BotPermissionMode::Ask => ExecutionMode::Default,
        BotPermissionMode::AcceptEdits => ExecutionMode::AcceptEdits,
        BotPermissionMode::FullAccess => ExecutionMode::Yolo,
    }
}

/// 【个人助手】【同步权限】接收绑定会话、当前档案和工具注册表，更新运行权限和工具可见性，保留任务和历史。
pub fn sync_bot_permission(
    session: &mut BuiltinSession,
    profile: &BotProfile,
    tools: &ToolRegistry,
) {
    // 1. 保留原有任务归属、工作区和临时授权，切换模式不触发会话重建
    let mode = profile.config.permission_mode;
    if let Some(bound) = session.bot_guard.as_mut() {
        Arc::make_mut(bound).policy.mode = mode;
    }
    session.mode = map_bot_permission_to_execution_mode(mode);
    // 2. 每次从未绑定 Bot 的策略重新计算，避免只读模式的禁用项遗留在 Full 中
    let base = session.base_tool_policy.get_or_insert_with(|| session.tool_policy.clone());
    session.tool_policy = build_coordinator_tool_policy(base, &profile.config);
    session.rebuild_tool_router(tools);
}

/// 由 Bot 目录下的 `SOUL.md`、`MEMORY.md` 与 `skills/*.md` 组装脱敏后的专属系统提示词片段。
///
/// 参数:
/// - `profile`: 已从磁盘加载的 [`BotProfile`]
///
/// 返回:
/// - 结构化 `<personal-bot>` 提示词文本（已执行凭据模式脱敏与长度截断）
pub fn build_bot_persona_prompt(profile: &BotProfile) -> String {
    let mut parts = Vec::new();
    parts.push(format!(
        "<personal-bot id=\"{}\" name=\"{}\" permission_mode=\"{:?}\" role_mode=\"{:?}\">",
        profile.config.id,
        profile.config.name,
        profile.config.permission_mode,
        profile.config.role_mode
    ));
    if !profile.config.description.trim().is_empty() {
        parts.push(format!(
            "Description: {}",
            redact_secrets(profile.config.description.trim())
        ));
    }
    if !profile.soul.trim().is_empty() {
        parts.push(format!(
            "## SOUL\n{}",
            redact_secrets(profile.soul.trim())
        ));
    }
    if !profile.memory.trim().is_empty() {
        parts.push(format!(
            "## MEMORY\n{}",
            redact_secrets(profile.memory.trim())
        ));
    }

    // 1. 加载该 Bot 专属 skills/*.md 文件（按文件名排序，跳过高危敏感文件名）
    let skills_dir = profile.dir.join("skills");
    if skills_dir.is_dir()
        && let Ok(entries) = std::fs::read_dir(&skills_dir)
    {
        let mut files: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension().and_then(|s| s.to_str()) == Some("md")
                    && !super::bot_import::is_sensitive_filename(p)
            })
            .collect();
        files.sort();
        for skill_path in files {
            if let Ok(raw) = std::fs::read_to_string(&skill_path) {
                let clean = redact_secrets(raw.trim());
                if clean.is_empty() {
                    continue;
                }
                let clipped: String = clean.chars().take(MAX_BOT_SKILL_CHARS).collect();
                let fname = skill_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("skill.md");
                parts.push(format!("## SKILL ({fname})\n{clipped}"));
            }
        }
    }

    let coord = build_coordinator_system_instructions(profile);
    if !coord.is_empty() {
        parts.push(coord);
    }

    parts.push("</personal-bot>".to_owned());
    let joined = parts.join("\n\n");
    joined.chars().take(MAX_BOT_PERSONA_CHARS).collect()
}

/// 将指定 Bot（或解绑 `None`）实时应用到 [`BuiltinSession`] 上。
///
/// 参数:
/// - `session`: 目标内置会话可变引用
/// - `scheduler`: Personal Agent 调度协调器（提供 BotStore / InboxStore / SecretsBroker）
/// - `bot_id`: 目标 Bot ID；为空或 `None` 表示解绑并恢复普通交互会话
/// - `kind`: 自动化运行类型（交互对话传 `AutomationKind::Routine`）
/// - `routine_id`: 可选例行任务标识
/// - `unattended`: 是否无人值守后台运行（前台对话传 `false`，后台定时传 `true`）
///
/// 返回:
/// - 绑定成功时返回 `Ok(Some(BotProfile))`，解绑返回 `Ok(None)`
pub fn apply_bot_to_session(
    session: &mut BuiltinSession,
    scheduler: &BotRuntimeScheduler,
    bot_id: Option<&str>,
    kind: AutomationKind,
    routine_id: Option<String>,
    unattended: bool,
) -> Result<Option<BotProfile>> {
    let default_tools = ToolRegistry::default_coding_tools();
    apply_bot_to_session_with_tools(
        session,
        scheduler,
        bot_id,
        kind,
        routine_id,
        unattended,
        &default_tools,
    )
}

/// 将指定 Bot（或解绑 `None`）实时应用到 [`BuiltinSession`] 上，并使用宿主完整 [`ToolRegistry`]
/// 重建协调器分权工具路由器（仅自禁主会话重型工具，绝不影响下派 Worker）。
///
/// 参数:
/// - `session`: 目标内置会话可变引用
/// - `scheduler`: Personal Agent 调度协调器
/// - `bot_id`: 目标 Bot ID；为空或 `None` 表示解绑并恢复原有基础工具策略
/// - `kind`: 自动化运行类型
/// - `routine_id`: 可选例行任务标识
/// - `unattended`: 是否无人值守后台运行
/// - `tools`: 宿主完整工具注册表（用于重建 `ToolRouter`）
///
/// 返回:
/// - 绑定成功返回 `Ok(Some(BotProfile))`，解绑返回 `Ok(None)`
pub fn apply_bot_to_session_with_tools(
    session: &mut BuiltinSession,
    scheduler: &BotRuntimeScheduler,
    bot_id: Option<&str>,
    kind: AutomationKind,
    routine_id: Option<String>,
    unattended: bool,
    tools: &ToolRegistry,
) -> Result<Option<BotProfile>> {
    let target = bot_id.map(str::trim).filter(|s| !s.is_empty());

    // 1. 解绑逻辑：清除安全守卫、人设并恢复绑定前的基础工具策略
    let Some(id) = target else {
        let had_active_bot =
            session.active_bot_id.is_some() || has_active_bot_binding_in_tree(&session.tree);
        session.active_bot_id = None;
        session.bot_persona_prompt = None;
        session.bot_guard = None;
        if let Some(base) = session.base_tool_policy.take() {
            session.tool_policy = base;
            session.rebuild_tool_router(tools);
        }
        if session.tree.entries.is_empty() {
            session.frozen_system_prompt = None;
        } else if had_active_bot {
            let msg = crate::kernel::adapter_prompt_inspect::build_user_llm_message(
                "<runtime-context kind=\"personal-bot\">\nPersonal Bot binding cleared. Return to normal assistant mode.\n</runtime-context>".into(),
                Vec::new(),
            );
            session.tree.append(SessionEntryKind::Message { message: msg });
        }
        return Ok(None);
    };

    // 2. 加载 Bot 档案并校验启用状态（无人值守任务拒绝运行已停用 Bot）
    let Some(profile) = scheduler.bots.load_bot(id)? else {
        bail!("未找到 Bot `{id}`，无法绑定会话");
    };
    if unattended && !profile.config.enabled {
        bail!("Bot `{id}` 当前已停用，跳过后台执行");
    }

    // 3. 构建并挂载运行时安全守卫、人设提示词与协调器分权工具策略（selfDeny 仅作用于当前 Bot 主会话）
    let guard = scheduler.build_guard_for_run(&profile, kind, routine_id, unattended);
    let persona = build_bot_persona_prompt(&profile);
    sync_bot_permission(session, &profile, tools);
    session.active_bot_id = Some(profile.config.id.clone());
    session.bot_guard = Some(Arc::new(guard));
    session.bot_persona_prompt = Some(persona.clone());

    // 4. 空会话直接刷新冻结前缀；已有历史仅在当前激活路径尚未生效同一份人设时追加增量，避免恢复/重启重复注入
    if session.tree.entries.is_empty() {
        session.frozen_system_prompt = None;
    } else if !is_same_bot_persona_already_active(&session.tree, &persona) {
        let msg = crate::kernel::adapter_prompt_inspect::build_user_llm_message(
            format!(
                "<runtime-context kind=\"personal-bot\">\nActive Personal Bot switched to `{}` ({}, role_mode={:?}). Follow the persona, memory, and policies below:\n{}\n</runtime-context>",
                profile.config.name, profile.config.id, profile.config.role_mode, persona
            ),
            Vec::new(),
        );
        session.tree.append(SessionEntryKind::Message { message: msg });
    }

    Ok(Some(profile))
}

/// 检查当前激活路径上最近生效的 Bot 人设是否已与 `persona` 完全一致，
/// 防止守护进程重启或历史会话恢复时重复追加相同 `<runtime-context>`。
///
/// 参数:
/// - `tree`: 当前会话树
/// - `persona`: 最新装配的 `<personal-bot ...>...</personal-bot>` 文本
///
/// 返回:
/// - 若已生效同一份人设返回 `true`
fn is_same_bot_persona_already_active(
    tree: &crate::kernel::session::SessionTree,
    persona: &str,
) -> bool {
    let path = tree.path_to_leaf();
    // 1. 先倒序检查最近一次显式 Bot 切换/解绑增量节点
    for entry in path.iter().rev() {
        if let SessionEntryKind::Message {
            message: crate::kernel::ai::LlmMessage::User { content, .. },
        } = &entry.kind
        {
            let text = content
                .iter()
                .filter_map(|b| match b {
                    crate::kernel::ai::ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let trimmed = text.trim_start();
            if trimmed.starts_with("<runtime-context") {
                if trimmed.contains("Personal Bot binding cleared.") {
                    return false;
                }
                if trimmed.contains("Active Personal Bot switched to ") {
                    return trimmed.contains(persona);
                }
            }
        }
    }
    // 2. 若无显式切换增量，则检查首轮冻结系统提示词快照是否已内嵌同一份人设
    for entry in path.iter().rev() {
        if let SessionEntryKind::SystemPromptSnapshot { text, .. } = &entry.kind {
            return text.contains(persona);
        }
    }
    false
}

/// 判断当前激活路径上是否存在尚未解绑的 Bot 绑定记录。
fn has_active_bot_binding_in_tree(tree: &crate::kernel::session::SessionTree) -> bool {
    let path = tree.path_to_leaf();
    for entry in path.iter().rev() {
        match &entry.kind {
            SessionEntryKind::Message {
                message: crate::kernel::ai::LlmMessage::User { content, .. },
            } => {
                let text = content
                    .iter()
                    .filter_map(|b| match b {
                        crate::kernel::ai::ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let trimmed = text.trim_start();
                if trimmed.starts_with("<runtime-context") {
                    if trimmed.contains("Personal Bot binding cleared.") {
                        return false;
                    }
                    if trimmed.contains("Active Personal Bot switched to ") {
                        return true;
                    }
                }
            }
            SessionEntryKind::SystemPromptSnapshot { text, .. }
                if text.contains("<personal-bot ") =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}
