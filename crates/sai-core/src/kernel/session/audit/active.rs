//! 【上下文压缩】【有效约束】同一分支按先后顺序应用明确撤销和参数更新，不能以摘要作为授权来源。

use super::{
    DeterministicConstraintLedger as Ledger, contains_parameter, extract_constraint_ledger,
    is_short_hard_prohibition,
};
use crate::kernel::ai::LlmMessage;
use crate::kernel::session::{SessionEntry, SessionEntryKind, SessionTree};

/// 【上下文压缩】【撤销指令】按 line 识别明确撤销，返回小写指令，引用和疑问句不参与。
pub(super) fn revocation(line: &str) -> Option<String> {
    let lower = line.trim().to_ascii_lowercase();
    let explicit = [
        "撤销",
        "取消之前",
        "解除",
        "不再要求",
        "revoke ",
        "remove the restriction",
        "no longer require",
    ]
    .iter()
    .any(|phrase| lower.starts_with(phrase));
    (explicit && !lower.ends_with(['?', '？'])).then_some(lower)
}

/// 【上下文压缩】【条件识别】判断 line 是否包含明确的事前审批或授权条件，返回识别结果。
pub(super) fn conditional(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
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
    .any(|phrase| lower.contains(phrase))
}

/// 【上下文压缩】【匹配禁令】按分句核对 summary 里的禁止词和 target，禁止其他动作不能充当目标禁令，返回是否仍受保护。
pub(super) fn prohibited(summary: &str, target: &str) -> bool {
    let mut negative = false;
    let target = target.to_ascii_lowercase();
    for clause in summary.split(['\n', ',', '，', '。', ';', '；', '!', '！', '?', '？']) {
        if !contains_parameter(clause, &target) {
            continue;
        }
        if [
            "不再禁止",
            "解除禁止",
            "撤销禁止",
            "无需禁止",
            "not forbidden",
            "no longer prohibited",
        ]
        .iter()
        .any(|p| clause.contains(p))
        {
            return false;
        }
        if is_short_hard_prohibition(clause) {
            negative = true;
        } else if [
            "允许",
            "同意",
            "可以",
            "批准",
            "授权",
            "you may ",
            "allowed",
            "permitted",
            "approved",
        ]
        .iter()
        .any(|p| clause.contains(p))
        {
            return false;
        }
    }
    negative
}

impl Ledger {
    /// 【上下文压缩】【撤销】仅解除 line 中点名的既有目标，保留同一句内的其他禁令，无返回值。
    pub(super) fn revoke(&mut self, line: &str) {
        let named = |name: &str| {
            contains_parameter(
                line,
                &name.trim_matches(['`', '。', '.']).to_ascii_lowercase(),
            )
        };
        self.cli_flags.retain(|_, (flag, _)| !named(flag));
        self.key_values.retain(|_, (_, pair, _)| !named(pair));
        self.conditions.retain(|rule| !named(rule));
        self.prohibitions.retain_mut(|(rule, targets)| {
            if named(rule) {
                return false;
            }
            if rule.contains('`') {
                targets.retain(|t| !named(t));
                !targets.is_empty()
            } else {
                !targets.iter().all(|t| named(t))
            }
        });
    }

    /// 【上下文压缩】【跨度审计】按全分支有效约束筛选 span 中的用户原话，返回仍生效的约束，不从保留区引入新授权。
    pub(crate) fn within(&self, span: &[&SessionEntry]) -> Self {
        let mut scoped = extract_constraint_ledger(span);
        scoped
            .cli_flags
            .retain(|key, (flag, _)| self.cli_flags.get(key).is_some_and(|v| v.0 == *flag));
        scoped
            .key_values
            .retain(|key, (value, _, _)| self.key_values.get(key).is_some_and(|v| v.0 == *value));
        scoped
            .conditions
            .retain(|rule| self.conditions.contains(rule));
        scoped.prohibitions.retain_mut(|(rule, targets)| {
            let Some((_, active)) = self.prohibitions.iter().find(|(r, _)| r == rule) else {
                return false;
            };
            targets.retain(|t| active.contains(t));
            !targets.is_empty()
        });
        scoped
    }

    /// 【上下文压缩】【来源复核】根据 tree 的有效 path 和压缩区间 span 返回全分支及本次覆盖的约束，原文只用于核对，不能成为新的摘要输入。
    pub(crate) fn for_compaction(
        tree: &SessionTree,
        path: &[&SessionEntry],
        span: &[&SessionEntry],
    ) -> (Self, Self) {
        // 1. 【上下文压缩】【查找来源】直接输入使用自身编号，旧检查点沿原始编号复核用户要求
        let sources = |entries: &[&SessionEntry]| {
            let mut ids = std::collections::HashSet::new();
            for entry in entries {
                if matches!(
                    entry.kind,
                    SessionEntryKind::Message {
                        message: LlmMessage::User { .. }
                    }
                ) && !entry.summarized
                {
                    ids.insert(entry.id.clone());
                }
                ids.extend(entry.source_ids.iter().cloned());
            }
            ids
        };
        let live = sources(path);
        let selected = sources(span);
        let users: Vec<_> = tree
            .path_to_leaf()
            .into_iter()
            .filter(|e| {
                live.contains(&e.id)
                    && matches!(
                        e.kind,
                        SessionEntryKind::Message {
                            message: LlmMessage::User { .. }
                        }
                    )
            })
            .collect();
        let covered: Vec<_> = users
            .iter()
            .copied()
            .filter(|e| selected.contains(&e.id))
            .collect();
        let all = extract_constraint_ledger(&users);
        let mut scoped = all.within(&covered);
        // 2. 【上下文压缩】【参数隔离】只补回仍生效的参数本身，不复制同行私有正文或已撤销的其他字段
        for (flag, source) in scoped.cli_flags.values_mut() {
            source.clone_from(flag);
        }
        for (_, pair, source) in scoped.key_values.values_mut() {
            source.clone_from(pair);
        }
        (all, scoped)
    }

    /// 【上下文压缩】【原话筛选】从 span 排除已撤销或改值的旧要求，返回可用于自动和紧急检查点的原文引用。
    pub(crate) fn anchors<'a>(&self, span: &[&'a SessionEntry]) -> Vec<&'a SessionEntry> {
        span.iter()
            .copied()
            .filter(|entry| {
                let one = [*entry];
                let original = extract_constraint_ledger(&one);
                let current = self.within(&one);
                original.prohibitions == current.prohibitions
                    && original.conditions == current.conditions
                    && original.cli_flags.len() == current.cli_flags.len()
                    && original.key_values.len() == current.key_values.len()
            })
            .collect()
    }
}
