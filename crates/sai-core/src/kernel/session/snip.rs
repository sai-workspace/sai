//! 【内置内核】【确定性工具证据、原话锚点与 L4 Snip 急救裁剪】
//! 从 `microcompact.rs` 拆出纯确定性事实提取与 0-LLM 急救裁剪，确保会话在摘要失败时永不死锁。

use std::collections::{HashMap, HashSet};

use super::active_state::{format_active_state_block, latest_plan_from_tree};
use super::compaction_prompt::user_instruction;
use crate::acp::{PlanItem, ThreadGoal};
use crate::kernel::ai::{ContentBlock, LlmMessage};

use super::compaction::{CompactionOutput, extract_file_operations, find_safe_cut_index};
use super::tool_preview::looks_like_tool_failure;
use super::{SessionEntry, SessionEntryKind, SessionTree, estimate_message_tokens};

/// 从待压缩历史中纯机械提取确定性 `[tool_evidence]` 事实清单（0 LLM 成本，作为信息保全底线）。
///
/// 覆盖：编辑/写入过的文件、近期关键 `bash` 构建/测试命令与退出状态、目标变更动作。
pub fn extract_deterministic_tool_evidence(entries: &[&SessionEntry]) -> Vec<String> {
    let mut call_desc: HashMap<String, (String, String)> = HashMap::new();
    let mut evidence: Vec<String> = Vec::new();
    let mut seen_lines: HashSet<String> = HashSet::new();

    for entry in entries {
        let SessionEntryKind::Message { message } = &entry.kind else {
            continue;
        };
        match message {
            LlmMessage::Assistant(asst) => {
                for (cid, name, args) in asst.tool_calls() {
                    let detail = match name.as_str() {
                        "edit" | "write" => args["path"].as_str().unwrap_or("").trim().to_string(),
                        "bash" => args["command"]
                            .as_str()
                            .unwrap_or("")
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(100)
                            .collect(),
                        "update_goal" => args["status"].as_str().unwrap_or("").to_string(),
                        _ => String::new(),
                    };
                    if !detail.is_empty() {
                        call_desc.insert(cid, (name, detail));
                    }
                }
            }
            LlmMessage::ToolResult {
                tool_call_id,
                content,
                is_error,
                ..
            } => {
                let Some((name, detail)) = call_desc.get(tool_call_id) else {
                    continue;
                };
                let text = join_text_blocks(content);
                let failed = looks_like_tool_failure(&text, *is_error);
                let line = match name.as_str() {
                    "edit" => format!(
                        "- edit `{detail}` -> {}",
                        if failed { "FAILED" } else { "ok" }
                    ),
                    "write" => format!(
                        "- write `{detail}` -> {}",
                        if failed { "FAILED" } else { "ok" }
                    ),
                    "bash" => {
                        let status = if failed { "FAILED" } else { "ok" };
                        let test_hint = text
                            .lines()
                            .rev()
                            .find(|l| {
                                let lo = l.to_ascii_lowercase();
                                lo.contains("test result:")
                                    || lo.contains("passed")
                                    || lo.contains("failed")
                                    || lo.contains("finished ")
                            })
                            .map(|l| {
                                format!(" ({})", l.trim().chars().take(80).collect::<String>())
                            })
                            .unwrap_or_default();
                        format!("- bash `{detail}` -> {status}{test_hint}")
                    }
                    "update_goal" => format!("- update_goal -> `{detail}`"),
                    _ => continue,
                };
                if seen_lines.insert(line.clone()) {
                    evidence.push(line);
                }
            }
            LlmMessage::User { .. } => {
                // 【上下文压缩】【后台结果】只保留编号和终态，日志可按原节点回查
                if let Some(notice) = entry.background_notice() {
                    evidence.push(format!(
                        "- {} -> {} (entry `{}`)",
                        notice.task_id,
                        notice.status.as_label(),
                        entry.id
                    ));
                }
            }
        }
    }

    // 保留最新的 18 条确定性操作证据，控制总占用 <= ~350 tokens
    if evidence.len() > 18 {
        evidence.drain(..evidence.len() - 18);
    }
    evidence
}

