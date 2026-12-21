//! 【内置内核】【会话分支树检视与原地跳转】负责将 `SessionTree` 导出为带父子拓扑、
//! 激活路径标记与节点完整详情的 `SessionTreeSnapshot`，并统一承接 `/tree` 交互跳转、
//! 文本直达跳转后的时间线回放以及按节点分叉新会话。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::acp::{
    SessionSummary, SessionTreeNavigated, SessionTreeNode, SessionTreeNodeKind, SessionTreeSnapshot,
};

use super::agent::BuiltinSession;
use super::agent::compaction_driver::current_fixed_prefix_tokens;
use super::agent::jev_bridge::{is_internal_jev_preselect, restore_tool_visibility};
use super::agent::loop_runner::{LoopRuntime, persist_entry_best_effort};
use super::agent::runtime_context::{is_internal_context_message, restore_frozen_system_prompt};
use super::ai::{ContentBlock, LlmMessage};
use super::session::jsonl_store::JsonlSessionStore;
use super::session::render::is_tree_internal_entry;
use super::session::{SessionEntry, SessionEntryKind, SessionTree};

/// 【内置内核】【构建会话分支树快照】对 `Leaf`、`SessionInfo` 与内部上下文节点透明穿透父指针，
/// 返回以虚拟 `root` 为首项、按 DFS 先序排列的完整可导航树快照。
///
/// 参数:
/// - `guard`: 目标内置会话只读锁守卫
///
/// 返回:
/// - 供 TUI `/tree` 全屏交互视图渲染的 `SessionTreeSnapshot`
pub(super) fn build_session_tree_snapshot(guard: &BuiltinSession) -> SessionTreeSnapshot {
    let tree = &guard.tree;

    // 1. 记录需透明跳过的内部节点父指针映射（确保孤立元数据不打断树血缘）
    let mut skipped_parent: HashMap<&str, Option<&str>> = HashMap::new();
    for entry in &tree.entries {
        if matches!(
            entry.kind,
            SessionEntryKind::Leaf { .. } | SessionEntryKind::SessionInfo { .. }
        ) || is_tree_internal_entry(entry)
        {
            skipped_parent.insert(entry.id.as_str(), entry.parent_id.as_deref());
        }
    }
    let max_hops = tree.entries.len();

    // 2. 构建可见节点父子邻接表并确定穿透后的激活叶节点与激活路径集合
    let mut children: HashMap<Option<&str>, Vec<&SessionEntry>> = HashMap::new();
    let mut visible_ids: Vec<&str> = Vec::new();
    for entry in &tree.entries {
        if skipped_parent.contains_key(entry.id.as_str()) {
            continue;
        }
        let parent = resolve_visible_parent(&skipped_parent, max_hops, entry.parent_id.as_deref());
        children.entry(parent).or_default().push(entry);
        visible_ids.push(entry.id.as_str());
    }

    let active_leaf = resolve_visible_parent(&skipped_parent, max_hops, tree.leaf_id.as_deref())
        .map(String::from);
    let mut active_path_ids: HashSet<String> = HashSet::new();
    for entry in tree.path_to_leaf() {
        if !skipped_parent.contains_key(entry.id.as_str()) {
            active_path_ids.insert(entry.id.clone());
        }
    }

    let leaf_tip_count = visible_ids
        .iter()
        .filter(|&&id| children.get(&Some(id)).is_none_or(Vec::is_empty))
        .count()
        .max(usize::from(!visible_ids.is_empty()));

    let root_children = children.get(&None).map_or(0, Vec::len);
    let session_title = tree.derived_title();
    let root_detail = format!(
        "## 会话起点（空根）\n\n- **会话 ID**: `{}`\n- **工作目录**: `{}`\n- **历史节点总数**: {}\n- **独立分支数**: {}\n\n跳转至此节点将回到空白会话起点（不删除任何既有历史分支，可随时再次通过 `/tree` 切回）。",
        tree.header.id,
        guard.cwd,
        visible_ids.len(),
        leaf_tip_count
    );

    // 3. 压入虚拟起点节点并先序遍历构建全部可见节点快照
    let mut nodes = Vec::with_capacity(visible_ids.len() + 1);
    nodes.push(SessionTreeNode {
        id: "root".into(),
        short_id: "root".into(),
        parent_id: None,
        depth: 0,
        kind: SessionTreeNodeKind::Root,
        has_tool_calls: false,
        timestamp: tree.header.timestamp.clone(),
        summary: if session_title.is_empty() {
            "会话起点（空根）".into()
        } else {
            format!("会话起点 · {session_title}")
        },
        detail_markdown: root_detail,
        user_text: None,
        is_active_leaf: active_leaf.is_none(),
        on_active_path: true,
        child_count: root_children,
    });

    collect_tree_nodes_dfs(
        None,
        "root",
        1,
        &children,
        active_leaf.as_deref(),
        &active_path_ids,
        &mut nodes,
    );

    SessionTreeSnapshot {
        session_id: tree.header.id.clone(),
        session_title,
        cwd: guard.cwd.clone(),
        active_leaf_id: active_leaf,
        total_entries: tree.entries.len(),
        branch_count: leaf_tip_count,
        nodes,
    }
}

