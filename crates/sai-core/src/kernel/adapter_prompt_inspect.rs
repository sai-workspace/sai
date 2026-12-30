//! 【内置内核】【系统提示词与工具定义检视导出】零副作用读取当前会话冻结（或首轮前实时预览）的
//! 系统提示词、激活分支中的运行期上下文增量以及顶层直连/延迟工具 Schema，供 TUI `/system-prompt` 离屏阅读器展示。

use std::path::Path;

use crate::acp::{AcpEvent, SessionUpdate, SystemPromptSnapshot, ToolDefinitionSnapshot};
use crate::completion::discover_kernel_skills;
use tokio::sync::mpsc;

use super::agent::BuiltinSession;
use super::agent::loop_runner::LoopRuntime;
use super::agent::prompt::load_configured_instruction_file;
use super::agent::runtime_context::{
    RuntimeContextBaseline, capture_frozen_system_prompt_with_options,
    diff_runtime_context_message_with_options, is_internal_context_message,
};
use super::agent::title_driver::format_title_config_summary;
use super::ai::{ContentBlock, LlmMessage, ModelSpec, ToolSchema};
use super::config_store::save_default_model;
use super::context_budget::format_context_tokens;
use super::session::jsonl_store::JsonlSessionStore;
use super::session::title_config::{
    is_follow_current_keyword, parse_auto_title_toggle, save_session_title_config,
};
use super::session::{SessionEntryKind, estimate_fixed_prefix_tokens};

/// 【内置内核】【导出系统提示词快照】以严格只读、零副作用方式收集当前会话实际载入的系统提示词与工具定义。
/// 若会话尚未进入首轮对话，实时计算预览快照但不提前冻结或写入会话树，避免影响首轮前的配置修改。
///
/// 参数:
/// - `session`: 目标会话只读引用
/// - `runtime`: 内核共享运行时依赖
///
/// 返回:
/// - 供 TUI 全屏离屏阅读器渲染的 `SystemPromptSnapshot`
pub(super) fn build_system_prompt_snapshot(
    session: &BuiltinSession,
    runtime: &LoopRuntime,
) -> SystemPromptSnapshot {
    let direct_names = session.tool_router.direct_names();
    let direct_schemas = session.tool_router.direct_schemas();
    let base_prompt = runtime.base_prompt();
    let instr_path = runtime.instruction_file();

    // 1. 获取已冻结的系统提示词；首轮前则无副作用生成实时预览
    let (frozen, frozen_prompt) = match &session.frozen_system_prompt {
        Some(existing) => (true, existing.clone()),
        None => (
            false,
            capture_frozen_system_prompt_with_options(
                &session.cwd,
                &direct_names,
                &session.agent_shell,
                base_prompt.as_deref(),
                instr_path.as_deref(),
                &session.skill_policy,
                session.jev_routing_enabled,
            ),
        ),
    };

    // 2. 汇总当前激活分支中的内部运行期增量消息；首轮前预演初始 `<runtime-context>`
    let mut runtime_contexts = collect_branch_internal_contexts(session);
    if runtime_contexts.is_empty() && !frozen {
        let mut preview_baseline = RuntimeContextBaseline::default();
        let tool_guides = session.tool_guides();
        if let Some(msg) = diff_runtime_context_message_with_options(
            &mut preview_baseline,
            &frozen_prompt,
            &session.cwd,
            session.mode,
            base_prompt.as_deref(),
            instr_path.as_deref(),
            false,
            &session.skill_policy,
            session.jev_routing_enabled,
            tool_guides,
        ) && let Some(text) = extract_user_text(&msg)
        {
            runtime_contexts.push(format!("<!-- 首轮发送时将追加以下运行期上下文 -->\n{text}"));
        }
    }

    // 3. 构造顶层直接暴露工具定义清单（严格保持发送给 LLM 的线序）
    let direct_tools: Vec<ToolDefinitionSnapshot> = direct_schemas
        .iter()
        .map(|schema| {
            let namespace = session.tool_router.tool_namespace(&schema.name).to_string();
            build_tool_snapshot(schema, namespace, true, true)
        })
        .collect();

    // 4. 构造延迟按需发现工具定义清单并标注当前会话解锁状态
    let deferred_tools: Vec<ToolDefinitionSnapshot> = session
        .tool_router
        .deferred_entries()
        .into_iter()
        .map(|entry| {
            let unlocked = session.tool_visibility.loaded_tools.contains(&entry.name);
            build_tool_snapshot(&entry.schema, entry.namespace.to_string(), false, unlocked)
        })
        .collect();

    // 5. 采集指令文件、Skills 暴露面统计与固定前缀 Token 估算
    let instruction_file = instr_path.as_deref().map(|cfg_path| {
        match load_configured_instruction_file(cfg_path, Path::new(&session.cwd)) {
            Some((resolved, text)) => {
                format!("{} ({} 字符)", resolved.display(), text.chars().count())
            }
            None => format!("{} (文件不存在或为空)", cfg_path.display()),
        }
    });
    let all_skills = discover_kernel_skills(&session.cwd);
    let counts = session
        .skill_policy
        .summarize_counts(&all_skills, session.jev_routing_enabled);
    let skills_summary = format!(
        "共 {} (索引 {} · 仅名 {} · Jev路由 {} · 隐藏 {})",
        all_skills.len(),
        counts.index,
        counts.name_only,
        counts.jev_route,
        counts.hidden
    );
    let system_prompt_tokens = (frozen_prompt.text.len() as u64 / 4).max(1);
    let direct_tools_tokens = if direct_schemas.is_empty() {
        0
    } else {
        estimate_fixed_prefix_tokens("", &direct_schemas)
    };

    SystemPromptSnapshot {
        session_id: session.tree.header.id.clone(),
        model_label: session.model.full_key(),
        api_protocol: session.model.api.as_str().to_string(),
        execution_mode: session.mode.as_str().to_string(),
        tool_mode: session.tool_router.mode().as_str().to_string(),
        cwd: session.cwd.clone(),
        frozen,
        instruction_file,
        system_prompt: frozen_prompt.text,
        system_prompt_tokens,
        direct_tools_tokens,
        runtime_contexts,
        direct_tools,
        deferred_tools,
        skills_summary,
    }
}

