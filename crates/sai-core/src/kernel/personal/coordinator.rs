//! 【Personal Agent】【协调器模式护栏与事件协议】为常驻个人 Bot 提供分权工具策略
//! （`selfDeny` 仅约束 Bot 主会话，绝不传染给下派 Worker）、非阻塞协调指令模板、
//! 实时 `<active-workers>` / `<live-sessions>` 活账本渲染、`<worker-event>` 唤醒报文
//! 以及上下文压缩前静默 Memory Flush 摘要格式。

use crate::kernel::tools::exposure::{ToolMode, ToolPolicyConfig};
use crate::worker::{LiveSessionBrief, WorkerSummary};

use super::bot_store::{BotConfig, BotProfile, BotRoleMode};
use super::secrets::redact_secrets;

/// 【子代理】【进度摘要】按计划列表返回脱敏的当前步骤，无计划时不产生通知或额外模型请求。
pub fn plan_progress(items: &[crate::acp::PlanItem]) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let done = items.iter().filter(|i| i.status == "completed").count();
    let current = items
        .iter()
        .find(|i| i.status == "in_progress")
        .map(|i| i.content.as_str())
        .unwrap_or_default();
    let clean = redact_secrets(current)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    Some(
        format!(
            "{}/{} {}",
            done,
            items.len(),
            clean.chars().take(160).collect::<String>()
        )
        .trim()
        .to_owned(),
    )
}

/// 协调器模式下 Bot 主会话默认自禁工具集合（保留快速 Bash，写盘操作优先委派给 Worker）。
pub const COORDINATOR_DEFAULT_SELF_DENY: &[&str] = &["shell", "write", "edit", "apply_patch"];

/// 解析指定 Bot 在协调器模式下生效的自禁工具名列表。
///
/// 参数:
/// - `config`: 目标 Bot 配置
///
/// 返回:
/// - 小写规范化后的自禁工具名集合；`Direct` 模式返回空列表
pub fn effective_coordinator_self_deny(config: &BotConfig) -> Vec<String> {
    if config.role_mode != BotRoleMode::Coordinator {
        return Vec::new();
    }
    if !config.coordinator_self_deny.is_empty() {
        return config
            .coordinator_self_deny
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
    }
    if matches!(
        config.permission_mode,
        super::BotPermissionMode::AcceptEdits | super::BotPermissionMode::FullAccess
    ) {
        return vec!["shell".into()];
    }
    COORDINATOR_DEFAULT_SELF_DENY
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

/// 基于基础工具策略构造绑定指定 Bot 后的主会话工具策略（仅作用于 Bot 自身会话，不影响 Worker）。
///
/// 参数:
/// - `base`: 会话原有的基础 `ToolPolicyConfig`
/// - `config`: 目标 Bot 配置
///
/// 返回:
/// - 合并了 `selfDeny` 与常驻 `worker` 直连暴露的 `ToolPolicyConfig`
pub fn build_coordinator_tool_policy(
    base: &ToolPolicyConfig,
    config: &BotConfig,
) -> ToolPolicyConfig {
    let mut policy = base.clone();
    for tool in ["bot_self", "bot_items"] {
        if !policy.direct_only_tools.iter().any(|name| name == tool) {
            policy.direct_only_tools.push(tool.into());
        }
    }

    // 1. 无论 Coordinator 还是 Direct 模式，均将 `worker` 提升为顶层直连暴露以消除检索延迟
    if !policy
        .force_direct
        .iter()
        .any(|name| name.eq_ignore_ascii_case("worker"))
    {
        policy.force_direct.push("worker".to_owned());
    }
    policy
        .force_deferred
        .retain(|name| !name.eq_ignore_ascii_case("worker"));

    // 2. Coordinator 模式下切换为 Direct 暴露面并注入自禁黑名单（防止经 Code Mode exec 绕过或长耗时阻塞）
    if config.role_mode == BotRoleMode::Coordinator {
        policy.mode = ToolMode::Direct;
        for tool in effective_coordinator_self_deny(config) {
            if !policy
                .deny_tools
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&tool))
            {
                policy.deny_tools.push(tool.clone());
            }
            policy
                .force_direct
                .retain(|existing| !existing.eq_ignore_ascii_case(&tool));
        }
    }

    policy
}