/// 【内置内核】【原地切换会话分支并生成回放】校验目标节点、落盘 `Leaf` 指针、
/// 同步恢复冻结系统提示词/工具可见性/模型与思考等级/压缩与目标状态，并生成新分支完整回放事件。
///
/// 参数:
/// - `guard`: 目标内置会话可变锁守卫
/// - `runtime`: 共享内核运行依赖
/// - `store`: 可选持久化会话仓库
/// - `session_id`: 当前会话 ID
/// - `target`: 目标节点 ID（支持前缀或 `"root"`）
///
/// 返回:
/// - 成功返回供 TUI 重建对话时间线的 `SessionTreeNavigated`，失败返回中文错误说明
pub(super) fn navigate_session_tree_in_place(
    guard: &mut BuiltinSession,
    runtime: &LoopRuntime,
    store: &Option<JsonlSessionStore>,
    session_id: &str,
    target: &str,
) -> Result<SessionTreeNavigated, String> {
    if guard.active_turn.is_some() {
        return Err("当前回合仍在执行中，请先停止或等待结束后再切换分支".into());
    }

    // 1. 解析目标节点（支持 `"__before_user_turn__:<idx>"` 自动定位对应用户消息父节点），切换叶指针并持久化 `Leaf`
    let resolved_target = resolve_navigation_target(&guard.tree, target)?;
    let leaf_entry = guard.tree.navigate_to(&resolved_target)?;
    persist_entry_best_effort(store, guard.file_path.as_deref(), &leaf_entry);

    // 2. 按新分支路径恢复冻结提示词、工具可见性、模型、思考等级、压缩与目标状态
    let (restored_sp, restored_vis) = {
        let path = guard.tree.path_to_leaf();
        (
            restore_frozen_system_prompt(&path),
            restore_tool_visibility(&path),
        )
    };
    guard.frozen_system_prompt = restored_sp;
    guard.tool_visibility = restored_vis;

    let ctx = guard.tree.build_context();
    if let Some((provider, model_id)) = ctx.model {
        let full_key = format!("{provider}/{model_id}");
        let found = runtime
            .config
            .with_registry(|reg| reg.find_or_derive(&full_key));
        if let Some(m) = found {
            guard.model = m;
        }
    }
    if let Some(lvl) = ctx.thinking {
        guard.thinking = guard.model.clamp_thinking(lvl);
    }
    guard.sync_compaction_state(&runtime.tools);
    guard.sync_goal_state(&runtime.tools);
    guard.runtime_context.initialized = false;

    // 3. 计算新分支上下文占用、配置选项快照与完整时间线回放序列
    let updates = guard.tree.replay_updates();
    let fixed_prefix = current_fixed_prefix_tokens(guard, runtime);
    let used_tokens = if guard.tree.leaf_id.is_none() {
        0
    } else {
        guard
            .tree
            .estimate_context_tokens_with_overhead(fixed_prefix)
    };
    let context_window = guard.model.effective_context_window();
    let config_options = runtime.config.with_registry(|reg| {
        reg.build_config_options(&guard.model, guard.thinking, guard.mode.as_str())
    });

    Ok(SessionTreeNavigated {
        session_id: session_id.to_string(),
        target_leaf_id: guard.tree.leaf_id.clone(),
        updates,
        used_tokens,
        context_window,
        current_mode: guard.mode.as_str().to_string(),
        model_name: Some(guard.model.name.clone()),
        config_options,
    })
}

