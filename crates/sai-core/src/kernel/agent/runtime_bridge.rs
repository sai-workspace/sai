//! 【内置内核】【会话运行时工具桥接与 Code Mode 并发嵌套分发器】实现 `KernelRuntimeBridge`
//! 与 `NestedToolDispatcher`，让 `tool_search`、`request_capability`、`skills_read`、
//! `get_context_remaining` 与 Code Mode `exec`/`wait` 完整接入会话状态、权限审计、文件锁与 TUI 事件流。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, RwLock, watch};

use crate::acp::{AcpEvent, SessionUpdate};
use crate::kernel::ai::ContentBlock;
use crate::kernel::code_mode::{
    CODE_MODE_LLM_TOOL_NAME, CodeModeDiffCollector, CodeModeLlmBudget, DEFAULT_MAX_OUTPUT_TOKENS,
    DEFAULT_WAIT_YIELD_TIME_MS, NestedToolDispatcher, execute_code_mode_llm,
    format_cell_observation, lookup_model_in_registry, parse_exec_source,
};
use crate::kernel::goal::runtime::GoalRuntimeHandle;
use crate::kernel::session::freehand::FreehandTurnCollector;
use crate::kernel::session::freehand::ops::execute_freehand_action;
use crate::kernel::session::{SessionEntryKind, estimate_fixed_prefix_tokens};
use crate::kernel::tools::discovery::TOOL_SEARCH_NAME;
use crate::kernel::tools::history::SessionHistoryHandle;
use crate::kernel::tools::router::{DeferredToolHit, ToolRouter};
use crate::kernel::tools::skill_policy::SkillPolicyConfig;
use crate::kernel::tools::{
    BoxFuture, ContextRemainingSnapshot, KernelRuntimeBridge, ToolContext, ToolExecutionMode,
    ToolOutput, UserSteerSignal,
};

use super::BuiltinSession;
use super::jev_bridge::{execute_request_capability, persist_tool_visibility};
use super::loop_runner::{LoopRuntime, persist_entry_best_effort};
use super::title_driver::resolve_title_model;
use super::tool_events::{
    emit_tool_finish, emit_tool_start, run_approved_tool, run_preflight_with_session,
};

/// 绑定单次工具批执行上下文的会话运行桥接实例。
#[derive(Clone)]
pub(super) struct SessionRuntimeBridge {
    pub runtime: LoopRuntime,
    pub session: Arc<AsyncMutex<BuiltinSession>>,
    pub router: Arc<ToolRouter>,
    pub session_id: String,
    pub turn_id: String,
    pub cwd: String,
    pub goal_runtime: Option<GoalRuntimeHandle>,
    pub history_handle: Option<SessionHistoryHandle>,
    pub cancel: watch::Receiver<bool>,
    pub user_steer: UserSteerSignal,
    pub approval_gate: Arc<AsyncMutex<()>>,
    pub freehand_collector: Arc<AsyncMutex<FreehandTurnCollector>>,
    pub fixed_prefix_tokens: u64,
}