/// 组装协调器模式专属的非阻塞工作纪律提示词（仅在 `BotRoleMode::Coordinator` 下附加到人设末尾）。
///
/// 参数:
/// - `profile`: 已加载的 Bot 档案
///
/// 返回:
/// - 协调器行为约束提示词文本
pub fn build_coordinator_system_instructions(profile: &BotProfile) -> String {
    if profile.config.role_mode != BotRoleMode::Coordinator {
        return String::new();
    }
    format!(
        "## COORDINATOR RUNTIME DISCIPLINE\n\
You are running as an ALWAYS-ON NON-BLOCKING COORDINATOR BOT (`{}`).\n\
1. **Immediate Reply & Async Delegation**: Never block this main conversation on heavy coding, builds, tests, or multi-step research. For non-trivial work, call `worker` with `action: \"spawn\"` (or `action: \"send\"`) and `wait: false` (prefer `worktree: true` for code edits), then reply briefly. Handle small workspace edits directly when edit tools are available.\n\
2. **Never Wait Synchronously**: Do NOT call `worker(action=\"wait\")` or `wait: true` for long-running jobs. Background workers automatically push `<worker-event>` updates back into this session when they finish, fail, or need approval.\n\
3. **Session <-> Worker Switching (All Backends)**: Only when requested by the owner, use `worker(action=\"sessions\")` to discover active interactive sessions across backends (`builtin`, `agy`, `codex`, `claude`, etc.) in any state (`running`, `waiting_input`, `waiting_decision`, `error`). Use `worker(action=\"attach\", session_id=...)` to adopt any live session as a managed worker, `worker(action=\"send\"/\"status\"/\"cancel\")` to drive it, and `worker(action=\"detach\", target=...)` to release your own worker back into a standalone interactive session. Workers inherit the calling session permissions automatically. Manage the assigned task directly within policy. Do not request a second confirmation for an allowed operation.\n\
4. **Coordinate User & Workers**: Summarize worker results clearly without dumping raw logs. When a worker needs approval or input, the system presents one synchronized decision in this Bot chat, Needs You and WeChat. Relay the concise decision prompt here and continue only after the shared decision is resolved.\n\
5. **Local checks**: Prefer workspace file tools. Use Bash directly for local checks, scripts, pipelines and builds in the owner workspace. Keep simple commands together. The runtime enforces the active permissions. Do not poll, sleep or wait for long commands.\n\
6. **Approvals**: A queued operation has not run. The system will execute the exact request after approval. Continue independent work. Use the latest review receipt and current pending IDs over historical pending messages. A failed execution after approval is no longer pending. Never repeat a pending operation or treat chat text as authorization. Keep replies concise and omit execution traces.",
        profile.config.id
    )
}

/// 渲染当前 Bot 视角的实时 `<active-workers>` 与 `<live-sessions>` 活账本（供每轮增量注入，防止长会话压缩失忆）。
///
/// 参数:
/// - `workers`: 当前所属或可见的 Worker 快照列表
/// - `live_sessions`: 宿主当前在线的其他普通会话摘要
///
/// 返回:
/// - 结构化活账本 XML 文本；两者均为空时返回空字符串
pub fn format_active_workers_ledger(
    workers: &[WorkerSummary],
    live_sessions: &[LiveSessionBrief],
) -> String {
    if workers.is_empty() && live_sessions.is_empty() {
        return String::new();
    }
    let mut out = String::from("<coordinator-ledger>\n");
    if !workers.is_empty() {
        out.push_str("Active workers:\n");
        for w in workers.iter().take(16) {
            let role = w.role.as_deref().unwrap_or("general");
            let progress = w
                .progress
                .as_ref()
                .map(|s| format!(" progress={s}"))
                .unwrap_or_default();
            let wt = w
                .worktree_branch
                .as_deref()
                .map(|b| format!(" branch={b}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- {} ({}) status={} acp={} role={} turns={} cwd={}{}{progress}\n",
                w.worker_id, w.name, w.status, w.acp, role, w.turns_completed, w.cwd, wt
            ));
        }
    }
    if !live_sessions.is_empty() {
        out.push_str("Live sessions available for attach:\n");
        for s in live_sessions.iter().take(12) {
            let state = if !s.activity.trim().is_empty() {
                s.activity.as_str()
            } else if s.running {
                "running"
            } else {
                "waiting_input"
            };
            let title = if s.title.trim().is_empty() {
                "(untitled)"
            } else {
                s.title.trim()
            };
            let adopted_tag = match s.worker_id.as_deref() {
                Some(wid) => format!(" adopted_as={wid}"),
                None => String::new(),
            };
            let pending_tag = if s.pending_decisions > 0 {
                format!(" pending_decisions={}", s.pending_decisions)
            } else {
                String::new()
            };
            out.push_str(&format!(
                "- session_id={} backend={} state={}{} source={} cwd={} title={}{}\n",
                s.session_id, s.backend, state, pending_tag, s.source, s.cwd, title, adopted_tag
            ));
        }
    }
    out.push_str("</coordinator-ledger>");
    out
}