/// 【内置内核】【从指定节点分叉独立新会话】拷贝根至目标节点的路径生成独立会话文件并返回最新会话列表。
///
/// 参数:
/// - `guard`: 源会话只读锁守卫
/// - `store`: 可选持久化会话仓库
/// - `target_id`: 目标节点 ID 或前缀（`None` 或 `"root"` 时按规则处理）
///
/// 返回:
/// - 成功返回 `(新会话 ID, 落盘路径, 最新会话列表)`
pub(super) fn fork_session_from_node(
    guard: &BuiltinSession,
    store: &Option<JsonlSessionStore>,
    target_id: Option<&str>,
) -> Result<(String, PathBuf, Vec<SessionSummary>), String> {
    let target = target_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("root"));
    let forked = guard.tree.fork_from(target, guard.cwd.clone())?;
    let forked_id = forked.header.id.clone();
    let Some(st) = store.as_ref() else {
        return Err("当前为临时内存模式，未启用磁盘会话持久化，无法落盘分叉。".into());
    };
    let path = st
        .create(&forked)
        .map_err(|err| format!("分叉落盘失败：{err}"))?;
    let list = st.list(None);
    Ok((forked_id, path, list))
}

fn collect_tree_nodes_dfs(
    parent_key: Option<&str>,
    visible_parent_id: &str,
    depth: usize,
    children: &HashMap<Option<&str>, Vec<&SessionEntry>>,
    active_leaf: Option<&str>,
    active_path_ids: &HashSet<String>,
    out: &mut Vec<SessionTreeNode>,
) {
    let Some(list) = children.get(&parent_key) else {
        return;
    };
    for entry in list {
        let short_id = entry.id[..entry.id.len().min(8)].to_string();
        let child_count = children.get(&Some(entry.id.as_str())).map_or(0, Vec::len);
        let is_active_leaf = active_leaf == Some(entry.id.as_str());
        let on_active_path = active_path_ids.contains(&entry.id);
        let (kind, summary, detail_markdown, user_text) = describe_entry(
            entry,
            &short_id,
            depth,
            child_count,
            is_active_leaf,
            on_active_path,
        );
        let has_tool_calls = matches!(
            &entry.kind,
            SessionEntryKind::Message {
                message: LlmMessage::Assistant(asst),
            } if !asst.tool_calls().is_empty()
        );
        out.push(SessionTreeNode {
            id: entry.id.clone(),
            short_id,
            parent_id: Some(visible_parent_id.to_string()),
            depth,
            kind,
            has_tool_calls,
            timestamp: entry.timestamp.clone(),
            summary,
            detail_markdown,
            user_text,
            is_active_leaf,
            on_active_path,
            child_count,
        });
        collect_tree_nodes_dfs(
            Some(entry.id.as_str()),
            &entry.id,
            depth + 1,
            children,
            active_leaf,
            active_path_ids,
            out,
        );
    }
}

