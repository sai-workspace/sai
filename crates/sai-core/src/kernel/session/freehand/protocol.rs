//! 【上下文自管理】【协议完整性】共用同一组调用边界检查原始选择和编辑后的请求，禁止依赖适配层补全历史。

use super::projection::{ProjectedBranchEntry as Row, is_sent_message, is_user_like};
use super::{FreehandTurnCollector, PendingFreehandAction as Edit, selection::Snapshot};
use crate::kernel::ai::{ContentBlock, LlmMessage};
use std::collections::HashMap;

/// 【上下文自管理】【工具组】按 rows 的实际协议顺序返回每组成员下标及完整性，旧记录无归属时仍需匹配调用 ID 和工具名。
pub(super) fn call_groups(rows: &[Row]) -> Vec<(Vec<usize>, bool)> {
    let mut groups = Vec::new();
    let mut iter = rows.iter().enumerate().peekable();
    while let Some((i, row)) = iter.next() {
        // 1. 【上下文自管理】【组起点】孤立回执自成一个不完整组，不跨用户输入或其他助手寻找所属调用
        let LlmMessage::Assistant(msg) = &row.message else {
            if matches!(row.message, LlmMessage::ToolResult { .. }) {
                groups.push((vec![i], false));
            }
            continue;
        };
        let mut pending = HashMap::new();
        let mut valid = true;
        for block in &msg.content {
            if let ContentBlock::ToolCall { id, name, .. } = block {
                valid &= pending.insert(id, name).is_none();
            }
        }
        if pending.is_empty() {
            continue;
        }
        // 2. 【上下文自管理】【组内配对】同组结果允许乱序，但每个调用只能消费一次，已记录的助手归属必须吻合
        let mut members = vec![i];
        let owner = row.label.as_ref().map(|l| l.number);
        while let Some((j, result)) =
            iter.next_if(|(_, r)| matches!(r.message, LlmMessage::ToolResult { .. }))
        {
            let LlmMessage::ToolResult {
                tool_call_id,
                tool_name,
                ..
            } = &result.message
            else {
                unreachable!()
            };
            members.push(j);
            valid &= pending.remove(tool_call_id) == Some(tool_name);
            if let Some(label) = &result.label
                && (label.version != 0 || label.assistant.is_some())
            {
                valid &= owner.is_some() && label.assistant == owner;
            }
        }
        groups.push((members, valid && pending.is_empty()));
    }
    groups
}

/// 【上下文自管理】【候选请求】核对 snapshot 经 collector 编辑后的 rows，preview 只豁免尚未执行完的当前调用组，返回失败操作及边界。
pub(super) fn validate(
    snapshot: &Snapshot<'_>,
    collector: &FreehandTurnCollector,
    rows: &[Row],
    preview: bool,
) -> Result<(), String> {
    let default_op = collector.action_indices[0];
    // 1. 【上下文自管理】【调用完整性】正式提交连同当前结果全部检查，预览仅检查已经完成的历史
    for (members, complete) in call_groups(rows) {
        let head = &rows[members[0]];
        if complete || preview && head.entry_id == collector.assistant_entry_id {
            continue;
        }
        let ids = members
            .iter()
            .map(|&i| rows[i].display_id())
            .collect::<Vec<_>>();
        return Err(format!(
            "ops[{default_op}] incomplete_group: check entries {}",
            ids.join(",")
        ));
    }
    // 2. 【上下文自管理】【最终顺序】允许连续输入、检查点和历史摘要，禁止助手开头或删除中间回复造成的新同侧相邻
    let removed: HashMap<_, _> = collector
        .actions
        .iter()
        .zip(&collector.action_indices)
        .filter_map(|(edit, &op)| {
            if let Edit::Drop { group_ids, .. } = edit {
                Some(group_ids.iter().map(move |id| (id, op)))
            } else {
                None
            }
        })
        .flatten()
        .collect();
    let positions: HashMap<_, _> = snapshot
        .rows
        .iter()
        .enumerate()
        .map(|(i, r)| (&r.entry_id, i))
        .collect();
    let mut previous: Option<&Row> = None;
    for row in rows.iter().filter(|r| is_sent_message(&r.message)) {
        let user = is_user_like(&row.message);
        if previous.is_none_or(|p| is_user_like(&p.message) == user) {
            let start = previous
                .and_then(|p| positions.get(&p.entry_id))
                .map_or(0, |i| i + 1);
            let end = positions.get(&row.entry_id).copied().unwrap_or(start);
            let cut = snapshot
                .rows
                .get(start..end)
                .into_iter()
                .flatten()
                .filter(|r| is_user_like(&r.message) != user)
                .find_map(|r| removed.get(&r.entry_id));
            if !user
                || previous.is_some_and(|p| positions.contains_key(&p.entry_id)) && cut.is_some()
            {
                let op = cut.copied().unwrap_or(default_op);
                return Err(format!(
                    "ops[{op}] invalid_roles: before {}",
                    row.display_id()
                ));
            }
        }
        previous = Some(row);
    }
    Ok(())
}
