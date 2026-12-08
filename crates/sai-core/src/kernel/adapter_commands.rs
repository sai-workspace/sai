//! 【内置内核】【斜杠命令处理器】处理内置内核专属斜杠指令（`/compact`、`/tree`、`/fork`、`/session`），
//! 并向前端回报命令补全清单与执行结果。

use std::sync::Arc;

use tokio::sync::{Mutex as AsyncMutex, watch};

use crate::acp::{AcpEvent, GoalCommandOp, SessionUpdate, SlashCommandInfo, ThreadGoalStatus};

use super::agent::BuiltinSession;
use super::agent::compaction_driver::{
    current_fixed_prefix_tokens, ensure_frozen_system_prompt,
};
use super::agent::jev_bridge::persist_tool_visibility;
use super::agent::loop_runner::{LoopRuntime, persist_entry_best_effort};
use super::agent::prompt::load_configured_instruction_file;
use super::context_budget::format_context_tokens;
use super::goal::split_goal_objective_and_budget;
use super::session::compaction::{CompactionRunContext, run_compaction_with_context};
use super::session::jsonl_store::JsonlSessionStore;
use super::session::{SessionEntryKind, estimate_fixed_prefix_tokens};
use super::tools::exposure::ToolMode;

/// 返回内置内核对外暴露的斜杠指令列表（用于补全提示）。
pub(super) fn kernel_slash_commands() -> Vec<SlashCommandInfo> {
    vec![
        SlashCommandInfo {
            name: "goal".into(),
            description: "长程自主目标管理 (/goal [目标 [--budget 500k]|edit|pause|resume|clear])"
                .into(),
        },
        SlashCommandInfo {
            name: "compact".into(),
            description: "手动压缩当前会话上下文（可选附带保留重点说明）".into(),
        },
        SlashCommandInfo {
            name: "tree".into(),
            description: "查看树状分支或跳转至历史节点 (/tree [节点ID前缀|root])".into(),
        },
        SlashCommandInfo {
            name: "fork".into(),
            description: "从当前或指定节点分叉出独立新会话 (/fork [节点ID前缀])".into(),
        },
        SlashCommandInfo {
            name: "session".into(),
            description: "查看当前内置会话统计、持久化路径与累计费用".into(),
        },
        SlashCommandInfo {
            name: "tools".into(),
            description: "查看当前工具暴露面（直通/延迟/已加载/Code Mode）与常驻 Cell 状态".into(),
        },
        SlashCommandInfo {
            name: "jev".into(),
            description: "查看或切换 Jev System One 语义路由与权限审计 (/jev [status|routing on/off|audit on/off])".into(),
        },
        SlashCommandInfo {
            name: "codemode".into(),
            description: "查看或切换 Code Mode 执行模式 (/codemode [status|off|on|only])".into(),
        },
        SlashCommandInfo {
            name: "skills".into(),
            description: "查看与管理技能暴露策略 (/skills [list|show|set|reset|default|reload])"
                .into(),
        },
        SlashCommandInfo {
            name: "memory".into(),
            description: "查看与管理跨会话持久记忆 (/memory [list|show|search|add|append|delete|dir])"
                .into(),
        },
    ]
}

/// 判断用户输入的文本是否命中内置内核专属斜杠命令。
pub(super) fn is_kernel_slash_command(text: &str) -> bool {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix('/') else {
        return false;
    };
    let cmd = rest.split_whitespace().next().unwrap_or("");
    matches!(
        cmd,
        "goal"
            | "compact"
            | "tree"
            | "fork"
            | "session"
            | "tools"
            | "jev"
            | "codemode"
            | "skills"
            | "memory"
    )
}