fn describe_entry(
    entry: &SessionEntry,
    short_id: &str,
    depth: usize,
    child_count: usize,
    is_active_leaf: bool,
    on_active_path: bool,
) -> (SessionTreeNodeKind, String, String, Option<String>) {
    let status_tag = if is_active_leaf {
        "当前激活叶节点"
    } else if on_active_path {
        "当前激活分支路径"
    } else {
        "历史分支节点"
    };
    let branch_note = if child_count > 1 {
        format!(" · 分叉点（{child_count} 条子分支）")
    } else {
        String::new()
    };
    let header_meta = format!(
        "- **节点 ID**: `{}` (`{short_id}`)\n- **深度**: 第 {depth} 层 · **状态**: {status_tag}{branch_note}\n- **时间**: `{}`\n",
        entry.id, entry.timestamp
    );

    match &entry.kind {
        SessionEntryKind::Message { message } => match message {
            LlmMessage::User { content, .. } => {
                let mut text_parts = Vec::new();
                let mut image_count = 0usize;
                for b in content {
                    match b {
                        ContentBlock::Text { text } if !text.trim().is_empty() => {
                            text_parts.push(text.as_str());
                        }
                        ContentBlock::Image { .. } => image_count += 1,
                        _ => {}
                    }
                }
                let full_text = text_parts.join("\n");
                let summary = if full_text.is_empty() && image_count > 0 {
                    format!("[{image_count} 张图片]")
                } else if image_count > 0 {
                    format!("{} [+{image_count}图]", preview_inline(&full_text, 48))
                } else {
                    preview_inline(&full_text, 56)
                };
                let body = if full_text.is_empty() {
                    format!("*(附带 {image_count} 张图片)*")
                } else {
                    clip_markdown_body(&full_text, 4000)
                };
                let detail = format!("## 用户消息\n\n{header_meta}\n---\n\n{body}");
                (SessionTreeNodeKind::User, summary, detail, Some(full_text))
            }
            LlmMessage::Assistant(asst) => {
                let text = asst.joined_text();
                let calls = asst.tool_calls();
                let summary = if calls.is_empty() {
                    preview_inline(&text, 56)
                } else if text.trim().is_empty() {
                    let names: Vec<&str> =
                        calls.iter().take(3).map(|(_, n, _)| n.as_str()).collect();
                    let extra = calls.len().saturating_sub(3);
                    if extra > 0 {
                        format!("调用工具: {}, … (+{extra})", names.join(", "))
                    } else {
                        format!("调用工具: {}", names.join(", "))
                    }
                } else {
                    format!("{} (+{} 工具)", preview_inline(&text, 42), calls.len())
                };
                let mut detail = format!(
                    "## 助手回复\n\n{header_meta}- **模型**: `{}/{}`\n",
                    asst.provider, asst.model
                );
                if !text.trim().is_empty() {
                    detail.push_str("\n---\n\n");
                    detail.push_str(&clip_markdown_body(&text, 4000));
                }
                if !calls.is_empty() {
                    detail.push_str("\n\n### 工具调用\n");
                    for (_, name, args) in calls.iter().take(8) {
                        let args_preview = serde_json::to_string(args).unwrap_or_default();
                        detail.push_str(&format!(
                            "\n- `{name}`: `{}`",
                            preview_inline(&args_preview, 120)
                        ));
                    }
                    if calls.len() > 8 {
                        detail.push_str(&format!("\n- *(其余 {} 项调用已省略)*", calls.len() - 8));
                    }
                }
                (SessionTreeNodeKind::Assistant, summary, detail, None)
            }
            LlmMessage::ToolResult {
                tool_name,
                content,
                is_error,
                ..
            } => {
                let text = content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let st = if *is_error { "失败" } else { "成功" };
                let summary = format!("{tool_name} ({st}): {}", preview_inline(&text, 36));
                let body = clip_markdown_body(&text, 2400);
                let detail = format!(
                    "## 工具结果 · `{tool_name}`\n\n{header_meta}- **执行结果**: {st}\n\n```text\n{body}\n```"
                );
                (SessionTreeNodeKind::ToolResult, summary, detail, None)
            }
        },
        SessionEntryKind::Compaction {
            summary,
            tokens_before,
            incremental,
            is_snip,
            is_freehand_handoff,
            read_files,
            modified_files,
            ..
        } => {
            let tag = if *is_freehand_handoff {
                "FreeHand 上下文交接"
            } else if *is_snip {
                "L4 Snip 截断"
            } else if *incremental {
                "L2 增量压缩"
            } else {
                "L2 全量压缩"
            };
            let line = format!("{tag}（压缩前 ~{tokens_before} tokens）");
            let mut detail = format!(
                "## 上下文压缩检查点\n\n{header_meta}- **类型**: {tag}\n- **压缩前占用**: ~{tokens_before} tokens\n"
            );
            if !read_files.is_empty() {
                detail.push_str(&format!("- **读取文件**: {} 个\n", read_files.len()));
            }
            if !modified_files.is_empty() {
                detail.push_str(&format!("- **修改文件**: {} 个\n", modified_files.len()));
            }
            detail.push_str("\n---\n\n");
            detail.push_str(&clip_markdown_body(summary, 3500));
            (SessionTreeNodeKind::Compaction, line, detail, None)
        }
        SessionEntryKind::MicroCompact {
            folded_tool_results,
            offloaded_image_entries,
            tokens_saved,
            reason,
        } => {
            let line = format!(
                "微压缩({reason}): 折叠 {} 工具 / 卸载 {} 图 / 省 ~{tokens_saved} tok",
                folded_tool_results.len(),
                offloaded_image_entries.len()
            );
            let detail = format!("## 微压缩叠加层\n\n{header_meta}\n{line}");
            (SessionTreeNodeKind::MicroCompact, line, detail, None)
        }
        SessionEntryKind::GoalSnapshot { goal } => match goal {
            Some(g) => {
                let line = format!(
                    "[{}] {}",
                    g.status.display_label(),
                    preview_inline(&g.objective, 44)
                );
                let detail = format!(
                    "## 长程目标快照\n\n{header_meta}- **状态**: `{}`\n- **已耗 Token**: {}\n\n---\n\n{}",
                    g.status.display_label(),
                    g.tokens_used,
                    clip_markdown_body(&g.objective, 2400)
                );
                (SessionTreeNodeKind::Goal, line, detail, None)
            }
            None => (
                SessionTreeNodeKind::Goal,
                "已清除长程目标".into(),
                format!("## 长程目标快照\n\n{header_meta}\n已清除当前会话目标。"),
                None,
            ),
        },
        SessionEntryKind::TurnMetrics { metrics } => {
            let line = format!("回合统计 · {}", metrics.model_label);
            let detail = format!(
                "## 回合统计\n\n{header_meta}- **模型**: `{}`\n- **耗时**: {} ms\n- **TTFT**: {}",
                metrics.model_label,
                metrics.elapsed_ms,
                metrics
                    .ttft_ms
                    .map_or_else(|| "N/A".into(), |ms| format!("{ms} ms")),
            );
            (SessionTreeNodeKind::Root, line, detail, None)
        }
        SessionEntryKind::ModelChange { provider, model_id } => {
            let line = format!("切换模型 -> {provider}/{model_id}");
            let detail = format!("## 模型切换\n\n{header_meta}\n目标模型：`{provider}/{model_id}`");
            (SessionTreeNodeKind::ModelChange, line, detail, None)
        }
        SessionEntryKind::ThinkingLevelChange { level } => {
            let line = format!("思考等级 -> {}", level.as_str());
            let detail = format!(
                "## 思考等级切换\n\n{header_meta}\n目标等级：`{}`",
                level.as_str()
            );
            (SessionTreeNodeKind::ThinkingChange, line, detail, None)
        }
        SessionEntryKind::SessionInfo { title, .. } => (
            SessionTreeNodeKind::Root,
            title.clone(),
            format!("## 会话标题\n\n{header_meta}\n{title}"),
            None,
        ),
        SessionEntryKind::SystemPromptSnapshot { .. }
        | SessionEntryKind::ToolVisibility { .. }
        | SessionEntryKind::ContextEdit { .. }
        | SessionEntryKind::Leaf { .. } => (
            SessionTreeNodeKind::Root,
            "内部元数据".into(),
            format!("## 内部元数据\n\n{header_meta}"),
            None,
        ),
    }
}

