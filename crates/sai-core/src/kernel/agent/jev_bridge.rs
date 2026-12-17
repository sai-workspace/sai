//! 【内置内核】【Jev 路由桥接与前导预选】负责回合起点 `jev_preselect`（批量评估未暴露延迟工具、
//! 本地技能与跨会话记忆，并以尾部 `<jev-preselect>` 内部消息注入而不改动冻结前缀）、
//! 运行中 `request_capability` 能力申请（Jev 失败自动降级本地 BM25）与近期对话摘要构建。

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::Mutex as AsyncMutex;

use crate::completion::discover_kernel_skills;
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::jev::client::evaluate_nouls;
use crate::kernel::jev::{
    Candidate, CandidateKind, Selection, SelectionLimits, build_routing_questions,
    build_routing_state, pending_candidates, select_candidates_detailed,
};
use crate::kernel::session::{SessionEntry, SessionEntryKind, SessionTree, generate_entry_id};
use crate::kernel::tools::ToolOutput;
use crate::kernel::tools::bm25::{Bm25Doc, score_bm25_docs};
use crate::kernel::tools::exposure::{SessionToolVisibility, ToolMode};
use crate::kernel::tools::memory::{
    list_scoped_memory_summaries, read_scoped_memory, search_scoped_memories_bm25,
};
use crate::kernel::tools::memory_scope::{MemoryScope, split_scoped_name};
use crate::kernel::tools::router::ToolRouter;
use crate::kernel::tools::skill_policy::SkillPolicyConfig;
use crate::kernel::tools::skills::read_skill_document_with_policy;

use super::BuiltinSession;
use super::jev_events::{
    CandidateCounts, emit_jev_route_degraded, emit_jev_route_finish, emit_jev_route_start,
};
use super::loop_runner::{LoopRuntime, persist_entry_best_effort};
use super::runtime_context::is_internal_context_message;

/// 内部 Jev 预选注入消息前缀（在 TUI 回放、标题推导、BM25 历史检索与原话锚点中统一跳过）。
pub const INTERNAL_JEV_PRESELECT_PREFIX: &str = "<jev-preselect";

/// 判断一条用户消息文本是否属于内核自动追加的 `<jev-preselect>` 内部消息。
pub fn is_internal_jev_preselect(text: &str) -> bool {
    text.trim_start().starts_with(INTERNAL_JEV_PRESELECT_PREFIX)
}