/// 【内置内核】【执行内核斜杠命令】处理 `/session`、`/tree`、`/fork`、`/compact` 并结算 `prompt_id`。
pub(super) async fn handle_kernel_slash_command(
    runtime: LoopRuntime,
    session: Arc<AsyncMutex<BuiltinSession>>,
    store: Option<JsonlSessionStore>,
    session_id: String,
    prompt_id: u64,
    raw_text: String,
) {
    let trimmed = raw_text.trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let arg = parts.next().map(str::trim).unwrap_or("");

    let reply = match cmd {
        "/session" => {
            let guard = session.lock().await;
            let base = guard.tree.stats_summary(guard.file_path.as_deref());
            let eff_thinking = guard.model.clamp_thinking(guard.thinking);
            let wire_preview = guard.model.thinking_wire_preview(eff_thinking);
            let base_prompt_summary = match runtime.base_prompt() {
                Some(custom) => format!("已自定义（{} 字符）", custom.chars().count()),
                None => "默认内置提示词".to_string(),
            };
            let instr_path = runtime.instruction_file();
            let instr = match instr_path.as_deref() {
                Some(cfg_path) => match load_configured_instruction_file(
                    cfg_path,
                    std::path::Path::new(&guard.cwd),
                ) {
                    Some((resolved, text)) => {
                        format!("`{}`（{} 字符）", resolved.display(), text.chars().count())
                    }
                    None => format!("`{}`（文件不存在或为空）", cfg_path.display()),
                },
                None => "未配置".to_string(),
            };
            let bg_summary = runtime.background_tasks.running_summary_for_session(&session_id);
            let goal_summary = match guard.tree.build_context().goal {
                Some(g) => {
                    let budget_s = g
                        .token_budget
                        .map(|b| format!(" / {}", format_context_tokens(b)))
                        .unwrap_or_default();
                    let preview: String = g.objective.lines().next().unwrap_or("").chars().take(48).collect();
                    format!(
                        "`{}`（{} tokens{budget_s} · {}s）· {preview}",
                        g.status.display_label(),
                        format_context_tokens(g.tokens_used),
                        g.time_used_seconds
                    )
                }
                None => "无".to_string(),
            };
            let eff_ctx = guard.model.effective_context_window();
            let ctx_summary = match guard.model.context_limit.filter(|&v| v > 0) {
                Some(_) if eff_ctx < guard.model.context_window => format!(
                    "`{}`（上限覆盖 · 模型容量 `{}`）",
                    format_context_tokens(eff_ctx),
                    format_context_tokens(guard.model.context_window)
                ),
                _ => format!("`{}`（模型最大容量）", format_context_tokens(eff_ctx)),
            };
            let direct_cnt = guard.tool_router.direct_names().len();
            let deferred_cnt = guard.tool_router.deferred_entries().len();
            let loaded_cnt = guard.tool_visibility.loaded_tools.len();
            format!(
                "{base}\n- 激活模型：`{}`（协议 `{}` · reasoning={}）\n- 思考等级：`{}`（请求字段：{wire_preview}）\n- 上下文窗口：{ctx_summary}\n- 当前目标：{goal_summary}\n- 执行模式：`{}`\n- 工具暴露：`{}`（顶层 {} · 延迟 {} · 已解锁 {}）\n- Jev System One：routing={} · audit={}\n- 后台任务：{bg_summary}\n- 开头内置提示词：{base_prompt_summary}\n- 指令注入文件：{instr}",
                guard.model.full_key(),
                guard.model.api.as_str(),
                guard.model.reasoning,
                eff_thinking.as_str(),
                guard.mode.as_str(),
                guard.tool_router.mode().as_str(),
                direct_cnt,
                deferred_cnt,
                loaded_cnt,
                guard.jev_routing_enabled,
                guard.jev_audit_enabled,
            )
        }
        "/tools" => handle_tools_slash(&session).await,
        "/jev" => handle_jev_slash(&runtime, &session, arg).await,
        "/codemode" => handle_codemode_slash(&runtime, &session, arg).await,
        "/skills" => {
            super::adapter_knowledge_cmds::handle_skills_slash(&runtime, &session, arg).await
        }
        "/memory" => {
            super::adapter_knowledge_cmds::handle_memory_slash(&runtime, &session, arg).await
        }
        "/goal" => {
            let goal_rt = { session.lock().await.goal_runtime.clone() };
            let Some(gr) = goal_rt else {
                finish_kernel_slash(&runtime, prompt_id, session_id, "当前会话未启用 Goal 运行时".into());
                return;
            };
            handle_kernel_goal_slash(&gr, arg).await
        }
        "/tree" => {
            let mut guard = session.lock().await;
            if arg.is_empty() {
                guard.tree.render_tree_outline()
            } else {
                match super::adapter_tree_cmds::navigate_session_tree_in_place(
                    &mut guard,
                    &runtime,
                    &store,
                    &session_id,
                    arg,
                ) {
                    Ok(nav) => {
                        let target_label = nav.target_leaf_id.as_deref().unwrap_or("root");
                        let _ = runtime.event_tx.send(AcpEvent::Update {
                            session_id: session_id.clone(),
                            update: SessionUpdate::Usage {
                                used: nav.used_tokens,
                                size: nav.context_window,
                            },
                        });
                        let _ = runtime.event_tx.send(AcpEvent::SessionTreeNavigated(nav.clone()));
                        format!(
                            "已切换当前激活分支至节点 `{target_label}`。\n\n{}",
                            guard.tree.render_tree_outline()
                        )
                    }
                    Err(err) => format!("分支切换失败：{err}"),
                }
            }
        }
        "/fork" => {
            let guard = session.lock().await;
            let cwd = guard.cwd.clone();
            match guard.tree.fork_from((!arg.is_empty()).then_some(arg), cwd) {
                Ok(forked) => {
                    let forked_id = forked.header.id.clone();
                    match store.as_ref().map(|s| s.create(&forked)) {
                        Some(Ok(path)) => {
                            let list = store
                                .as_ref()
                                .map(|s| s.list(None))
                                .unwrap_or_default();
                            let _ = runtime.event_tx.send(AcpEvent::SessionsListed(list));
                            format!(
                                "已分叉生成新会话 `{forked_id}`（已落盘至 {}）。\n可执行 `/resume` 切换进入该分叉会话。",
                                path.display()
                            )
                        }
                        Some(Err(err)) => format!("分叉落盘失败：{err}"),
                        None => "当前为临时内存模式，未启用磁盘会话持久化，无法落盘分叉。".into(),
                    }
                }
                Err(err) => format!("分叉失败：{err}"),
            }
        }
        "/compact" => {
            let (model, thinking, frozen_sp, tools, fixed_prefix_tokens, snapshot, active_goal, active_plan) = {
                let mut guard = session.lock().await;
                ensure_frozen_system_prompt(&mut guard, &runtime);
                let direct_tools = guard.tool_router.direct_schemas();
                let sp = guard
                    .frozen_system_prompt
                    .as_ref()
                    .map(|f| f.text.clone())
                    .unwrap_or_default();
                let prefix_tok = estimate_fixed_prefix_tokens(&sp, &direct_tools);
                let goal = guard.tree.build_context().goal;
                (
                    guard.model.clone(),
                    guard.thinking,
                    sp,
                    direct_tools,
                    prefix_tok,
                    guard.tree.clone(),
                    goal,
                    guard.latest_plan.clone(),
                )
            };
            let (_cancel_tx, cancel_rx) = watch::channel(false);
            let instructions = (!arg.is_empty()).then_some(arg);
            let run_ctx = CompactionRunContext {
                active_goal: active_goal.as_ref(),
                active_plan: &active_plan,
                session_thinking: thinking,
                custom_instructions: instructions,
                force_full_merge: false,
                enforce_strict_shrink: false,
                session_id: Some(&session_id),
                session_system_prompt: Some(&frozen_sp),
                session_tools: &tools,
                session_cache_retention: model.cache_retention,
                allow_cache_sharing: true,
            };
            match run_compaction_with_context(
                runtime.llm.as_ref(),
                &model,
                &snapshot,
                runtime.compaction,
                &run_ctx,
                cancel_rx,
            )
            .await
            {
                Ok(output) => {
                    let mut guard = session.lock().await;
                    let before = output.tokens_before;
                    let is_full_compaction = !output.incremental;
                    let mode_tag = if output.incremental {
                        "增量保前缀"
                    } else {
                        "全量合并"
                    };
                    let pin_note = if output.audit_pinned_count > 0 {
                        format!(" · A1 Pin 兜底 {} 条", output.audit_pinned_count)
                    } else {
                        String::new()
                    };
                    let entry = guard.tree.append(SessionEntryKind::Compaction {
                        summary: output.summary.clone(),
                        first_kept_entry_id: output.first_kept_entry_id,
                        tokens_before: before,
                        read_files: output.read_files,
                        modified_files: output.modified_files,
                        incremental: output.incremental,
                        archived_from_id: output.archived_from_id,
                        archived_to_id: output.archived_to_id,
                        is_snip: output.is_snip,
                    });
                    persist_entry_best_effort(&store, guard.file_path.as_deref(), &entry);
                    let router_changed = guard.sync_compaction_state(&runtime.tools);
                    if is_full_compaction {
                        guard.runtime_context.initialized = false;
                        guard.tool_visibility.reset_after_full_compaction();
                        persist_tool_visibility(&mut guard, &runtime);
                    }
                    let effective_prefix = if router_changed {
                        current_fixed_prefix_tokens(&guard, &runtime)
                    } else {
                        fixed_prefix_tokens
                    };
                    let after = guard
                        .tree
                        .estimate_context_tokens_with_overhead(effective_prefix);
                    let _ = runtime.event_tx.send(AcpEvent::Update {
                        session_id: session_id.clone(),
                        update: SessionUpdate::Usage {
                            used: after,
                            size: guard.model.effective_context_window(),
                        },
                    });
                    format!(
                        "上下文压缩完成（{mode_tag}{pin_note}）：约 {before} tokens -> ~{after} tokens。\n\n{}",
                        output.summary
                    )
                }
                Err(err) => format!("上下文压缩未执行：{err}"),
            }
        }
        _ => String::new(),
    };

    finish_kernel_slash(&runtime, prompt_id, session_id, reply);
}