fn resolve_visible_parent<'a>(
    skipped_parent: &HashMap<&'a str, Option<&'a str>>,
    max_hops: usize,
    mut cursor: Option<&'a str>,
) -> Option<&'a str> {
    let mut hops = 0usize;
    while let Some(id) = cursor {
        if hops > max_hops {
            return None;
        }
        hops += 1;
        if let Some(&grandparent) = skipped_parent.get(id) {
            cursor = grandparent;
        } else {
            return Some(id);
        }
    }
    None
}

fn preview_inline(text: &str, max_chars: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= max_chars {
        joined
    } else {
        let head: String = joined.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

fn clip_markdown_body(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let head: String = text.chars().take(max_chars).collect();
        format!("{head}\n\n*(内容较长，已截断预览)*")
    }
}

/// 将虚拟目标 `"__before_user_turn__:<idx>"` 解析为当前分支中第 `idx` 条可见用户消息的真实父节点 ID（首轮返回 `"root"`）；
/// 其余普通目标字符串原样返回。
///
/// 参数:
/// - `tree`: 当前会话分支树
/// - `target`: 原始导航目标字符串
///
/// 返回:
/// - 解析后的目标节点 ID 或 `"root"`
pub(super) fn resolve_navigation_target(
    tree: &SessionTree,
    target: &str,
) -> Result<String, String> {
    let trimmed = target.trim();
    let Some(raw_idx) = trimmed.strip_prefix("__before_user_turn__:") else {
        return Ok(trimmed.to_owned());
    };
    let turn_idx: usize = raw_idx
        .trim()
        .parse()
        .map_err(|_| format!("无效的历史用户消息轮次索引：{raw_idx}"))?;

    // 1. 按与 `replay_updates` 一致的可见性规则收集当前激活路径上的全部用户消息位置
    let path = tree.path_to_leaf();
    let visible_users: Vec<usize> = path
        .iter()
        .enumerate()
        .filter(|(_, entry)| is_visible_user_entry(entry))
        .map(|(pos, _)| pos)
        .collect();

    let Some(&user_pos) = visible_users.get(turn_idx) else {
        return Err(format!(
            "当前分支中不存在第 {} 条用户消息（共 {} 条）",
            turn_idx + 1,
            visible_users.len()
        ));
    };

    // 2. 沿激活路径向上跳过内部上下文注入与元数据节点，定位上一轮真实的父节点
    for prev in path[..user_pos].iter().rev() {
        if matches!(
            prev.kind,
            SessionEntryKind::Leaf { .. } | SessionEntryKind::SessionInfo { .. }
        ) || is_tree_internal_entry(prev)
        {
            continue;
        }
        return Ok(prev.id.clone());
    }
    Ok("root".to_owned())
}

/// 判断会话树节点是否对应时间线中可见的一条用户消息（跳过内部上下文注入与 Jev 预选节点）。
fn is_visible_user_entry(entry: &SessionEntry) -> bool {
    let SessionEntryKind::Message {
        message: LlmMessage::User { content, .. },
    } = &entry.kind
    else {
        return false;
    };
    let has_image = content
        .iter()
        .any(|b| matches!(b, ContentBlock::Image { .. }));
    if has_image {
        return true;
    }
    let text = content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    !is_internal_jev_preselect(&text) && !is_internal_context_message(&text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::ai::{AssistantMessage, LlmUsage, StopReason, WireApi};

    fn user_msg(text: &str) -> SessionEntryKind {
        SessionEntryKind::Message {
            message: LlmMessage::User {
                content: vec![ContentBlock::Text {
                    text: text.to_owned(),
                }],
                timestamp: 0,
            },
        }
    }

    fn asst_msg(text: &str) -> SessionEntryKind {
        SessionEntryKind::Message {
            message: LlmMessage::Assistant(AssistantMessage {
                content: vec![ContentBlock::Text {
                    text: text.to_owned(),
                }],
                api: WireApi::OpenAiCompletions,
                provider: "test".into(),
                model: "test-model".into(),
                usage: LlmUsage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 0,
            }),
        }
    }

    #[test]
    fn resolves_before_user_turn_parent_and_forks_sibling_branch_cleanly() {
        let mut tree = SessionTree::new("/tmp/test-tree".into(), None);
        let _u0 = tree.append(user_msg("第一轮问题"));
        let a0 = tree.append(asst_msg("第一轮答复"));
        // 模拟运行期注入的隐藏上下文消息，父指针解析应透明跳过它
        let _ctx = tree.append(user_msg(
            "<runtime-context kind=\"delta\">cwd=/tmp</runtime-context>",
        ));
        let u1 = tree.append(user_msg("第二轮旧问题"));
        let a1 = tree.append(asst_msg("第二轮旧答复"));
        let _u2 = tree.append(user_msg("第三轮问题"));

        assert_eq!(
            resolve_navigation_target(&tree, "__before_user_turn__:0").unwrap(),
            "root"
        );
        assert_eq!(
            resolve_navigation_target(&tree, "__before_user_turn__:1").unwrap(),
            a0.id
        );
        assert_eq!(
            resolve_navigation_target(&tree, "__before_user_turn__:2").unwrap(),
            a1.id
        );
        assert!(resolve_navigation_target(&tree, "__before_user_turn__:3").is_err());

        // 切换到第 2 轮父节点并发送改写后的新消息，形成与旧分支并列的兄弟分支
        let parent = resolve_navigation_target(&tree, "__before_user_turn__:1").unwrap();
        let _leaf = tree.navigate_to(&parent).unwrap();
        let u1_edited = tree.append(user_msg("第二轮改写后的新问题"));
        assert_eq!(u1_edited.parent_id.as_deref(), Some(a0.id.as_str()));
        assert_ne!(u1_edited.id, u1.id);
        let active_texts: Vec<String> = tree
            .path_to_leaf()
            .into_iter()
            .filter_map(|e| match &e.kind {
                SessionEntryKind::Message {
                    message: LlmMessage::User { content, .. },
                } => content.first().and_then(|b| match b {
                    ContentBlock::Text { text } => Some(text.clone()),
                    _ => None,
                }),
                _ => None,
            })
            .collect();
        assert_eq!(
            active_texts,
            vec!["第一轮问题".to_owned(), "第二轮改写后的新问题".to_owned()]
        );
    }
}