/// 从会话路径中恢复最新落盘的 `SessionToolVisibility` 快照（支持 `/resume` / `/tree` / `/fork`）。
pub fn restore_tool_visibility(path: &[&SessionEntry]) -> SessionToolVisibility {
    path.iter()
        .rev()
        .find_map(|entry| match &entry.kind {
            SessionEntryKind::ToolVisibility { visibility } => Some(visibility.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// 持久化更新后的 `SessionToolVisibility` 快照节点到会话树与 JSONL 文件。
pub fn persist_tool_visibility(guard: &mut BuiltinSession, runtime: &LoopRuntime) {
    let entry = guard.tree.append(SessionEntryKind::ToolVisibility {
        visibility: guard.tool_visibility.clone(),
    });
    persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
}

/// 从会话历史构建截断后的近期对话摘要，供 Jev 路由与权限审计作为判断背景。
///
/// 参数:
/// - `tree`: 当前会话树
/// - `max_chars`: 最大字符上限
///
/// 返回:
/// - 剔除内部系统上下文标签后的简洁多行摘要
pub fn build_recent_dialogue_summary(tree: &SessionTree, max_chars: usize) -> String {
    let built = tree.build_context();
    let mut lines = Vec::new();
    for msg in built.messages.iter().rev().take(16) {
        let line = match msg {
            LlmMessage::User { content, .. } => {
                let text = join_text_blocks(content);
                if text.trim().is_empty() || is_internal_context_message(&text) {
                    continue;
                }
                format!("[user] {}", clip_inline(&text, 400))
            }
            LlmMessage::Assistant(asst) => {
                let text = asst.joined_text();
                if text.trim().is_empty() {
                    let calls: Vec<String> =
                        asst.tool_calls().into_iter().map(|(_, n, _)| n).collect();
                    if calls.is_empty() {
                        continue;
                    }
                    format!("[assistant] tool_calls: {}", calls.join(", "))
                } else {
                    format!("[assistant] {}", clip_inline(&text, 400))
                }
            }
            LlmMessage::ToolResult {
                tool_name,
                content,
                is_error,
                ..
            } => {
                let tag = if *is_error { "err" } else { "ok" };
                format!(
                    "[tool:{tool_name}:{tag}] {}",
                    clip_inline(&join_text_blocks(content), 240)
                )
            }
        };
        lines.push(line);
    }
    lines.reverse();
    let joined = lines.join("\n");
    if joined.chars().count() <= max_chars {
        joined
    } else {
        let skip = joined.chars().count().saturating_sub(max_chars);
        joined.chars().skip(skip).collect()
    }
}

/// 【内置内核】【回合起点 Jev 预选】在主模型调用前对未暴露延迟工具、技能与跨会话记忆批量打分，
/// 同步向 TUI 广播实时路由卡片，命中项通过尾部 `<jev-preselect>` 内部消息注入，零改写冻结前缀。
///
/// 参数:
/// - `runtime`: 共享内核运行依赖
/// - `session`: 目标会话状态锁
/// - `session_id`: 当前会话 ID（用于向前端广播 Jev 路由卡片）
/// - `router`: 当前生效的不可变 `ToolRouter`
/// - `user_input`: 本轮用户原始输入文本
///
/// 返回:
/// - 命中资源时返回待追加到消息尾部的内部 `LlmMessage::User`，未命中或降级失败返回 `None`
pub async fn run_turn_jev_preselect(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    router: &ToolRouter,
    user_input: &str,
) -> Option<LlmMessage> {
    let trimmed = user_input.trim();
    if trimmed.is_empty() || !router.jev_routing_enabled() {
        return None;
    }
    let evaluator = runtime.resolve_jev_evaluator()?;

    // 1. 收集尚未暴露的延迟工具、需经 Jev 路由的技能与未注入跨会话记忆候选
    let jev_cfg = runtime.jev_config();
    let (cwd, dialogue, available, candidates, skill_policy, jev_routing_enabled) = {
        let guard = session.lock().await;
        if !guard.jev_routing_enabled {
            return None;
        }
        let cwd = guard.cwd.clone();
        let dialogue = build_recent_dialogue_summary(&guard.tree, jev_cfg.routing.context_chars);
        let available = collect_already_available(router, &guard.tool_visibility);
        let cands = collect_unexposed_candidates(
            router,
            &guard.tool_visibility,
            &guard.skill_policy,
            guard.jev_routing_enabled,
            &cwd,
            &runtime.memories_dir,
        );
        (
            cwd,
            dialogue,
            available,
            cands,
            guard.skill_policy.clone(),
            guard.jev_routing_enabled,
        )
    };
    if candidates.is_empty() {
        return None;
    }

    // 2. 广播开始卡片并执行单次批量 System One Noul 评估（超时或异常平滑降级，不阻断主对话）
    let counts = CandidateCounts::from_candidates(&candidates);
    let call_id = format!("jev-route-{}", generate_entry_id());
    let started = Instant::now();
    emit_jev_route_start(
        &runtime.event_tx,
        session_id,
        &call_id,
        counts,
        jev_cfg.routing.threshold,
    );

    let state = build_routing_state(trimmed, &dialogue, &available);
    let questions = build_routing_questions(&candidates);
    let timeout = Duration::from_secs(jev_cfg.routing.timeout_seconds);
    let answers = match evaluate_nouls(evaluator.as_ref(), &state, &questions, timeout).await {
        Ok(ans) => ans,
        Err(err) => {
            emit_jev_route_degraded(
                &runtime.event_tx,
                session_id,
                &call_id,
                &err.to_string(),
                started.elapsed().as_millis(),
            );
            return None;
        }
    };
    let detailed = select_candidates_detailed(
        &candidates,
        &answers,
        SelectionLimits {
            threshold: jev_cfg.routing.threshold,
            max_tools: jev_cfg.routing.max_tools,
            max_skills: jev_cfg.routing.max_skills,
            max_memories: jev_cfg.routing.max_memories,
        },
    );
    emit_jev_route_finish(
        &runtime.event_tx,
        session_id,
        &call_id,
        &detailed,
        counts,
        jev_cfg.routing.threshold,
        started.elapsed().as_millis(),
    );
    if detailed.selection.is_empty() {
        return None;
    }

    // 3. 更新会话可见性状态并渲染紧凑 `<jev-preselect>` 尾部块（工具带 Schema，技能仅预告简介）
    let body = {
        let mut guard = session.lock().await;
        let rendered = render_preselect_block(
            router,
            &mut guard.tool_visibility,
            &skill_policy,
            jev_routing_enabled,
            &detailed.selection,
            &cwd,
            &runtime.memories_dir,
        );
        if rendered.is_some() {
            persist_tool_visibility(&mut guard, runtime);
        }
        rendered?
    };

    Some(LlmMessage::User {
        content: vec![ContentBlock::Text { text: body }],
        timestamp: chrono::Utc::now().timestamp_millis(),
    })
}

/// 【内置内核】【运行中能力申请】响应模型 `request_capability(need)` 调用：
/// 优先通过 Jev Noul 评估未暴露工具/技能/记忆，Jev 不可用或异常时无缝降级本地 BM25。
pub async fn execute_request_capability(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    router: &ToolRouter,
    need: &str,
) -> ToolOutput {
    let jev_cfg = runtime.jev_config();
    let (cwd, dialogue, available, candidates, skill_policy, jev_routing_enabled) = {
        let guard = session.lock().await;
        let cwd = guard.cwd.clone();
        let dialogue = build_recent_dialogue_summary(&guard.tree, jev_cfg.routing.context_chars);
        let available = collect_already_available(router, &guard.tool_visibility);
        let cands = collect_unexposed_candidates(
            router,
            &guard.tool_visibility,
            &guard.skill_policy,
            guard.jev_routing_enabled,
            &cwd,
            &runtime.memories_dir,
        );
        (
            cwd,
            dialogue,
            available,
            cands,
            guard.skill_policy.clone(),
            guard.jev_routing_enabled,
        )
    };

    // 1. 优先尝试 Jev 语义路由；若未配置密钥或网络报错则降级至本地 BM25
    let started = Instant::now();
    let mut router_tag = "jev";
    let mut scored_hits = Vec::new();
    let selection = if let Some(evaluator) = runtime.resolve_jev_evaluator()
        && !candidates.is_empty()
    {
        let state = build_routing_state(need, &dialogue, &available);
        let questions = build_routing_questions(&candidates);
        let timeout = Duration::from_secs(jev_cfg.routing.timeout_seconds);
        match evaluate_nouls(evaluator.as_ref(), &state, &questions, timeout).await {
            Ok(answers) => {
                let detailed = select_candidates_detailed(
                    &candidates,
                    &answers,
                    SelectionLimits {
                        threshold: jev_cfg.routing.threshold,
                        max_tools: jev_cfg.routing.max_tools,
                        max_skills: jev_cfg.routing.max_skills,
                        max_memories: jev_cfg.routing.max_memories,
                    },
                );
                scored_hits = detailed.selected;
                detailed.selection
            }
            Err(_) => {
                router_tag = "bm25-fallback";
                bm25_fallback_selection(
                    router,
                    &skill_policy,
                    jev_routing_enabled,
                    &cwd,
                    &runtime.memories_dir,
                    need,
                )
            }
        }
    } else {
        router_tag = "bm25-fallback";
        bm25_fallback_selection(
            router,
            &skill_policy,
            jev_routing_enabled,
            &cwd,
            &runtime.memories_dir,
            need,
        )
    };

    // 2. 解锁命中工具（返回完整 Schema）并直接读取命中技能/记忆正文，技能按 sai 内置与外部分区
    let mut tools_json = Vec::new();
    let mut sai_builtin_skills_json = Vec::new();
    let mut skills_json = Vec::new();
    let mut memories_json = Vec::new();
    {
        let mut guard = session.lock().await;
        let mut changed = false;
        for name in &selection.tools {
            if let Some(entry) = router.get(name) {
                if guard.tool_visibility.mark_tool_loaded(name.clone()) {
                    changed = true;
                }
                tools_json.push(json!({
                    "name": entry.name,
                    "namespace": entry.namespace,
                    "description": entry.schema.description,
                    "signature": entry.ts_signature,
                    "parameters": entry.schema.parameters,
                }));
            }
        }
        for skill_name in &selection.skills {
            if let Some((source, canonical, loc, doc)) = read_skill_document_with_policy(
                &cwd,
                skill_name,
                &skill_policy,
                jev_routing_enabled,
            ) {
                if guard.tool_visibility.mark_skill_loaded(canonical.clone()) {
                    changed = true;
                }
                let item = json!({
                    "name": canonical,
                    "source": source,
                    "location": loc,
                    "content": doc,
                });
                if source == "sai-builtin" {
                    sai_builtin_skills_json.push(item);
                } else {
                    skills_json.push(item);
                }
            }
        }
        for mem_name in &selection.memories {
            if let Ok((scope, key, doc)) =
                read_candidate_memory(&runtime.memories_dir, &cwd, mem_name)
            {
                if guard
                    .tool_visibility
                    .mark_memory_announced(mem_name.clone())
                {
                    changed = true;
                }
                memories_json.push(json!({
                    "scope": scope.as_str(),
                    "name": key,
                    "content": doc,
                }));
            }
        }
        if changed {
            persist_tool_visibility(&mut guard, runtime);
        }
    }

    let instruction = if tools_json.is_empty()
        && sai_builtin_skills_json.is_empty()
        && skills_json.is_empty()
        && memories_json.is_empty()
    {
        "No additional deferred tool, skill, or memory matched this capability request. Continue with currently available tools or refine your description."
    } else {
        call_instruction_for_mode(router.mode())
    };
    let elapsed_ms = started.elapsed().as_millis();
    let router_label = if router_tag == "jev" {
        "Jev 语义路由"
    } else {
        "BM25 离线降级"
    };
    let mut display_lines = vec![format!(
        "路由引擎: {router_label} | 耗时: {elapsed_ms}ms | 需求: {}",
        clip_inline(need, 72)
    )];
    if !scored_hits.is_empty() {
        for item in &scored_hits {
            let tag = match item.kind {
                CandidateKind::Tool => "工具",
                CandidateKind::Skill => "技能",
                CandidateKind::Memory => "记忆",
            };
            display_lines.push(format!(
                "  [{tag}] {}  p={:.2}",
                item.name, item.probability
            ));
        }
    } else {
        if !selection.tools.is_empty() {
            display_lines.push(format!("  [工具] {}", selection.tools.join(", ")));
        }
        if !selection.skills.is_empty() {
            display_lines.push(format!("  [技能] {}", selection.skills.join(", ")));
        }
        if !selection.memories.is_empty() {
            display_lines.push(format!("  [记忆] {}", selection.memories.join(", ")));
        }
    }
    if display_lines.len() == 1 {
        display_lines.push("命中结果: 未匹配新增工具、技能或记忆".into());
    }

    let mut out = ToolOutput::ok_text(
        serde_json::to_string_pretty(&json!({
            "ok": true,
            "router": router_tag,
            "tools": tools_json,
            "sai_builtin_skills": sai_builtin_skills_json,
            "skills": skills_json,
            "memories": memories_json,
            "instruction": instruction,
        }))
        .unwrap_or_default(),
    );
    out.display_output = display_lines.join("\n");
    out
}

fn collect_already_available(
    router: &ToolRouter,
    visibility: &SessionToolVisibility,
) -> Vec<String> {
    let mut out: Vec<String> = router
        .direct_names()
        .into_iter()
        .map(String::from)
        .collect();
    for name in &visibility.loaded_tools {
        if !out.contains(name) {
            out.push(name.clone());
        }
    }
    for skill in &visibility.loaded_skills {
        out.push(format!("skill:{skill}"));
    }
    out
}

fn collect_unexposed_candidates(
    router: &ToolRouter,
    visibility: &SessionToolVisibility,
    skill_policy: &SkillPolicyConfig,
    jev_routing_enabled: bool,
    cwd: &str,
    memories_dir: &std::path::Path,
) -> Vec<Candidate> {
    let mut all = Vec::new();
    for entry in router.deferred_entries() {
        all.push(Candidate::new(
            CandidateKind::Tool,
            entry.name.clone(),
            &entry.schema.description,
        ));
    }
    for skill in discover_kernel_skills(cwd) {
        let exp = skill_policy.resolve_for_entry(&skill, jev_routing_enabled);
        if !exp.participates_in_jev_routing() {
            continue;
        }
        let desc = if skill.is_sai_builtin() {
            format!("[sai-builtin] {}", skill.description)
        } else {
            skill.description
        };
        all.push(Candidate::new(CandidateKind::Skill, skill.name, &desc));
    }
    for mem in list_scoped_memory_summaries(memories_dir, Some(cwd), None) {
        let cand_name = memory_candidate_key(mem.scope, &mem.name);
        let desc = format!("[{}] {}", mem.scope.as_str(), mem.summary);
        all.push(Candidate::new(CandidateKind::Memory, cand_name, &desc));
    }
    pending_candidates(all, |cand| match cand.kind {
        CandidateKind::Tool => visibility.is_tool_loaded(&cand.name),
        CandidateKind::Skill => {
            visibility.loaded_skills.contains(&cand.name)
                || visibility.announced_skills.contains(&cand.name)
        }
        CandidateKind::Memory => visibility.announced_memories.contains(&cand.name),
    })
}

fn render_preselect_block(
    router: &ToolRouter,
    visibility: &mut SessionToolVisibility,
    skill_policy: &SkillPolicyConfig,
    jev_routing_enabled: bool,
    selection: &Selection,
    cwd: &str,
    memories_dir: &std::path::Path,
) -> Option<String> {
    let mut tools_json = Vec::new();
    for name in &selection.tools {
        if visibility.is_tool_loaded(name) {
            continue;
        }
        if let Some(entry) = router.get(name) {
            visibility.mark_tool_loaded(entry.name.clone());
            tools_json.push(json!({
                "name": entry.name,
                "namespace": entry.namespace,
                "description": entry.schema.description,
                "signature": entry.ts_signature,
                "parameters": entry.schema.parameters,
            }));
        }
    }

    let skills_catalog = if selection.skills.is_empty() {
        Vec::new()
    } else {
        discover_kernel_skills(cwd)
    };
    let mut sai_builtin_skills_json = Vec::new();
    let mut skills_json = Vec::new();
    for name in &selection.skills {
        if visibility.loaded_skills.contains(name) || visibility.announced_skills.contains(name) {
            continue;
        }
        if let Some(entry) = skills_catalog
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
        {
            let exp = skill_policy.resolve_for_entry(entry, jev_routing_enabled);
            if exp.is_hidden() {
                continue;
            }
            visibility.mark_skill_announced(entry.name.clone());
            let item = json!({
                "name": entry.name,
                "source": entry.source_tag(),
                "exposure": exp.as_str(),
                "location": entry.location_display(),
                "description": entry.description,
            });
            if entry.is_sai_builtin() {
                sai_builtin_skills_json.push(item);
            } else {
                skills_json.push(item);
            }
        }
    }

    let mut memories_json = Vec::new();
    for name in &selection.memories {
        if visibility.announced_memories.contains(name) {
            continue;
        }
        if let Ok((scope, key, doc)) = read_candidate_memory(memories_dir, cwd, name) {
            visibility.mark_memory_announced(name.clone());
            let excerpt: String = doc.chars().take(800).collect();
            memories_json.push(json!({
                "scope": scope.as_str(),
                "name": key,
                "excerpt": excerpt,
            }));
        }
    }

    if tools_json.is_empty()
        && sai_builtin_skills_json.is_empty()
        && skills_json.is_empty()
        && memories_json.is_empty()
    {
        return None;
    }

    let payload = json!({
        "router": "jev",
        "tools": tools_json,
        "sai_builtin_skills": sai_builtin_skills_json,
        "skills": skills_json,
        "memories": memories_json,
        "instruction": format!(
            "{} Listed skills include name and description only; call `skills_read` (or `read` on `builtin://sai/...` for built-in sai skills) when needed.",
            call_instruction_for_mode(router.mode())
        ),
    });
    Some(format!(
        "<jev-preselect>\n{}\n</jev-preselect>",
        serde_json::to_string_pretty(&payload).unwrap_or_default()
    ))
}

fn bm25_fallback_selection(
    router: &ToolRouter,
    skill_policy: &SkillPolicyConfig,
    jev_routing_enabled: bool,
    cwd: &str,
    memories_dir: &std::path::Path,
    query: &str,
) -> Selection {
    let tools = router
        .search_deferred_tools(query, 4)
        .into_iter()
        .map(|h| h.name)
        .collect();
    let skills_all: Vec<_> = discover_kernel_skills(cwd)
        .into_iter()
        .filter(|s| {
            !skill_policy
                .resolve_for_entry(s, jev_routing_enabled)
                .is_hidden()
        })
        .collect();
    let skill_docs: Vec<Bm25Doc> = skills_all
        .iter()
        .map(|s| Bm25Doc::new(format!("{} {}", s.name, s.description)))
        .collect();
    let skills = score_bm25_docs(&skill_docs, query, 2)
        .into_iter()
        .map(|(i, _)| skills_all[i].name.clone())
        .collect();
    let memories = search_scoped_memories_bm25(memories_dir, Some(cwd), None, query, 2)
        .into_iter()
        .map(|(m, _, _)| memory_candidate_key(m.scope, &m.name))
        .collect();
    Selection {
        tools,
        skills,
        memories,
    }
}

/// 生成 Jev 记忆候选键：项目记忆带 `project:` 前缀隔离，全局记忆保持裸名以向后兼容。
fn memory_candidate_key(scope: MemoryScope, name: &str) -> String {
    match scope {
        MemoryScope::Project => scope.scoped_key(name),
        MemoryScope::Global => name.to_string(),
    }
}

/// 按候选键精准读取对应作用域记忆（未带前缀时优先读全局并兼容回退项目记忆）。
fn read_candidate_memory(
    memories_dir: &std::path::Path,
    cwd: &str,
    cand_key: &str,
) -> Result<(MemoryScope, String, String), String> {
    let (prefix_scope, pure) = split_scoped_name(cand_key);
    if let Some(scope) = prefix_scope {
        return read_scoped_memory(memories_dir, Some(cwd), pure, Some(scope));
    }
    read_scoped_memory(memories_dir, Some(cwd), pure, Some(MemoryScope::Global))
        .or_else(|_| read_scoped_memory(memories_dir, Some(cwd), pure, None))
}

fn call_instruction_for_mode(mode: ToolMode) -> &'static str {
    match mode {
        ToolMode::CodeModeOnly => {
            "Invoke unlocked tools inside Code Mode `exec` via `await tools.<name>(args)`."
        }
        ToolMode::CodeMode => {
            "Invoke unlocked tools via `invoke_tool({ \"tool_name\": \"<name>\", \"arguments\": {...} })` or inside `exec` via `await tools.<name>(args)`."
        }
        ToolMode::Direct => {
            "Invoke unlocked tools via `invoke_tool({ \"tool_name\": \"<name>\", \"arguments\": {...} })`."
        }
    }
}

fn join_text_blocks(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn clip_inline(text: &str, max_chars: usize) -> String {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        compact
    } else {
        let head: String = compact.chars().take(max_chars).collect();
        format!("{head}…")
    }
}