fn finish_kernel_slash(
    runtime: &LoopRuntime,
    prompt_id: u64,
    session_id: String,
    reply: String,
) {
    if !reply.is_empty() {
        let _ = runtime.event_tx.send(AcpEvent::Update {
            session_id,
            update: SessionUpdate::AgentMessageChunk(reply),
        });
    }
    let _ = runtime.event_tx.send(AcpEvent::PromptFinished {
        prompt_id,
        stop_reason: "end_turn".into(),
        usage: None,
    });
}

async fn handle_kernel_goal_slash(
    gr: &super::goal::runtime::GoalRuntimeHandle,
    arg: &str,
) -> String {
    let trimmed = arg.trim();
    if trimmed.is_empty() {
        return match gr.current_goal().await {
            Some(g) => format_goal_summary_markdown(&g),
            None => "当前会话暂无长程目标。用法：`/goal <目标内容> [--budget 500k]`".into(),
        };
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let sub = parts.next().unwrap_or("").to_ascii_lowercase();
    let rest = parts.next().map(str::trim).unwrap_or("");
    match sub.as_str() {
        "pause" => match gr
            .apply_external_goal_op(GoalCommandOp::UpdateStatus(ThreadGoalStatus::Paused))
            .await
        {
            Ok(Some(g)) => format!("目标已暂停。\n\n{}", format_goal_summary_markdown(&g)),
            Ok(None) => "当前会话暂无目标".into(),
            Err(err) => format!("暂停目标失败：{err}"),
        },
        "resume" => match gr
            .apply_external_goal_op(GoalCommandOp::UpdateStatus(ThreadGoalStatus::Active))
            .await
        {
            Ok(Some(g)) => format!("目标已恢复并继续推进。\n\n{}", format_goal_summary_markdown(&g)),
            Ok(None) => "当前会话暂无目标".into(),
            Err(err) => format!("恢复目标失败：{err}"),
        },
        "clear" => match gr.apply_external_goal_op(GoalCommandOp::Clear).await {
            Ok(_) => "已清除当前会话目标。".into(),
            Err(err) => format!("清除目标失败：{err}"),
        },
        "edit" => {
            if rest.is_empty() {
                return "用法：`/goal edit <新目标正文> [--budget 500k]`".into();
            }
            let (objective, parsed_budget) = match split_goal_objective_and_budget(rest) {
                Ok(v) => v,
                Err(err) => return format!("解析目标参数失败：{err}"),
            };
            let existing = gr.current_goal().await;
            let status = existing
                .as_ref()
                .map(|g| match g.status {
                    ThreadGoalStatus::BudgetLimited | ThreadGoalStatus::Complete => {
                        ThreadGoalStatus::Active
                    }
                    other => other,
                })
                .unwrap_or(ThreadGoalStatus::Active);
            let token_budget = parsed_budget.or_else(|| existing.and_then(|g| g.token_budget));
            match gr
                .apply_external_goal_op(GoalCommandOp::Edit {
                    objective,
                    token_budget,
                    status,
                })
                .await
            {
                Ok(Some(g)) => format!("目标已更新。\n\n{}", format_goal_summary_markdown(&g)),
                Ok(None) => "目标已更新。".into(),
                Err(err) => format!("编辑目标失败：{err}"),
            }
        }
        _ => {
            let (objective, token_budget) = match split_goal_objective_and_budget(trimmed) {
                Ok(v) => v,
                Err(err) => return format!("解析目标参数失败：{err}"),
            };
            match gr
                .apply_external_goal_op(GoalCommandOp::Set {
                    objective,
                    token_budget,
                })
                .await
            {
                Ok(Some(g)) => format!("已启动长程目标。\n\n{}", format_goal_summary_markdown(&g)),
                Ok(None) => "已启动长程目标。".into(),
                Err(err) => format!("启动目标失败：{err}"),
            }
        }
    }
}

fn format_goal_summary_markdown(g: &crate::acp::ThreadGoal) -> String {
    let mut lines = vec![
        "**Goal**".to_string(),
        format!("- Status: `{}`", g.status.display_label()),
        format!("- Objective: {}", g.objective),
        format!("- Time used: {}s", g.time_used_seconds),
        format!("- Tokens used: {}", format_context_tokens(g.tokens_used)),
    ];
    if let Some(budget) = g.token_budget {
        lines.push(format!("- Token budget: {}", format_context_tokens(budget)));
        lines.push(format!(
            "- Tokens remaining: {}",
            format_context_tokens(budget.saturating_sub(g.tokens_used))
        ));
    }
    let hint = match g.status {
        ThreadGoalStatus::Active => "Commands: `/goal edit`, `/goal pause`, `/goal clear`",
        ThreadGoalStatus::Paused | ThreadGoalStatus::Blocked | ThreadGoalStatus::UsageLimited => {
            "Commands: `/goal edit`, `/goal resume`, `/goal clear`"
        }
        ThreadGoalStatus::BudgetLimited | ThreadGoalStatus::Complete => {
            "Commands: `/goal edit`, `/goal clear`"
        }
    };
    lines.push(hint.to_string());
    lines.join("\n")
}

async fn handle_tools_slash(session: &Arc<AsyncMutex<BuiltinSession>>) -> String {
    let (
        mode,
        direct,
        deferred,
        loaded_tools,
        loaded_skills,
        cm_catalog_len,
        cm,
        cwd,
        skill_policy,
        jev_routing_enabled,
    ) = {
        let guard = session.lock().await;
        let direct: Vec<String> = guard
            .tool_router
            .direct_names()
            .into_iter()
            .map(String::from)
            .collect();
        let deferred: Vec<String> = guard
            .tool_router
            .deferred_entries()
            .into_iter()
            .map(|e| e.name.clone())
            .collect();
        (
            guard.tool_router.mode(),
            direct,
            deferred,
            guard.tool_visibility.loaded_tools.clone(),
            guard.tool_visibility.loaded_skills.clone(),
            guard.tool_router.code_mode_catalog().len(),
            guard.code_mode.clone(),
            guard.cwd.clone(),
            guard.skill_policy.clone(),
            guard.jev_routing_enabled,
        )
    };
    let live_cells = cm.live_cell_count().await;
    let all_skills = crate::completion::discover_kernel_skills(&cwd);
    let skill_counts = skill_policy.summarize_counts(&all_skills, jev_routing_enabled);
    let loaded_line = if loaded_tools.is_empty() {
        "（无）".to_string()
    } else {
        loaded_tools.iter().cloned().collect::<Vec<_>>().join(", ")
    };
    let skills_line = if loaded_skills.is_empty() {
        "（无）".to_string()
    } else {
        loaded_skills.iter().cloned().collect::<Vec<_>>().join(", ")
    };
    format!(
        "**Tools 暴露面**\n\
         - ToolMode：`{}`\n\
         - 顶层直接暴露（{}）：`{}`\n\
         - 延迟按需发现（{}）：`{}`\n\
         - 本会话已解锁延迟工具（{}）：{}\n\
         - 本会话已加载技能（{}）：{}\n\
         - Skills 暴露策略（共 {}）：索引（名称+描述）{} · 仅名称 {} · Jev/延迟路由 {} · 隐藏 {}\n\
         - Code Mode 可编排工具：{} 个 · 活跃常驻 Cell：{} 个",
        mode.as_str(),
        direct.len(),
        direct.join(", "),
        deferred.len(),
        deferred.join(", "),
        loaded_tools.len(),
        loaded_line,
        loaded_skills.len(),
        skills_line,
        all_skills.len(),
        skill_counts.index,
        skill_counts.name_only,
        skill_counts.jev_route,
        skill_counts.hidden,
        cm_catalog_len,
        live_cells,
    )
}

async fn handle_jev_slash(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    arg: &str,
) -> String {
    let trimmed = arg.trim();
    let jev_cfg = runtime.jev_config();
    let info = jev_cfg.connection_info();
    let conn_label = if runtime.jev_evaluator.is_some() {
        "已注入自定义评估器".to_string()
    } else if info.has_api_key {
        format!("已连接（{} · model={}）", info.endpoint, info.model)
    } else {
        format!(
            "未配置密钥（{} · model={} · 可设置 TYPESAFE_API_KEY 或 models.json jev.apiKey）",
            info.endpoint, info.model
        )
    };

    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("status") {
        let guard = session.lock().await;
        return format!(
            "**Jev System One 状态**\n\
             - 连接：{conn_label}\n\
             - 语义路由（routing）：`{}`（threshold={:.2}, max_tools={}, max_skills={}, max_memories={}）\n\
             - 权限审计（audit）：`{}`（min_prob={:.2}, min_conf={:.2}）\n\
             - 切换命令：`/jev routing on|off` · `/jev audit on|off`",
            guard.jev_routing_enabled,
            jev_cfg.routing.threshold,
            jev_cfg.routing.max_tools,
            jev_cfg.routing.max_skills,
            jev_cfg.routing.max_memories,
            guard.jev_audit_enabled,
            jev_cfg.audit.minimum_probability,
            jev_cfg.audit.minimum_confidence,
        );
    }

    let mut parts = trimmed.split_whitespace();
    let target = parts.next().unwrap_or("").to_ascii_lowercase();
    let val = parts.next().unwrap_or("").to_ascii_lowercase();
    let flag = match val.as_str() {
        "on" | "true" | "1" | "enable" => Some(true),
        "off" | "false" | "0" | "disable" => Some(false),
        _ => None,
    };

    match (target.as_str(), flag) {
        ("routing", Some(enabled)) => {
            let mut next_cfg = jev_cfg.clone();
            next_cfg.routing.enabled = enabled;
            let persist_note = persist_kernel_jev_config(runtime, &next_cfg);
            let mut guard = session.lock().await;
            guard.jev_routing_enabled = enabled;
            guard.rebuild_tool_router(&runtime.tools);
            format!(
                "已将当前会话 Jev 语义路由设为 `{enabled}`，并已重建会话工具路由器（顶层工具 {} 个）{persist_note}。",
                guard.tool_router.direct_names().len()
            )
        }
        ("audit", Some(enabled)) => {
            let mut next_cfg = jev_cfg.clone();
            next_cfg.audit.enabled = enabled;
            let persist_note = persist_kernel_jev_config(runtime, &next_cfg);
            let mut guard = session.lock().await;
            guard.jev_audit_enabled = enabled;
            format!("已将当前会话 Jev 权限自动审计设为 `{enabled}`（连接：{conn_label}）{persist_note}。")
        }
        _ => "用法：`/jev [status|routing on|routing off|audit on|audit off]`".into(),
    }
}

fn resolve_kernel_models_save_path(runtime: &LoopRuntime) -> Option<std::path::PathBuf> {
    let launch = runtime.config.launch();
    launch.models_path.clone().or_else(|| {
        (!launch.ephemeral)
            .then(crate::paths::kernel_models_path)
            .flatten()
    })
}

fn persist_kernel_jev_config(
    runtime: &LoopRuntime,
    cfg: &crate::kernel::jev::JevConfig,
) -> String {
    let Some(path) = resolve_kernel_models_save_path(runtime) else {
        return String::new();
    };
    match crate::kernel::config_store::save_jev_config(&path, cfg) {
        Ok(()) => {
            let _ = runtime.config.reload_from_disk(false);
            format!("，已持久化至 `{}`", path.display())
        }
        Err(err) => format!("（仅当前会话生效，写盘失败：{err}）"),
    }
}

async fn handle_codemode_slash(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    arg: &str,
) -> String {
    let trimmed = arg.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "status" {
        let (mode, cm_count, cm) = {
            let guard = session.lock().await;
            (
                guard.tool_policy.mode,
                guard.tool_router.code_mode_catalog().len(),
                guard.code_mode.clone(),
            )
        };
        let live_cells = cm.live_cell_count().await;
        return format!(
            "**Code Mode 状态**\n\
             - 当前模式：`{}`\n\
             - 可在 JS Cell 中编排工具：{} 个\n\
             - 当前常驻运行 Cell：{} 个\n\
             - 切换命令：`/codemode off`（Direct）· `/codemode on`（CodeMode 并存）· `/codemode only`（CodeModeOnly）",
            mode.as_str(),
            cm_count,
            live_cells
        );
    }

    let next_mode = match trimmed.as_str() {
        "off" => Some(ToolMode::Direct),
        "on" => Some(ToolMode::CodeMode),
        "only" => Some(ToolMode::CodeModeOnly),
        other => ToolMode::parse(other),
    };
    let Some(mode) = next_mode else {
        return "用法：`/codemode [status|off|on|only]`".into();
    };

    let (direct_names, next_policy, cm_to_shutdown) = {
        let mut guard = session.lock().await;
        guard.tool_policy.mode = mode;
        guard.rebuild_tool_router(&runtime.tools);
        let cm = (mode == ToolMode::Direct).then(|| guard.code_mode.clone());
        (
            guard
                .tool_router
                .direct_names()
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>(),
            guard.tool_policy.clone(),
            cm,
        )
    };
    if let Some(cm) = cm_to_shutdown {
        cm.shutdown_all().await;
    }
    let persist_note = persist_kernel_tool_policy(runtime, &next_policy);
    format!(
        "已切换当前会话工具模式为 `{}`（顶层工具 {} 个：`{}`）{persist_note}。",
        mode.as_str(),
        direct_names.len(),
        direct_names.join(", ")
    )
}

fn persist_kernel_tool_policy(
    runtime: &LoopRuntime,
    policy: &super::tools::exposure::ToolPolicyConfig,
) -> String {
    let Some(path) = resolve_kernel_models_save_path(runtime) else {
        return String::new();
    };
    match crate::kernel::config_store::save_tool_policy(&path, policy) {
        Ok(_) => {
            let _ = runtime.config.reload_from_disk(false);
            format!("，已持久化至 `{}`", path.display())
        }
        Err(err) => format!("（仅当前会话生效，写盘失败：{err}）"),
    }
}
