//! 【上下文自管理】【用户约束】只从真实用户节点核对指令，摘要和工具回执不能成为授权来源。

use super::projection::{message_content, render_blocks};
use super::{FreehandTurnCollector, PendingFreehandAction as Edit, selection::Snapshot};
use crate::kernel::ai::LlmMessage;
use crate::kernel::session::{SessionEntry, SessionEntryKind as Kind, audit};
use std::collections::HashSet;

/// 【上下文自管理】【来源核对】检查 snapshot 中被 collector 覆盖的真实用户约束，返回冲突操作与来源编号。
pub(super) fn check(
    snapshot: &Snapshot<'_>,
    collector: &FreehandTurnCollector,
) -> Result<(), String> {
    // 1. 【上下文自管理】【有效来源】局部摘要沿原始来源审计，完整检查点之前的规则不从归档中重新注入
    let mut live = HashSet::new();
    for r in &snapshot.rows {
        if r.editable && matches!(r.message, LlmMessage::User { .. }) {
            live.insert(r.entry_id.as_str());
            live.extend(r.sources.iter().map(String::as_str));
        }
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
        let (summary, keep) = match edit {
            Edit::Handoff {
                summary,
                keep_from_id,
            } => (summary.as_str(), Some(keep_from_id.as_deref())),
            Edit::Shorten { summary, .. } | Edit::Merge { summary, .. } => (summary.as_str(), None),
            Edit::Drop { .. } => ("", None),
        };
        let mut covered = HashSet::new();
        for row in &snapshot.rows {
            if let Some(Some(k)) = keep
                && row.entry_id == k
            {
                break;
            }
            if keep.is_some() || edit.targets().contains(&row.entry_id) {
                covered.insert(row.entry_id.as_str());
                covered.extend(row.sources.iter().map(String::as_str));
            }
        }
        let affected: Vec<_> = users
            .iter()
            .copied()
            .filter(|e| covered.contains(e.id.as_str()))
            .collect();
        let mut ledger = audit::extract_constraint_ledger(&affected);
        // 2. 【上下文自管理】【撤销与改值】新用户输入可取代旧参数。撤销仅对明确点名的规则生效
        ledger.cli_flags.retain(|key, (flag, _)| {
            all.cli_flags.get(key).is_some_and(|v| v.0 == *flag)
                && !revoked(&users, &affected, flag)
        });
        ledger.key_values.retain(|key, (value, pair, _)| {
            all.key_values.get(key).is_some_and(|v| v.0 == *value)
                && !revoked(&users, &affected, pair)
        });
        ledger.prohibitions.retain_mut(|(rule, targets)| {
            if revoked(&users, &affected, rule) {
                return false;
            }
            targets.retain(|t| !revoked(&users, &affected, t));
            !targets.is_empty()
        });
        // 3. 【上下文自管理】【审计结果】授权、条件及禁止项必须保持原意；不能只留下被禁止的操作名
        let result = audit::audit_checkpoint_summary(&ledger, &summary.replace("## 4.", ""));
        let lower = summary.to_ascii_lowercase();
        let missing_negative = ledger.prohibitions.iter().any(|(rule, targets)| {
            let covered = |t: &String| {
                lower.lines().any(|line| {
                    audit::is_short_hard_prohibition(line) && line.contains(&t.to_ascii_lowercase())
                })
            };
            if targets.len() > 1 && rule.contains('`') {
                !targets.iter().all(covered)
            } else {
                !targets.iter().any(covered)
            }
        });
        let missing_condition = affected.iter().any(|entry| {
            trusted(entry).lines().any(|line| {
                let clean = line.trim();
                let text = clean.to_ascii_lowercase();
                [
                    "经我确认",
                    "先征得",
                    "我授权后",
                    "需我批准",
                    "需要我的批准",
                    "仅在",
                    "only after",
                    "only if",
                    "ask me before",
                    "requires approval",
                ]
                .iter()
                .any(|p| text.contains(p))
                    && !lower.contains(&text)
                    && !revoked(&users, &affected, clean)
            })
        });
        if result.has_hard_violations()
            || !result.missing_rules_for_pin.is_empty()
            || missing_negative
            || missing_condition
        {
            let ids = affected.iter().map(|e| e.id.as_str()).collect::<Vec<_>>();
            return Err(format!(
                "ops[{index}] constraint_violation: original ids {ids:?}; preserve parameters, prohibitions and authorization conditions"
            ));
        }
    }
    Ok(())
}

/// 【上下文自管理】【用户正文】从 entry 读取明确的用户文本，剔除引用、代码块和工具通道。
fn trusted(entry: &SessionEntry) -> String {
    let Kind::Message { message } = &entry.kind else {
        return String::new();
    };
    audit::extract_trusted_user_prose(&render_blocks(message_content(message)))
}

/// 【上下文自管理】【明确撤销】判断 users 中晚于 affected 来源的输入是否明确撤销 target。
fn revoked(users: &[&SessionEntry], affected: &[&SessionEntry], target: &str) -> bool {
    let key = target.trim_matches(['`', '。', '.']).to_ascii_lowercase();
    users
        .iter()
        .rev()
        .take_while(|e| {
            !affected
                .iter()
                .any(|a| a.id == e.id && trusted(a).to_ascii_lowercase().contains(&key))
        })
        .any(|e| {
            trusted(e).to_ascii_lowercase().lines().any(|line| {
                let t = line.trim();
                !t.starts_with('>')
                    && !t.ends_with(['?', '？'])
                    && t.contains(&key)
                    && [
                        "撤销",
                        "取消之前",
                        "解除",
                        "不再要求",
                        "revoke ",
                        "remove the restriction",
                        "no longer require",
                    ]
                    .iter()
                    .any(|phrase| t.starts_with(phrase))
            })
        })
}