impl KernelRuntimeBridge for SessionRuntimeBridge {
    fn mark_tools_loaded(&self, names: Vec<String>) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async move {
            let mut newly = Vec::new();
            let mut guard = self.session.lock().await;
            for name in names {
                if guard.tool_visibility.mark_tool_loaded(name.clone()) {
                    newly.push(name);
                }
            }
            if !newly.is_empty() {
                persist_tool_visibility(&mut guard, &self.runtime);
            }
            newly
        })
    }

    fn mark_skill_loaded(&self, name: String) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let mut guard = self.session.lock().await;
            if guard.tool_visibility.mark_skill_loaded(name) {
                persist_tool_visibility(&mut guard, &self.runtime);
            }
        })
    }

    fn context_remaining(&self) -> BoxFuture<'_, ContextRemainingSnapshot> {
        Box::pin(async move {
            let guard = self.session.lock().await;
            let sp = guard
                .frozen_system_prompt
                .as_ref()
                .map(|f| f.text.as_str())
                .unwrap_or("");
            let fixed = estimate_fixed_prefix_tokens(sp, &self.router.direct_schemas());
            let used = guard.tree.estimate_context_tokens_with_overhead(fixed);
            let effective = guard.model.effective_context_window();
            let auto_threshold = crate::kernel::session::compaction::auto_compact_threshold(
                effective,
                self.runtime.compaction,
            );
            ContextRemainingSnapshot {
                model: guard.model.full_key(),
                context_window: guard.model.context_window,
                effective_limit: effective,
                estimated_used: used,
                remaining_tokens: effective.saturating_sub(used),
                auto_compact_threshold: auto_threshold,
                auto_compact_enabled: effective > 0 && !guard.freehand.suppresses_auto_compaction(),
            }
        })
    }

    fn search_deferred_tools(&self, query: &str, limit: usize) -> Vec<DeferredToolHit> {
        self.router.search_deferred_tools(query, limit)
    }

    fn search_deferred_tools_filtered(
        &self,
        query: &str,
        namespace: Option<&str>,
        limit: usize,
    ) -> Vec<DeferredToolHit> {
        self.router
            .search_deferred_tools_filtered(query, namespace, limit)
    }

    fn request_capability<'a>(&'a self, need: &'a str) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            execute_request_capability(&self.runtime, &self.session, &self.router, need).await
        })
    }

    fn execute_code_mode_exec<'a>(
        &'a self,
        call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(raw_code) = args["code"].as_str() else {
                return ToolOutput::err_text("exec 参数缺失: code 不能为空");
            };
            let parsed = match parse_exec_source(raw_code) {
                Ok(p) => p,
                Err(msg) => return ToolOutput::err_text(msg),
            };
            let yield_time_ms = args["yield_time_ms"]
                .as_u64()
                .or(parsed.yield_time_ms)
                .unwrap_or_else(|| self.router.default_exec_yield_time_ms());
            let max_output_tokens = args["max_output_tokens"]
                .as_u64()
                .map(|v| v as usize)
                .or(parsed.max_output_tokens)
                .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS);

            let code_mode_svc = { self.session.lock().await.code_mode.clone() };
            let diff_collector = Arc::new(CodeModeDiffCollector::new());
            let dispatcher = Arc::new(CellNestedDispatcher {
                parent_call_id: call_id.to_string(),
                seq: AtomicU64::new(0),
                bridge: self.clone(),
                nested_exec_gate: Arc::new(RwLock::new(())),
                diff_collector: Arc::clone(&diff_collector),
                llm_budget: Arc::new(CodeModeLlmBudget::new()),
            });
            let catalog = self.router.code_mode_catalog();
            match code_mode_svc
                .execute_cell(
                    parsed.code,
                    parsed.inputs,
                    catalog,
                    yield_time_ms,
                    dispatcher,
                    diff_collector,
                    ctx.on_output_delta,
                    ctx.cancel,
                    ctx.user_steer,
                )
                .await
            {
                Ok(obs) => format_cell_observation(obs, max_output_tokens),
                Err(err) => ToolOutput::err_text(err),
            }
        })
    }

    fn execute_code_mode_wait<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(cell_id) = args["cell_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ToolOutput::err_text("wait 参数缺失: cell_id 不能为空");
            };
            let yield_time_ms = args["yield_time_ms"]
                .as_u64()
                .unwrap_or(DEFAULT_WAIT_YIELD_TIME_MS);
            let max_tokens = args["max_tokens"]
                .as_u64()
                .map(|v| v as usize)
                .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS);
            let terminate = args["terminate"].as_bool().unwrap_or(false);

            let code_mode_svc = { self.session.lock().await.code_mode.clone() };
            match code_mode_svc
                .wait_cell(
                    cell_id,
                    yield_time_ms,
                    terminate,
                    ctx.cancel,
                    ctx.user_steer,
                )
                .await
            {
                Ok(obs) => format_cell_observation(obs, max_tokens),
                Err(err) => ToolOutput::err_text(err),
            }
        })
    }

    fn skill_policy_state(&self) -> BoxFuture<'_, (SkillPolicyConfig, bool)> {
        Box::pin(async move {
            let guard = self.session.lock().await;
            (guard.skill_policy.clone(), guard.jev_routing_enabled)
        })
    }

    fn reload_config<'a>(&'a self, args: Value) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let validate_only = args["validate_only"].as_bool().unwrap_or(false);
            let switch_to_default = args["switch_to_default_model"].as_bool().unwrap_or(false);
            let target_model = args["target_model"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            // 1. 严格校验全部磁盘配置文件并按需原子切换共享配置状态
            let (report, next_state) = match self.runtime.config.reload_from_disk(validate_only) {
                Ok(res) => res,
                Err(err) => return ToolOutput::err_text(err),
            };

            // 2. 若显式指定 target_model，提前验证该模型存在于新注册表中
            let explicit_target = if let Some(req_model) = target_model {
                match next_state.registry.find_or_derive(req_model) {
                    Some(spec) => Some(spec),
                    None => {
                        return ToolOutput::err_text(format!(
                            "配置校验通过，但未在新注册表中找到目标模型 `{req_model}`（当前默认模型：`{}`）",
                            report.default_model
                        ));
                    }
                }
            } else {
                None
            };

            if validate_only {
                return ToolOutput::ok_text(
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "validate_only": true,
                        "applied": false,
                        "models_path": report.models_path.as_ref().map(|p| p.display().to_string()),
                        "agent_path": report.models_path.as_deref().map(crate::kernel::config_store::agent_config_path),
                        "acp_path": report.models_path.as_deref().map(crate::kernel::config_store::acp_config_path),
                        "models_file_exists": report.models_file_exists,
                        "prefs_path": report.prefs_path.as_ref().map(|p| p.display().to_string()),
                        "prefs_file_exists": report.prefs_file_exists,
                        "worker_roles_path": report.worker_roles_path.as_ref().map(|p| p.display().to_string()),
                        "worker_roles_file_exists": report.worker_roles_file_exists,
                        "model_count": report.model_count,
                        "default_model": report.default_model,
                        "instruction_file": report.instruction_file,
                        "jev_routing_enabled": report.jev_routing_enabled,
                        "jev_audit_enabled": report.jev_audit_enabled,
                        "tool_mode": report.tool_mode,
                        "skill_policy": report.skill_policy,
                    }))
                    .unwrap_or_default(),
                );
            }

            // 3. 原地刷新当前活跃会话的模型规格、Jev 开关、工具路由器与磁盘上下文刷新标记
            let (active_model, effective_window, switched_model) = {
                let mut guard = self.session.lock().await;
                let prev_key = guard.model.full_key();
                let next_model = if let Some(spec) = explicit_target {
                    spec
                } else if switch_to_default {
                    next_state.registry.default_model()
                } else {
                    next_state
                        .registry
                        .find_or_derive(&prev_key)
                        .unwrap_or_else(|| guard.model.clone())
                };
                let changed_identity = next_model.full_key() != prev_key;
                guard.model = next_model.clone();
                guard.thinking = guard.model.clamp_thinking(guard.thinking);
                if changed_identity {
                    let entry = guard.tree.append(SessionEntryKind::ModelChange {
                        provider: next_model.provider.clone(),
                        model_id: next_model.id.clone(),
                    });
                    persist_entry_best_effort(
                        &self.runtime.store,
                        guard.file_path.as_deref(),
                        &entry,
                    );
                }
                guard.jev_routing_enabled = next_state.jev_config.routing.enabled;
                guard.jev_audit_enabled = next_state.jev_config.audit.enabled;
                guard.tool_policy = next_state.tool_policy.clone();
                guard.skill_policy = next_state.skill_policy.clone();
                guard.freehand = next_state.freehand;
                guard.rebuild_tool_router(&self.runtime.tools);
                guard.pending_disk_context_refresh = true;

                // 4. 向前端同步最新模型/配置选项、上下文容量与宿主偏好/主题热重载事件
                let est = guard.tree.estimate_context_tokens();
                let eff_win = guard.model.effective_context_window();
                if est > 0 {
                    let _ = self.runtime.event_tx.send(AcpEvent::Update {
                        session_id: self.session_id.clone(),
                        update: SessionUpdate::Usage {
                            used: est,
                            size: eff_win,
                        },
                    });
                }
                let opts = next_state.registry.build_config_options(
                    &guard.model,
                    guard.thinking,
                    guard.mode.as_str(),
                );
                let _ = self.runtime.event_tx.send(AcpEvent::ConfigUpdated(opts));
                let _ = self.runtime.event_tx.send(AcpEvent::HostConfigReloaded);

                (guard.model.full_key(), eff_win, changed_identity)
            };

            ToolOutput::ok_text(
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "applied": true,
                    "active_model": active_model,
                    "switched_model": switched_model,
                    "effective_context_window": effective_window,
                    "default_model": report.default_model,
                    "model_count": report.model_count,
                    "instruction_file": report.instruction_file,
                    "jev_routing_enabled": report.jev_routing_enabled,
                    "jev_audit_enabled": report.jev_audit_enabled,
                    "tool_mode": report.tool_mode,
                    "skill_policy": report.skill_policy,
                    "models_path": report.models_path.as_ref().map(|p| p.display().to_string()),
                    "agent_path": report.models_path.as_deref().map(crate::kernel::config_store::agent_config_path),
                    "acp_path": report.models_path.as_deref().map(crate::kernel::config_store::acp_config_path),
                    "prefs_reloaded": report.prefs_file_exists,
                    "worker_roles_validated": report.worker_roles_file_exists,
                    "host_reload_notified": true,
                }))
                .unwrap_or_default(),
            )
        })
    }

    fn execute_context_freehand<'a>(&'a self, args: Value) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            // 1. 遵循先 session 后 collector 锁序读取当前会话快照与窗口上限
            let guard = self.session.lock().await;
            let enabled = guard.freehand.enabled;
            let context_window = guard.model.effective_context_window();
            if !enabled {
                return ToolOutput::err_text(
                    "FreeHand mode is currently disabled. Enable it with `/freehand on`.",
                );
            }
            let mut collector = self.freehand_collector.lock().await;
            collector.settings = self.runtime.compaction;
            collector.auto_compact = !guard.freehand.suppresses_auto_compaction();
            // 【上下文自管理】【编辑快照】只有独占写入读取临时调用，普通查询始终读取会话本身
            let pending = collector.pending.clone();
            execute_freehand_action(
                pending.as_deref().unwrap_or(&guard.tree),
                context_window,
                self.fixed_prefix_tokens,
                &mut collector,
                &args,
            )
        })
    }
}