fn build_tool_snapshot(
    schema: &ToolSchema,
    namespace: String,
    direct: bool,
    unlocked: bool,
) -> ToolDefinitionSnapshot {
    let compact_len = serde_json::to_string(&schema.parameters).map_or(2, |s| s.len());
    let estimated_tokens =
        ((schema.name.len() + schema.description.len() + compact_len + 32) as u64 / 4).max(1);
    let parameters_json =
        serde_json::to_string_pretty(&schema.parameters).unwrap_or_else(|_| "{}".to_string());
    ToolDefinitionSnapshot {
        name: schema.name.clone(),
        namespace,
        description: schema.description.clone(),
        parameters_json,
        estimated_tokens,
        direct,
        unlocked,
    }
}

fn collect_branch_internal_contexts(session: &BuiltinSession) -> Vec<String> {
    let built = session.tree.build_context();
    built
        .messages
        .iter()
        .filter_map(extract_user_text)
        .filter(|text| is_internal_context_message(text))
        .collect()
}

fn extract_user_text(msg: &LlmMessage) -> Option<String> {
    let LlmMessage::User { content, .. } = msg else {
        return None;
    };
    let mut parts = Vec::new();
    for block in content {
        if let ContentBlock::Text { text } = block {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed);
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// 【内置内核】【配置热重载分发】处理 TUI/GUI 通过 `SetConfigOption` 发送的磁盘配置原地热重载信号
/// （`__reload_skills__` / `__reload_jev__` / `__reload_prompt__`），在不中断会话与 KV 缓存的前提下刷新运行态。
///
/// 参数:
/// - `config_id`: 内部热重载配置键
/// - `session`: 当前会话可变引用
/// - `runtime`: 内核共享运行时依赖
///
/// 返回:
/// - 命中并完成热重载返回 `true`，否则返回 `false`
pub(super) fn apply_runtime_reload_option(
    config_id: &str,
    session: &mut BuiltinSession,
    runtime: &LoopRuntime,
) -> bool {
    match config_id {
        "__reload_prediction__" => {
            // 1. 【输入预测】【热更新】终止旧建议，重新加载当前配置组中的预测开关和模型
            session.prediction_cancel = None;
            if let Err(err) = runtime.config.reload_from_disk(false) {
                let _ = runtime.event_tx.send(AcpEvent::Error(err));
            }
            true
        }
        "__reload_shell__" => {
            if let Err(err) = runtime.config.reload_from_disk(false) {
                let _ = runtime.event_tx.send(AcpEvent::Error(err));
            } else {
                session.sync_agent_shell(runtime);
            }
            true
        }
        "__reload_skills__" => {
            // 1. `/skills` 更新 `models.json` 后原地热刷新技能暴露策略，不改动激活模型
            let _ = runtime.config.reload_from_disk(false);
            session.skill_policy = runtime.skill_policy();
            session.pending_disk_context_refresh = true;
            true
        }
        "__reload_jev__" => {
            // 2. `/jev` 更新 `models.json` 后原地热同步 Jev 路由/审计开关并重建工具路由器
            let _ = runtime.config.reload_from_disk(false);
            let jev_cfg = runtime.jev_config();
            session.jev_routing_enabled = jev_cfg.routing.enabled;
            session.jev_audit_enabled = jev_cfg.audit.enabled;
            session.rebuild_tool_router(&runtime.tools);
            session.pending_disk_context_refresh = true;
            true
        }
        "__reload_prompt__" => {
            // 3. `/prompt-config` 更新 `models.json` 后原地热重载指令文件与开头提示词
            let _ = runtime.config.reload_from_disk(false);
            session.pending_disk_context_refresh = true;
            true
        }
        "__reload_tools__" => {
            // 4. `/codemode` 更新 `models.json -> tools` 后原地热同步工具模式并重建路由器
            let _ = runtime.config.reload_from_disk(false);
            session.tool_policy = runtime.tool_policy();
            session.rebuild_tool_router(&runtime.tools);
            session.pending_disk_context_refresh = true;
            true
        }
        "__reload_title__" => {
            // 5. `/title` 更新 `models.json -> title` 后原地热重载标题开关与模型配置（不扰动主会话缓存）
            let _ = runtime.config.reload_from_disk(false);
            true
        }
        "__reload_memory__" => {
            // 6. `/memory` 更新 `models.json -> memory` 后原地热重载压缩后记忆提炼开关与模型配置
            let _ = runtime.config.reload_from_disk(false);
            true
        }
        "__reload_web__" => {
            // 7. `/web` 更新 `agent.json -> web` 后原地热同步网络搜索供应商与密钥配置
            let _ = runtime.config.reload_from_disk(false);
            true
        }
        _ => false,
    }
}

/// 解析内置内核运行期写回 `models.json` 的目标路径（遵循显式 `models_path` 与临时模式隔离）。
///
/// 参数:
/// - `runtime`: 内核共享运行时依赖
///
/// 返回:
/// - 允许持久化写回时返回 `Some(PathBuf)`，否则返回 `None`
pub(super) fn resolve_models_save_path(runtime: &LoopRuntime) -> Option<std::path::PathBuf> {
    let launch_ref = runtime.config.launch();
    launch_ref.models_path.clone().or_else(|| {
        (!launch_ref.ephemeral && !cfg!(test))
            .then(crate::paths::kernel_models_path)
            .flatten()
    })
}

/// 【内置内核】【切换并持久化会话模型】统一更新当前会话激活模型、收敛思考等级、同步内存默认模型、
/// 增量写回 `models.json`、记录会话树并回推上下文容量更新。
///
/// 参数:
/// - `runtime`: 内核共享运行时依赖
/// - `store`: 可选会话存储句柄
/// - `event_tx`: ACP 事件回传通道
/// - `session_id`: 当前会话 ID
/// - `session`: 当前会话可变引用
/// - `target`: 目标模型规格
/// - `persist_disk`: 为 `true` 时增量写回 `models.json` 的 `defaultProvider` / `defaultModel`
pub(super) fn apply_session_model_switch(
    runtime: &LoopRuntime,
    store: &Option<JsonlSessionStore>,
    event_tx: &mpsc::UnboundedSender<AcpEvent>,
    session_id: &str,
    session: &mut BuiltinSession,
    target: ModelSpec,
    persist_disk: bool,
) {
    // 1. 切换当前会话模型并按新模型能力收敛思考等级
    session.model = target.clone();
    session.thinking = session.model.clamp_thinking(session.thinking);
    // 2. 同步更新内存注册表默认键并按需写回 `models.json`，确保 `/new` 与重启后恢复该模型
    runtime.config.with_registry_mut(|reg| {
        reg.set_default_model(&target);
    });
    if persist_disk && let Some(path) = resolve_models_save_path(runtime) {
        let _ = save_default_model(&path, &target.provider, &target.id);
    }
    // 3. 追加会话树模型变更节点并刷新当前上下文容量估计
    let entry = session.tree.append(SessionEntryKind::ModelChange {
        provider: target.provider,
        model_id: target.id,
    });
    if let (Some(st), Some(path)) = (store.as_ref(), session.file_path.as_deref()) {
        let _ = st.append(path, &entry);
    }
    let est = session.tree.estimate_context_tokens();
    if est > 0 {
        let _ = event_tx.send(AcpEvent::Update {
            session_id: session_id.to_string(),
            update: SessionUpdate::Usage {
                used: est,
                size: session.model.effective_context_window(),
            },
        });
    }
}

/// 【内置内核】【标题配置选项应用】处理 `SetConfigOption` 中的 `auto_title` 与 `title_model` 变更，
/// 更新运行期共享配置并增量持久化至 `models.json -> title`。
///
/// 参数:
/// - `config_id`: 配置项标识
/// - `value`: 目标配置值
/// - `runtime`: 内核共享运行时依赖
/// - `event_tx`: 异常回传事件通道
///
/// 返回:
/// - 命中标题配置项返回 `true`，否则返回 `false`
pub(super) fn apply_session_title_option(
    config_id: &str,
    value: &str,
    runtime: &LoopRuntime,
    event_tx: &mpsc::UnboundedSender<AcpEvent>,
) -> bool {
    match config_id {
        "auto_title" => {
            let Some(enabled) = parse_auto_title_toggle(value) else {
                let _ = event_tx.send(AcpEvent::Error(format!(
                    "无效的自动命名开关值 `{value}`，可选 on / off"
                )));
                return true;
            };
            let mut next = runtime.session_title_config();
            next.auto_enabled = enabled;
            runtime.config.set_session_title(next.clone());
            if let Some(path) = resolve_models_save_path(runtime) {
                let _ = save_session_title_config(&path, &next);
            }
            true
        }
        "title_model" => {
            let mut next = runtime.session_title_config();
            if is_follow_current_keyword(value) {
                next.model = None;
            } else {
                let found = runtime
                    .config
                    .with_registry(|reg| reg.find_or_derive(value));
                let Some(spec) = found else {
                    let _ =
                        event_tx.send(AcpEvent::Error(format!("内置内核未找到标题模型: {value}")));
                    return true;
                };
                next.model = Some(spec.full_key());
            }
            runtime.config.set_session_title(next.clone());
            if let Some(path) = resolve_models_save_path(runtime) {
                let _ = save_session_title_config(&path, &next);
            }
            true
        }
        _ => false,
    }
}

/// 【内置内核】【格式化 `/session` 会话概览】汇总会话持久化路径、模型、思考、上下文、
/// 自动命名与标题模型配置、工具暴露及后台任务状态。
///
/// 参数:
/// - `guard`: 目标会话只读引用
/// - `runtime`: 内核共享运行时依赖
/// - `session_id`: 当前会话 ID
///
/// 返回:
/// - 格式化后的 Markdown 摘要文本
pub(super) fn format_session_slash_summary(
    guard: &BuiltinSession,
    runtime: &LoopRuntime,
    session_id: &str,
) -> String {
    let base = guard.tree.stats_summary(guard.file_path.as_deref());
    let eff_thinking = guard.model.clamp_thinking(guard.thinking);
    let wire_preview = guard.model.thinking_wire_preview(eff_thinking);
    let base_prompt_summary = match runtime.base_prompt() {
        Some(custom) => format!("已自定义（{} 字符）", custom.chars().count()),
        None => "默认内置提示词".to_string(),
    };
    let instr_path = runtime.instruction_file();
    let instr = match instr_path.as_deref() {
        Some(cfg_path) => match load_configured_instruction_file(cfg_path, Path::new(&guard.cwd)) {
            Some((resolved, text)) => {
                format!("`{}`（{} 字符）", resolved.display(), text.chars().count())
            }
            None => format!("`{}`（文件不存在或为空）", cfg_path.display()),
        },
        None => "未配置".to_string(),
    };
    let bg_summary = runtime
        .background_tasks
        .running_summary_for_session(session_id);
    let goal_summary = match guard.tree.current_goal() {
        Some(g) => {
            let budget_s = g
                .token_budget
                .map(|b| format!(" / {}", format_context_tokens(b)))
                .unwrap_or_default();
            let preview: String = g
                .objective
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(48)
                .collect();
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
    let title_summary = format_title_config_summary(runtime, &guard.model);
    let direct_cnt = guard.tool_router.direct_names().len();
    let deferred_cnt = guard.tool_router.deferred_entries().len();
    let loaded_cnt = guard.tool_visibility.loaded_tools.len();
    format!(
        "{base}\n- 激活模型：`{}`（协议 `{}` · reasoning={}）\n- 思考等级：`{}`（请求字段：{wire_preview}）\n- 上下文窗口：{ctx_summary}\n- 自动命名：{title_summary}\n- 当前目标：{goal_summary}\n- 执行模式：`{}`\n- 工具暴露：`{}`（顶层 {} · 延迟 {} · 已解锁 {}）\n- Jev System One：routing={} · audit={}\n- 后台任务：{bg_summary}\n- 开头内置提示词：{base_prompt_summary}\n- 指令注入文件：{instr}",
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

/// 广播内置会话就绪事件包（配置选项、执行模式与斜杠命令补全清单）。
///
/// 参数:
/// - `event_tx`: 协议事件发送通道
/// - `registry`: 模型注册表
/// - `session_id`: 会话标识
/// - `model`: 当前激活模型
/// - `thinking`: 当前思考等级
/// - `mode_str`: 当前执行模式字符串
/// - `is_load`: 是否为恢复历史会话
pub(super) fn emit_session_ready_bundle(
    event_tx: &tokio::sync::mpsc::UnboundedSender<AcpEvent>,
    registry: &super::config::ModelRegistry,
    session_id: &str,
    model: &super::ai::ModelSpec,
    thinking: super::ai::ThinkingLevel,
    mode_str: &str,
    is_load: bool,
) {
    let config_options = registry.build_config_options(model, thinking, mode_str);
    let _ = event_tx.send(AcpEvent::SessionReady {
        session_id: session_id.to_string(),
        config_options,
        modes: super::agent::hooks::ExecutionMode::all_mode_infos(),
        current_mode: Some(mode_str.to_string()),
        current_model_name: Some(model.name.clone()),
        tier: Some(model.provider.clone()),
        is_load,
    });
    let _ = event_tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::AvailableCommands(super::adapter_commands::kernel_slash_commands()),
    });
}

/// 将前端文本与图片附件组装为内核 `LlmMessage::User`。
///
/// 参数:
/// - `text`: 用户正文
/// - `images`: 附带的图片载荷列表
///
/// 返回:
/// - 组装完成的 `LlmMessage::User`
pub fn build_user_llm_message(
    text: String,
    images: Vec<crate::acp::ImagePayload>,
) -> super::ai::LlmMessage {
    let mut blocks = Vec::with_capacity(images.len() + 1);
    if !text.trim().is_empty() || images.is_empty() {
        blocks.push(super::ai::ContentBlock::Text { text });
    }
    for img in images {
        blocks.push(super::ai::ContentBlock::Image {
            mime_type: img.mime_type,
            data: img.base64_data,
        });
    }
    super::ai::LlmMessage::User {
        content: blocks,
        timestamp: chrono::Utc::now().timestamp_millis(),
    }
}

/// 【内置内核】【提示词检查】读取 session_id 对应的 session，通过 runtime 发送提示词快照，无返回值。
pub(super) fn dispatch_snapshot(
    session: Option<std::sync::Arc<tokio::sync::Mutex<BuiltinSession>>>,
    runtime: &LoopRuntime,
    session_id: String,
) {
    let tx = runtime.event_tx.clone();
    let Some(session) = session else {
        let _ = tx.send(AcpEvent::Error(format!(
            "未找到内置会话 `{session_id}`，无法导出系统提示词"
        )));
        return;
    };
    let rt = runtime.clone();
    tokio::spawn(async move {
        let guard = session.lock().await;
        let snapshot = build_system_prompt_snapshot(&guard, &rt);
        let _ = tx.send(AcpEvent::SystemPromptSnapshot(snapshot));
    });
}
