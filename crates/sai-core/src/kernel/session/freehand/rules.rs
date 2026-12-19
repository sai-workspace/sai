//! 【上下文自管理】【编辑安全与交替规则】提供 `drop` 原子工具组解析、严格角色交替约束校验
//! 与部分 `handoff(id)` 保留起点校验，杜绝孤儿工具调用与相邻同侧角色导致的协议错误。

use super::projection::{is_protected_thinking, message_content};
use super::selection::Snapshot;
use std::collections::{HashMap, HashSet};

use crate::kernel::ai::{ContentBlock, LlmMessage};

use super::projection::{EditableEntry, ProjectedBranchEntry, is_sent_message, is_user_like};

/// 按位置收集某条助手消息及其紧随其后配对的全部 `ToolResult`（每个 `tool_call_id` 仅消费一次）。
///
/// 参数:
/// - `entries`: 全部活跃可编辑消息列表
/// - `owner_idx`: 目标助手消息在 `entries` 中的下标
///
/// 返回:
/// - 包含该助手消息及其配对 `ToolResult` 的有序切片副本
pub fn tool_group(entries: &[EditableEntry], owner_idx: usize) -> Vec<EditableEntry> {
    let Some(owner) = entries.get(owner_idx) else {
        return Vec::new();
    };
    let LlmMessage::Assistant(asst) = &owner.message else {
        return Vec::new();
    };
    let mut calls: HashSet<&str> = asst
        .content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::ToolCall { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let mut group = vec![owner.clone()];
    for entry in entries.iter().skip(owner_idx + 1) {
        let LlmMessage::ToolResult { tool_call_id, .. } = &entry.message else {
            break;
        };
        if !calls.remove(tool_call_id.as_str()) {
            break;
        }
        group.push(entry.clone());
    }
    group
}

/// 【上下文自管理】【角色交替约束校验】检查移除 `group_ids`（叠加此前已排队 `all_dropped`）后，
/// 是否会导致发送给上游的对话以 `Assistant` 开头，或将原本被异侧消息隔开的两条同侧消息拼在一起。
///
/// 参数:
/// - `projected`: 当前活跃分支投影
/// - `group_ids`: 本次拟移除的原子组节点 ID 集合
/// - `all_dropped`: 含本次在内的累计拟移除节点 ID 集合
///
/// 返回:
/// - 破坏严格角色交替约束时返回 `true`，安全返回 `false`
pub fn breaks_alternation(
    projected: &[ProjectedBranchEntry],
    group_ids: &HashSet<String>,
    all_dropped: &HashSet<String>,
) -> bool {
    let active: Vec<&ProjectedBranchEntry> = projected
        .iter()
        .filter(|entry| is_sent_message(&entry.message))
        .collect();
    let first_kept = active
        .iter()
        .find(|entry| !all_dropped.contains(&entry.entry_id));
    if let Some(first) = first_kept
        && matches!(first.message, LlmMessage::Assistant(_))
    {
        return true;
    }

    // 1. 仅当被移除片段内包含与前后相邻消息相反的一侧角色时，才会新制造出非法同侧相邻
    let mut group_has_user_side = false;
    let mut group_has_asst_side = false;
    for entry in &active {
        if group_ids.contains(&entry.entry_id) {
            if is_user_like(&entry.message) {
                group_has_user_side = true;
            } else {
                group_has_asst_side = true;
            }
        }
    }

    for (idx, entry) in active.iter().enumerate() {
        if !group_ids.contains(&entry.entry_id) {
            continue;
        }
        let prev = active[..idx]
            .iter()
            .rev()
            .find(|e| !all_dropped.contains(&e.entry_id));
        let next = active[idx + 1..]
            .iter()
            .find(|e| !all_dropped.contains(&e.entry_id));
        if let (Some(p), Some(n)) = (prev, next) {
            let p_user = is_user_like(&p.message);
            let n_user = is_user_like(&n.message);
            if p_user == n_user {
                let opposite_in_group = if p_user {
                    group_has_asst_side
                } else {
                    group_has_user_side
                };
                if opposite_in_group {
                    return true;
                }
            }
        }
    }
    false
}

/// 【上下文自管理】【解析 drop 原子组】根据目标节点类型确定最小无孤儿移除单元，并校验当前回合与角色交替约束。
///
/// 参数:
/// - `all`: 全部活跃可编辑消息
/// - `busy`: 当前正在执行回合所占用的节点 ID 集合（禁止移除）
/// - `projected`: 完整分支投影（用于识别只读检查点/内部上下文边界与角色交替）
/// - `id`: 目标节点 ID
/// - `already_dropped`: 同批次此前已排队的移除节点 ID 集合
///
/// 返回:
/// - 校验通过时返回待移除的完整原子组；不允许移除返回 `None`
pub fn drop_group(
    all: &[EditableEntry],
    busy: &HashSet<String>,
    projected: &[ProjectedBranchEntry],
    id: &str,
    already_dropped: &HashSet<String>,
) -> Option<Vec<EditableEntry>> {
    let target_idx = all
        .iter()
        .position(|entry| entry.id == id && !busy.contains(&entry.id))?;
    let target = &all[target_idx];

    // 1. 用户消息按整段往返移除（截至下一条真实用户消息或任意只读消息）；助手/工具结果按工具配对组移除
    let group: Vec<EditableEntry> = match &target.message {
        LlmMessage::User { .. } => {
            let from = projected.iter().position(|e| e.entry_id == target.id)?;
            let editable_ids: HashSet<&str> = all.iter().map(|e| e.id.as_str()).collect();
            let stop = projected
                .iter()
                .enumerate()
                .skip(from + 1)
                .find(|(_, e)| {
                    is_sent_message(&e.message)
                        && (!editable_ids.contains(e.entry_id.as_str())
                            || matches!(e.message, LlmMessage::User { .. }))
                })
                .map(|(i, _)| i)
                .unwrap_or(projected.len());
            let span: HashSet<&str> = projected[from..stop]
                .iter()
                .map(|e| e.entry_id.as_str())
                .collect();
            all.iter()
                .filter(|e| span.contains(e.id.as_str()))
                .cloned()
                .collect()
        }
        LlmMessage::Assistant(_) => tool_group(all, target_idx),
        LlmMessage::ToolResult { .. } => {
            let owner_idx = all[..target_idx]
                .iter()
                .rposition(|e| matches!(e.message, LlmMessage::Assistant(_)))?;
            tool_group(all, owner_idx)
        }
    };

    // 2. 确认目标仍在组内且未触及当前在途回合
    if !group.iter().any(|e| e.id == target.id) || group.iter().any(|e| busy.contains(&e.id)) {
        return None;
    }

    // 3. 叠加历史排队移除集执行角色交替安全检查
    let group_ids: HashSet<String> = group.iter().map(|e| e.id.clone()).collect();
    let mut next_dropped = already_dropped.clone();
    next_dropped.extend(group_ids.iter().cloned());
    if breaks_alternation(projected, &group_ids, &next_dropped) {
        return None;
    }
    Some(group)
}

/// 校验部分 `handoff(id)` 的保留起点是否合法（必须是 `User` 或 `Assistant`，且前方存在可归档内容）。
///
/// 参数:
/// - `projected`: 完整分支投影
/// - `entries`: 不含当前回合的可编辑活跃消息列表
/// - `id`: 拟保留的起点节点 ID
///
/// 返回:
/// - 合法保留起点返回 `true`
pub fn valid_keep_from(
    projected: &[ProjectedBranchEntry],
    entries: &[EditableEntry],
    id: &str,
) -> bool {
    let Some(idx) = entries.iter().position(|e| e.id == id) else {
        return false;
    };
    if matches!(entries[idx].message, LlmMessage::ToolResult { .. }) {
        return false;
    }
    if idx > 0 {
        return true;
    }
    // 首位可编辑消息仅当其前方存在只读检查点或内部上下文消息时才可作为切分点
    let Some(proj_idx) = projected.iter().position(|e| e.entry_id == id) else {
        return false;
    };
    projected[..proj_idx]
        .iter()
        .any(|e| is_sent_message(&e.message))
}

/// 【上下文自管理】【工具边界】从 snapshot 中按结构化归属和协议调用 ID 构建工具组，返回成员下标及完整性。
fn call_groups(snapshot: &Snapshot<'_>) -> Vec<(Vec<usize>, bool)> {
    let mut owners = HashMap::new();
    let mut pending = HashMap::new();
    let mut groups = Vec::new();
    for (idx, row) in snapshot.rows.iter().enumerate() {
        match &row.message {
            LlmMessage::Assistant(msg) => {
                let calls: HashSet<_> = msg
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::ToolCall { id, .. } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                if calls.is_empty() {
                    continue;
                }
                let group = groups.len();
                if let Some(label) = &row.label {
                    owners.insert(label.number, group);
                }
                for id in &calls {
                    pending.insert(*id, group);
                }
                groups.push((vec![idx], calls));
            }
            LlmMessage::ToolResult { tool_call_id, .. } => {
                let owner = match row.label.as_ref().and_then(|l| l.assistant) {
                    Some(n) => owners.get(&n),
                    None => pending.get(tool_call_id.as_str()),
                };
                if let Some(&g) = owner
                    && groups[g].1.remove(tool_call_id.as_str())
                {
                    groups[g].0.push(idx);
                } else {
                    groups.push((vec![idx], HashSet::from([tool_call_id.as_str()])));
                }
            }
            _ => {}
        }
    }
    groups
        .into_iter()
        .map(|(ids, pending)| (ids, pending.is_empty()))
        .collect()
}

/// 【上下文自管理】【展开移除】将 specs 中的单用户或助手目标扩展为完整组，显式范围绝不扩大，返回原始节点列表。
pub(super) fn expand_drop(
    snapshot: &Snapshot<'_>,
    specs: &[String],
) -> Result<Vec<String>, String> {
    let rows = &snapshot.rows;
    let mut selected = HashSet::new();
    let groups = call_groups(snapshot);
    for spec in specs {
        let targets = snapshot.select(spec)?;
        selected.extend(targets.iter().map(|r| r.entry_id.clone()));
        if spec.contains("..") {
            continue;
        }
        let target = &targets[0];
        let i = rows
            .iter()
            .position(|r| r.entry_id == target.entry_id)
            .unwrap();
        match &target.message {
            LlmMessage::User { .. } if target.sources.is_empty() => {
                for r in &rows[i + 1..] {
                    if !r.editable || matches!(r.message, LlmMessage::User { .. }) {
                        break;
                    }
                    selected.insert(r.entry_id.clone());
                }
            }
            LlmMessage::Assistant(_) => {
                if let Some((ids, _)) = groups.iter().find(|(ids, _)| ids[0] == i) {
                    selected.extend(ids.iter().map(|&j| rows[j].entry_id.clone()));
                }
            }
            _ => {}
        }
    }
    let mut ids = Vec::new();
    for r in rows {
        if selected.contains(&r.entry_id) {
            snapshot.check(std::slice::from_ref(r))?;
            ids.push(r.entry_id.clone());
        }
    }
    Ok(ids)
}

/// 【上下文自管理】【校验完整性】核对 snapshot 上选定的 selected 节点是否截断工具组或触及受保护推理，返回候选边界。
pub(super) fn complete_groups(
    snapshot: &Snapshot<'_>,
    selected: &HashSet<String>,
) -> Result<(), String> {
    let rows = &snapshot.rows;
    for (group, complete) in call_groups(snapshot) {
        let count = group
            .iter()
            .filter(|&&i| selected.contains(&rows[i].entry_id))
            .count();
        if count > 0 && (!complete || count != group.len()) {
            let ids = group
                .iter()
                .map(|&i| rows[i].display_id())
                .collect::<Vec<_>>();
            return Err(format!("incomplete_group: candidates {}", ids.join(",")));
        }
    }
    for row in rows {
        if selected.contains(&row.entry_id)
            && message_content(&row.message)
                .iter()
                .any(is_protected_thinking)
        {
            return Err(format!("protected_reasoning: {}", row.display_id()));
        }
    }
    Ok(())
}
