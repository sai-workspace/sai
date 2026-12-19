//! 【上下文自管理】【用户约束】模型编写的摘要和工具回执不能充当用户授权。

use super::{FreehandTurnCollector, PendingFreehandAction as Edit, selection::Snapshot};
use crate::kernel::ai::LlmMessage;
use crate::kernel::session::{SessionEntryKind as Kind, audit};
use std::collections::HashSet;

/// 【上下文自管理】【来源核对】检查 snapshot 中被 collector 覆盖的真实用户约束，返回冲突操作与来源编号。
pub(super) fn check(
    snapshot: &Snapshot<'_>,
    collector: &FreehandTurnCollector,
) -> Result<(), String> {
    // 1. 【上下文自管理】【分支来源】沿检查点和局部摘要的有效来源核查，不把模型摘要当成用户原话
    let mut live = HashSet::new();
    for row in &snapshot.rows {
        if row.editable && matches!(row.message, LlmMessage::User { .. }) {
            live.insert(row.entry_id.as_str());
        }
        live.extend(row.sources.iter().map(String::as_str));
    }
    let users: Vec<_> = snapshot
        .originals
        .iter()
        .copied()
        .filter(|e| {
            live.contains(e.id.as_str())
                && matches!(
                    e.kind,
                    Kind::Message {
                        message: LlmMessage::User { .. }
                    }
                )
        })
        .collect();
    let all = audit::extract_constraint_ledger(&users);
    for (&index, edit) in collector.action_indices.iter().zip(&collector.actions) {
        // 2. 【上下文自管理】【影响范围】交接只归档保留起点之前的约束，其他操作只影响已展开目标
        let summary = match edit {
            Edit::Handoff { summary, .. }
            | Edit::Shorten { summary, .. }
            | Edit::Merge { summary, .. } => summary.as_str(),
            Edit::Drop { .. } => "",
        };
        let mut covered = HashSet::new();
        for row in &snapshot.rows {
            match edit {
                Edit::Handoff { keep_from_id, .. }
                    if keep_from_id.as_ref() == Some(&row.entry_id) =>
                {
                    break;
                }
                Edit::Handoff { .. } => {}
                _ if !edit.targets().contains(&row.entry_id) => continue,
                _ => {}
            }
            covered.insert(row.entry_id.as_str());
            covered.extend(row.sources.iter().map(String::as_str));
        }
        let affected: Vec<_> = users
            .iter()
            .copied()
            .filter(|e| covered.contains(e.id.as_str()))
            .collect();
        // 3. 【上下文自管理】【保留约束】仅核查仍生效的参数、禁令和授权条件，整份摘要都由模型生成
        let ledger = all.within(&affected);
        let result = audit::audit_checkpoint_summary(&ledger, &summary.replace("## 4.", ""));
        if result.has_hard_violations() || !result.missing_rules_for_pin.is_empty() {
            let ids = affected.iter().map(|e| e.id.as_str()).collect::<Vec<_>>();
            return Err(format!(
                "ops[{index}] constraint_violation: original ids {ids:?}; preserve parameters, prohibitions and authorization conditions"
            ));
        }
    }
    Ok(())
}