/// 单个 Code Mode Cell 内部的嵌套工具并发分发器（持独立 `nested_exec_gate` 杜绝与外层读锁自死锁）。
struct CellNestedDispatcher {
    parent_call_id: String,
    seq: AtomicU64,
    bridge: SessionRuntimeBridge,
    nested_exec_gate: Arc<RwLock<()>>,
    diff_collector: Arc<CodeModeDiffCollector>,
    llm_budget: Arc<CodeModeLlmBudget>,
}

impl NestedToolDispatcher for CellNestedDispatcher {
    fn dispatch<'a>(
        &'a self,
        tool_name: String,
        arguments: Value,
        cell_cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            // 0. 沙箱专属无工具轻量 LLM 助手 `tools.llm`（零污染主对话 KV Cache，受并发与次数预算保护）
            if tool_name == CODE_MODE_LLM_TOOL_NAME && self.bridge.router.allows_code_mode_llm() {
                let nested_idx = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
                let nested_call_id = format!("{}__cm_{nested_idx}", self.parent_call_id);
                let prompt_brief: String = arguments["prompt"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .chars()
                    .take(40)
                    .collect();
                let title = if prompt_brief.is_empty() {
                    "llm".into()
                } else {
                    format!("llm: {prompt_brief}")
                };
                emit_tool_start(
                    &self.bridge.runtime.event_tx,
                    &self.bridge.session_id,
                    &nested_call_id,
                    CODE_MODE_LLM_TOOL_NAME,
                    &title,
                    "other",
                    "in_progress",
                    &arguments,
                    None,
                );
                let session_model = { self.bridge.session.lock().await.model.clone() };
                let fast_model = resolve_title_model(&self.bridge.runtime, &session_model);
                let cfg = self.bridge.runtime.config.clone();
                let res = execute_code_mode_llm(
                    Arc::clone(&self.bridge.runtime.llm),
                    &session_model,
                    Some(&fast_model),
                    |key| cfg.with_registry(|reg| lookup_model_in_registry(reg, key)),
                    &self.llm_budget,
                    &arguments,
                    cell_cancel,
                )
                .await;
                let finish_out = match &res {
                    Ok(val) => ToolOutput::ok_text(
                        val.as_str()
                            .map(String::from)
                            .unwrap_or_else(|| serde_json::to_string(val).unwrap_or_default()),
                    ),
                    Err(err) => ToolOutput::err_text(err.clone()),
                };
                emit_tool_finish(
                    &self.bridge.runtime.event_tx,
                    &self.bridge.session_id,
                    &nested_call_id,
                    &finish_out,
                );
                return res;
            }

            // 1. 解析合法的 Code Mode 嵌套工具，禁止调用 DirectModelOnly / Hidden 工具
            let entry = self.bridge.router.resolve_code_mode_nested(&tool_name)?;
            let exec_name = entry.name.clone();
            let tool = Arc::clone(&entry.tool);

            // 2. 对标 Codex 与 OpenCode：在 Code Mode 内调用 `tools.tool_search` 支持命名空间过滤与加权 BM25
            if exec_name == TOOL_SEARCH_NAME {
                let query = arguments["query"].as_str().unwrap_or("").trim();
                let namespace = arguments["namespace"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if query.is_empty() && namespace.is_none() {
                    return Err("tool_search query 与 namespace 不能同时为空".into());
                }
                let limit = arguments["limit"].as_u64().unwrap_or(8).clamp(1, 16) as usize;
                let hits = self
                    .bridge
                    .search_deferred_tools_filtered(query, namespace, limit);
                let names: Vec<String> = hits.iter().map(|h| h.name.clone()).collect();
                let _ = self.bridge.mark_tools_loaded(names).await;
                let list: Vec<Value> = hits
                    .into_iter()
                    .map(|h| {
                        json!({
                            "name": h.js_name,
                            "tool_name": h.name,
                            "namespace": h.namespace,
                            "description": h.description,
                            "signature": h.ts_signature,
                        })
                    })
                    .collect();
                return Ok(json!({ "tools": list }));
            }

            let nested_idx = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
            let nested_call_id = format!("{}__cm_{nested_idx}", self.parent_call_id);
            let normalized_args = if arguments.is_object() {
                arguments
            } else if arguments.is_null() {
                Value::Object(serde_json::Map::new())
            } else {
                json!({ "input": arguments })
            };

            let is_bot = self.bridge.session.lock().await.bot_guard.is_some();
            if !is_bot {
                let title = tool.title_for_args(&normalized_args);
                let kind = tool.acp_kind();
                emit_tool_start(
                    &self.bridge.runtime.event_tx,
                    &self.bridge.session_id,
                    &nested_call_id,
                    &exec_name,
                    &title,
                    kind,
                    "in_progress",
                    &normalized_args,
                    None,
                );
            }

            // 3. 可变风险嵌套工具串行通过权限审批（含 Jev 审核与人工弹窗），只读工具直通不排队
            let permit = if tool.effective_risk(&normalized_args).is_mutating() || is_bot {
                let _approval_guard = self.bridge.approval_gate.lock().await;
                if *cell_cancel.borrow() || *self.bridge.cancel.borrow() {
                    let out = ToolOutput::err_text("工具调用已取消");
                    emit_tool_finish(
                        &self.bridge.runtime.event_tx,
                        &self.bridge.session_id,
                        &nested_call_id,
                        &out,
                    );
                    return Err(out.display_output);
                }
                let decision = run_preflight_with_session(
                    &self.bridge.runtime,
                    &self.bridge.session,
                    &self.bridge.session_id,
                    &nested_call_id,
                    tool.as_ref(),
                    &normalized_args,
                )
                .await;
                decision.map_err(|blocked| {
                    if blocked.is_error {
                        emit_tool_finish(
                            &self.bridge.runtime.event_tx,
                            &self.bridge.session_id,
                            &nested_call_id,
                            &blocked,
                        );
                    }
                    blocked.display_output
                })?
            } else {
                Default::default()
            };

            // 4. 按嵌套工具自身并发属性持独立 Cell 读写屏障执行，保证 Promise.all 并发且 Sequential 隔离
            let _read_guard;
            let _write_guard;
            if tool.execution_mode() == ToolExecutionMode::Sequential {
                _write_guard = Some(self.nested_exec_gate.clone().write_owned().await);
                _read_guard = None;
            } else {
                _read_guard = Some(self.nested_exec_gate.clone().read_owned().await);
                _write_guard = None;
            }

            let mut steer = self.bridge.user_steer.clone();
            steer.rebase_to_current();
            let bridge_arc: Arc<dyn KernelRuntimeBridge> = Arc::new(self.bridge.clone());
            let out = run_approved_tool(
                &self.bridge.runtime,
                &self.bridge.session,
                &self.bridge.session_id,
                &self.bridge.cwd,
                &nested_call_id,
                &exec_name,
                normalized_args,
                tool,
                permit,
                self.bridge.goal_runtime.clone(),
                self.bridge.history_handle.clone(),
                Some(bridge_arc),
                steer,
                cell_cancel,
            )
            .await;

            if !out.diffs.is_empty() {
                self.diff_collector.record(&out.diffs);
            }

            if let Some(gr) = &self.bridge.goal_runtime {
                gr.on_tool_finished_progress(&self.bridge.turn_id, &exec_name, out.is_error)
                    .await;
            }

            if out.is_error {
                Err(out.display_output)
            } else {
                Ok(nested_tool_value(&out))
            }
        })
    }
}

/// 【内置内核】【嵌套回传】将嵌套工具成功产出转换为 JS 可消费值：含图片时返回信封，多文本分节时保留完整正文。
fn nested_tool_value(out: &ToolOutput) -> Value {
    let texts: Vec<&str> = out
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let joined = texts.join("\n");
    let images: Vec<Value> = out
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Image { mime_type, data } => Some(json!({
                "type": "image",
                "mimeType": mime_type,
                "data": data,
            })),
            _ => None,
        })
        .collect();
    // 1. 图片块交给沙箱 prelude 自动附加到模型输出，JS 侧只保留可读文本
    if !images.is_empty() {
        let text = if joined.is_empty() {
            out.display_output.clone()
        } else {
            joined
        };
        return json!({
            "__sai_multimodal__": true,
            "text": text,
            "images": images,
        });
    }
    // 2. 多文件读取等工具正文与展示摘要不同时，优先回传完整正文
    if !joined.is_empty() && joined != out.display_output {
        return Value::String(joined);
    }
    serde_json::from_str::<Value>(&out.display_output)
        .unwrap_or_else(|_| Value::String(out.display_output.clone()))
}