/// 【L4 零 LLM Snip 急救裁剪】当 LLM 摘要超时、报错或上下文仍超限时，
/// 纯确定性提取 `[tool_evidence]`、近期用户原话与归档区间指针，构造严格缩小的检查点，确保会话永不死锁。
pub fn build_emergency_snip_compaction(
    tree: &SessionTree,
    active_goal: Option<&ThreadGoal>,
    keep_recent_tokens: u64,
) -> Result<CompactionOutput, String> {
    let active_plan = latest_plan_from_tree(tree).unwrap_or_default();
    build_snip(tree, active_goal, &active_plan, keep_recent_tokens)
}

/// 【上下文压缩】【紧急裁剪】按 tree 有效内容、active_goal 目标、active_plan 清单与 keep_recent_tokens 保留预算生成检查点，失败返回原因。
pub(crate) fn build_snip(
    tree: &SessionTree,
    active_goal: Option<&ThreadGoal>,
    active_plan: &[PlanItem],
    keep_recent_tokens: u64,
) -> Result<CompactionOutput, String> {
    let effective = tree.effective_entries();
    let path: Vec<_> = effective.iter().collect();
    let recall = super::effective::recall_hint();
    let tokens_before = tree.estimate_context_tokens();
    let cut_idx = find_safe_cut_index(&path, keep_recent_tokens.min(8_192))
        .ok_or_else(|| "历史过短，无法执行 Snip 急救裁剪".to_string())?;

    let prefix = &path[..cut_idx];
    let (read_files, modified_files) = extract_file_operations(prefix);
    let tool_evidence = extract_deterministic_tool_evidence(prefix);

    // 1. 提取跨度内最后一条有实质正文的助手结论（作为工作记忆衔接）
    let last_conclusion = prefix.iter().rev().find_map(|e| match &e.kind {
        SessionEntryKind::Message {
            message: LlmMessage::Assistant(asst),
        } => {
            let t = asst.joined_text();
            let trimmed = t.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.chars().take(600).collect::<String>())
            }
        }
        _ => None,
    });

    // 2. 提取跨度内最近 4 条有效用户原话（剔除内部上下文与纯催促词）
    let (active, ledger) =
        super::audit::DeterministicConstraintLedger::for_compaction(tree, &path, prefix);
    let anchors = collect_verbatim_user_anchors(&active.anchors(prefix), 4, 960, 6_144, 2_304);

    let mut summary = String::new();
    summary.push_str(
        "[Emergency Snip Checkpoint — generated deterministically without LLM after compaction fallback]\n\n",
    );
    summary.push_str("## 1. Active Constraints and Parameters\n");
    if let Some(active_state) = format_active_state_block(active_goal, active_plan) {
        summary.push_str(&active_state);
        summary.push('\n');
    } else {
        summary.push_str(&format!(
            "(see verbatim user anchors below; verify full earlier rules via {recall} if needed)\n"
        ));
    }

    summary.push_str("\n## 2. Verified State and Artifacts\n");
    if !tool_evidence.is_empty() {
        summary.push_str("[tool_evidence] Deterministic action ledger (historical snapshot):\n");
        summary.push_str(&tool_evidence.join("\n"));
        summary.push('\n');
    } else {
        summary.push_str("(none)\n");
    }

    summary.push_str("\n## 3. Decisions, Open Issues and Next\n");
    if let Some(concl) = last_conclusion {
        summary.push_str(&format!("Latest assistant note before snip:\n{concl}\n"));
    } else {
        summary.push_str("Continue directly from the retained recent messages below.\n");
    }

    summary.push_str("\n## 4. Verbatim User Anchors\n");
    if anchors.is_empty() {
        summary.push_str("(none)\n");
    } else {
        for (eid, quote) in &anchors {
            summary.push_str(&format!("> User (`{eid}`):\n"));
            for line in quote.lines() {
                summary.push_str(&format!("> {line}\n"));
            }
        }
    }

    // 3. 【上下文压缩】【约束补齐】只核对用户原话锚点，助手说明和工具输出不能替代用户要求
    let quotes = anchors
        .iter()
        .map(|(_, quote)| quote.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let audit = super::audit::audit_checkpoint_summary(&ledger, &quotes);
    let mut pinned_count = 0;
    if let Some((rules, count)) =
        super::audit::format_pinned_source_rules(&audit.missing_rules_for_pin)
    {
        summary.push('\n');
        summary.push_str(&rules);
        summary.push('\n');
        pinned_count = count;
    }

    let (archived_from_id, archived_to_id, archived_msg_count) = archived_range_metadata(prefix);
    if let (Some(from), Some(to)) = (&archived_from_id, &archived_to_id) {
        summary.push_str(&format!(
            "\nHistory archive: entries `{from}`..`{to}` ({archived_msg_count} messages preserved losslessly; use {recall} if exact earlier details are needed)."
        ));
    }

    let shadowed_tokens: u64 = prefix
        .iter()
        .filter_map(|e| match &e.kind {
            SessionEntryKind::Message { message } => Some(estimate_message_tokens(message)),
            _ => None,
        })
        .sum();
    let summary_tokens = (summary.len() as u64 / 4).max(1);
    if shadowed_tokens > 0 && summary_tokens >= shadowed_tokens {
        return Err("Snip 摘要体积未小于原跨度，跳过急救裁剪".into());
    }

    Ok(CompactionOutput {
        summary,
        first_kept_entry_id: path.get(cut_idx).map(|e| e.id.clone()),
        tokens_before,
        read_files,
        modified_files,
        incremental: false,
        archived_from_id,
        archived_to_id,
        is_snip: true,
        audit_pinned_count: pinned_count,
    })
}