/// 将 Worker 完工、失败、中断或待审批事件格式化为注入 Bot 主会话的结构化 `<worker-event>` 报文。
///
/// 参数:
/// - `worker_id`: Worker 唯一短 ID（如 `w-1`）
/// - `name`: Worker 名称
/// - `kind`: 事件类型（`"completed"` / `"error"` / `"permission_requested"` / `"interrupted"`）
/// - `summary`: 核心结果或状态摘要
/// - `changed_files`: 可选改动文件列表
/// - `diff_stat`: 可选 Diff 统计摘要
/// - `artifact_path`: 可选完整输出落盘路径
/// - `recent_user_messages`: 用户直接接管该 Worker 时发送的近期人工消息列表（为空时省略该区段）
///
/// 返回:
/// - 已脱敏的 `<worker-event>` 文本
#[allow(clippy::too_many_arguments)]
pub fn format_worker_event_wakeup(
    worker_id: &str,
    name: &str,
    kind: &str,
    summary: &str,
    changed_files: &[String],
    diff_stat: Option<&str>,
    artifact_path: Option<&str>,
    recent_user_messages: &[String],
) -> String {
    let clean_summary = redact_secrets(summary.trim());
    let clipped: String = clean_summary.chars().take(2400).collect();
    let mut body = format!(
        "<worker-event worker_id=\"{}\" name=\"{}\" kind=\"{}\">\n",
        worker_id, name, kind
    );
    // 1. 若用户曾直接接管该 Worker 发言，先脱敏并附带近期人工消息，避免父 Bot 对任务转向产生疑惑
    let sanitized_user_msgs: Vec<String> = recent_user_messages
        .iter()
        .filter_map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            let single = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
            let redacted = redact_secrets(&single);
            let mut clipped_msg: String = redacted.chars().take(400).collect();
            if redacted.chars().count() > 400 {
                clipped_msg.push_str("...");
            }
            Some(clipped_msg)
        })
        .take(5)
        .collect();
    if !sanitized_user_msgs.is_empty() {
        body.push_str(
            "Recent direct user messages to this worker (the user directly intervened / took over):\n",
        );
        for msg in &sanitized_user_msgs {
            body.push_str(&format!("- {msg}\n"));
        }
    }
    if !clipped.is_empty() {
        body.push_str(&format!("Summary:\n{clipped}\n"));
    }
    if !changed_files.is_empty() {
        let preview: Vec<&str> = changed_files.iter().take(12).map(String::as_str).collect();
        body.push_str(&format!("Changed files: {}\n", preview.join(", ")));
    }
    if let Some(stat) = diff_stat.map(str::trim).filter(|s| !s.is_empty()) {
        body.push_str(&format!("Diff stat: {stat}\n"));
    }
    if let Some(path) = artifact_path.map(str::trim).filter(|s| !s.is_empty()) {
        body.push_str(&format!("Artifact: {path}\n"));
    }
    if sanitized_user_msgs.is_empty() {
        body.push_str(
            "Action: Synthesize a concise, actionable update for the user in your normal tone. \
Do not dump raw logs. If approval is needed, explain what the worker wants to do. The shared Bot approval card handles the decision, so never ask the user to open the Worker view.\n\
</worker-event>",
        );
    } else {
        body.push_str(
            "Action: Note that the user interacted directly with this worker (see recent direct user messages above); \
incorporate that context so any direction change makes sense, and synthesize a concise, actionable update for the user in your normal tone. \
Do not dump raw logs. If approval is needed, explain what the worker wants to do. The shared Bot approval card handles the decision, so never ask the user to open the Worker view.\n\
</worker-event>",
        );
    }
    body
}

/// 组装上下文压缩前落盘到 Bot 日记文件的精炼记忆快照（Pre-Compaction Memory Flush）。
///
/// 参数:
/// - `summary`: L2 压缩生成的检查点摘要
/// - `read_files`: 本阶段读取的关键文件列表
/// - `modified_files`: 本阶段修改的关键文件列表
///
/// 返回:
/// - 可直接追加到 `bots/<id>/memory/YYYY-MM-DD.md` 的 Markdown 片段
pub fn format_pre_compaction_memory_note(
    summary: &str,
    read_files: &[String],
    modified_files: &[String],
) -> String {
    let clean = redact_secrets(summary.trim());
    let clipped: String = clean.chars().take(2000).collect();
    let mut out = String::from("**Compaction Checkpoint Flush**\n");
    if !clipped.is_empty() {
        out.push_str(&clipped);
        out.push('\n');
    }
    if !modified_files.is_empty() {
        let list: Vec<&str> = modified_files.iter().take(12).map(String::as_str).collect();
        out.push_str(&format!("- Modified: {}\n", list.join(", ")));
    }
    if !read_files.is_empty() {
        let list: Vec<&str> = read_files.iter().take(10).map(String::as_str).collect();
        out.push_str(&format!("- Read: {}\n", list.join(", ")));
    }
    out
}