/// 按时间顺序收集近期有效用户原话锚点（供 v2 第 4 节与 Snip 共用，跳过纯催促语与内部上下文注入消息）。
pub fn collect_verbatim_user_anchors(
    entries: &[&SessionEntry],
    max_messages: usize,
    max_tokens: u64,
    max_total_bytes: usize,
    max_single_bytes: usize,
) -> Vec<(String, String)> {
    let mut selected_rev: Vec<(String, String)> = Vec::new();
    let mut used_tokens = 0u64;
    let mut used_bytes = 0usize;

    for entry in entries.iter().rev() {
        if selected_rev.len() >= max_messages {
            break;
        }
        let Some(raw) = user_instruction(entry) else {
            continue;
        };
        let trimmed = raw.trim();
        if is_trivial_nudge_message(trimmed) {
            continue;
        }
        // 单条超长粘贴裁剪保留有界原话，避免挤爆第 4 节净空
        let bounded = if trimmed.len() > max_single_bytes {
            let mut end = max_single_bytes;
            while end > 0 && !trimmed.is_char_boundary(end) {
                end -= 1;
            }
            format!(
                "{}… [trimmed; full text in entry `{}`]",
                &trimmed[..end],
                entry.id
            )
        } else {
            trimmed.to_string()
        };
        let tok = (bounded.len() as u64 / 4).max(1);
        if !selected_rev.is_empty()
            && (used_tokens + tok > max_tokens || used_bytes + bounded.len() > max_total_bytes)
        {
            break;
        }
        used_tokens += tok;
        used_bytes += bounded.len();
        selected_rev.push((entry.id.clone(), bounded));
    }

    selected_rev.reverse();
    selected_rev
}

/// 识别纯催促/礼貌确认短消息（不占用第 4 节近期关键原话配额）。
pub fn is_trivial_nudge_message(trimmed: &str) -> bool {
    if trimmed.chars().count() > 24 {
        return false;
    }
    let lower = trimmed
        .trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '.' | '。' | '!' | '！' | ',' | '，' | '?' | '？')
        })
        .to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "continue"
            | "go on"
            | "ok"
            | "okay"
            | "yes"
            | "y"
            | "sure"
            | "thanks"
            | "thank you"
            | "lgtm"
            | "proceed"
            | "继续"
            | "好的"
            | "好"
            | "行"
            | "可以"
            | "嗯"
            | "谢谢"
            | "收到"
            | "继续吧"
            | "下一步"
    )
}

/// 提取路径切片中被归档消息的首尾节点 ID 及消息条数。
pub fn archived_range_metadata(
    entries: &[&SessionEntry],
) -> (Option<String>, Option<String>, usize) {
    let mut first_id: Option<String> = None;
    let mut last_id: Option<String> = None;
    let mut count = 0usize;
    for e in entries {
        if !matches!(e.kind, SessionEntryKind::Message { .. })
        {
            continue;
        }
        // 【上下文压缩】【归档定位】有效摘要参与切分，历史工具需要可直接定位的原始节点
        first_id.get_or_insert_with(|| e.source_ids.first().unwrap_or(&e.id).clone());
        last_id = Some(e.source_ids.last().unwrap_or(&e.id).clone());
        count += e.source_ids.len().max(1);
    }
    (first_id, last_id, count)
}

pub(super) fn join_text_blocks(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}
