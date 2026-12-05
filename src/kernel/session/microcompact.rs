//! 【内置内核】【滞回 Stage-1 微压缩、工作集防震荡与 L4 零 LLM Snip 急救】
//! 融合三篇调研的核心结论：
//! 1. 零损去重：同工具同规范化目标（含 `cwd` 归一化与安全只读命令）仅留最新完整结果，旧的替换为短指针；
//! 2. 滞回结构卡片折叠：仅在压力达标或闲置缓存过期时批量冻结提交，避免逐轮滑动改写击穿 KV Prompt Cache；
//! 3. 工作集防震荡：同一文件被反复重读 >= 2 次自动升级为 Working-Set Pin，保护其最新副本不被折叠；
//! 4. L4 Snip 急救裁剪：摘要 LLM 失败/超时/仍溢出时，零模型调用确定性提取 `[tool_evidence]` 并安全裁剪最旧轮次。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::acp::ThreadGoal;
use crate::kernel::ai::{ContentBlock, LlmMessage};

use super::compaction::{CompactionOutput, extract_file_operations, find_safe_cut_index};
use super::tool_preview::{
    build_structural_tool_card, looks_like_tool_failure, plan_image_offload,
};
use super::{SessionEntry, SessionEntryKind, SessionTree, estimate_message_tokens};

/// 热尾部默认原样保留的最近工具结果条数（模型大概率正在引用它们）。
pub const KEEP_RECENT_TOOL_RESULTS: usize = 4;
/// 压力期 Stage-1 卡片折叠单条字符门槛（对齐 Weave `observationMaskThresholdChars = 4000`）。
pub const PRESSURE_FOLD_MIN_CHARS: usize = 4_000;
/// 闲置期（缓存已过期）轻压缩折叠单条字符门槛（对齐 Weave `2000`）。
pub const IDLE_FOLD_MIN_CHARS: usize = 2_000;
/// 紧急期折叠单条字符门槛。
pub const EMERGENCY_FOLD_MIN_CHARS: usize = 1_024;
/// 压力期独立触发微压缩的水位比例（65% 有效上下文窗口）。
pub const PRESSURE_MICROCOMPACT_RATIO: f64 = 0.65;
/// 压力期单次批量冻结微压缩的最小绝对回收量（避免省 2k 击穿 150k KV Cache）。
pub const PRESSURE_MIN_NET_SAVED_TOKENS: u64 = 20_000;
/// 压力期单次批量冻结微压缩的最小比例回收量。
pub const PRESSURE_MIN_SAVED_RATIO: f64 = 0.15;
/// 默认闲置微压缩门槛（分钟）：上游缓存大概率已过期后先做 0-LLM 轻压缩。
pub const DEFAULT_IDLE_MICROCOMPACT_MINUTES: u64 = 30;

/// Stage-1 微压缩运行模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicroCompactMode {
    /// 压力期（热缓存期间）：要求较高净回收门槛或足以拦截 LLM 压缩才提交冻结纪元
    Pressure,
    /// 闲置恢复期（上游 KV Cache 大概率已失效）：更积极去重与折叠（>2000 字）
    Idle,
    /// 紧急兜底期（溢出或 L2 失败前夕）：最大化 0-LLM 回收
    Emergency,
}

impl MicroCompactMode {
    pub const fn as_reason(self) -> &'static str {
        match self {
            Self::Pressure => "pressure",
            Self::Idle => "idle",
            Self::Emergency => "emergency",
        }
    }

    const fn fold_min_chars(self) -> usize {
        match self {
            Self::Pressure => PRESSURE_FOLD_MIN_CHARS,
            Self::Idle => IDLE_FOLD_MIN_CHARS,
            Self::Emergency => EMERGENCY_FOLD_MIN_CHARS,
        }
    }
}

/// 单次 Stage-1 微压缩规划结果（纯只读规划，未修改会话树）。
#[derive(Debug, Clone)]
pub struct MicroCompactPlan {
    /// 需要新增折叠的工具结果：`tool_call_id -> 折叠后的短指针或结构索引卡片`
    pub folded_tool_results: HashMap<String, String>,
    /// 本次新增卸载图片的节点 ID 列表
    pub offloaded_image_entries: Vec<String>,
    /// 预计本次净回收的 Token 数
    pub estimated_tokens_saved: u64,
    /// 本次通过同目标去重回收的条数
    pub deduped_count: usize,
    /// 本次通过结构索引卡片折叠回收的条数
    pub card_folded_count: usize,
    /// 因重读 >= 2 次被自动保护的工作集文件路径（用于观测与单测）
    pub working_set_pinned: Vec<String>,
    /// 触发原因标签
    pub reason: &'static str,
}

impl MicroCompactPlan {
    pub fn is_empty(&self) -> bool {
        self.folded_tool_results.is_empty() && self.offloaded_image_entries.is_empty()
    }
}

/// 工具调用元信息（供去重与结构索引卡片使用）。
#[derive(Debug, Clone)]
struct CallMeta {
    /// 规范化去重键（仅对幂等只读工具生成）
    dedupe_key: Option<String>,
    /// 面向展示/卡片定位的路径或命令提示
    target_hint: Option<String>,
    /// 若为 `read` 工具，记录规范化文件路径（用于识别 Working-Set 重读与全文件覆盖局部读取）
    read_norm_path: Option<String>,
    /// 若为 `read` 工具且未传 `offset`/`limit`，标记为全文件读取
    read_is_full: bool,
}

/// 规划一次 0-LLM 滞回 Stage-1 微压缩（去重 + 6 级高熵结构卡片 + 工作集防震荡 + 双水位图片卸载）。
///
/// 参数:
/// - `tree`: 当前会话树
/// - `cwd`: 当前工作目录（用于路径归一化）
/// - `context_window`: 模型有效上下文窗口
/// - `mode`: 运行模式（压力 / 闲置 / 紧急）
/// - `at_auto_trigger`: 是否已达 L2 自动压缩触发线（用于放宽 Stage-1 拦停摘要的净省门槛）
pub fn plan_microcompact(
    tree: &SessionTree,
    cwd: &str,
    context_window: u64,
    mode: MicroCompactMode,
    at_auto_trigger: bool,
) -> Option<MicroCompactPlan> {
    let path = tree.path_to_leaf();
    let active_start = active_span_start_after_compaction(&path);
    let active_slice = &path[active_start..];
    if active_slice.is_empty() {
        return None;
    }

    // 1. 收集当前活跃区段内已生效的既有折叠与图片卸载集合，避免重复计算
    let mut already_folded: HashSet<String> = HashSet::new();
    let mut already_offloaded_images: HashSet<String> = HashSet::new();
    for entry in active_slice {
        if let SessionEntryKind::MicroCompact {
            folded_tool_results,
            offloaded_image_entries,
            ..
        } = &entry.kind
        {
            for cid in folded_tool_results.keys() {
                already_folded.insert(cid.clone());
            }
            for eid in offloaded_image_entries {
                already_offloaded_images.insert(eid.clone());
            }
        }
    }

    // 2. 索引所有 Assistant 发出的 ToolCall 元数据 + 统计文件 `read` 频次以识别工作集
    let mut call_meta: HashMap<String, CallMeta> = HashMap::new();
    let mut read_path_counts: HashMap<String, usize> = HashMap::new();
    for entry in active_slice {
        if let SessionEntryKind::Message {
            message: LlmMessage::Assistant(asst),
        } = &entry.kind
        {
            for (cid, name, args) in asst.tool_calls() {
                let meta = build_call_meta(&name, &args, cwd);
                if let Some(ref p) = meta.read_norm_path {
                    *read_path_counts.entry(p.clone()).or_insert(0) += 1;
                }
                call_meta.insert(cid, meta);
            }
        }
    }

    // 任何在同一活跃跨度被重读 >= 2 次的文件，其最新版本自动升级为 Working-Set Pin（防反复重读震荡）
    let working_set_paths: BTreeSet<String> = read_path_counts
        .into_iter()
        .filter(|(_, cnt)| *cnt >= 2)
        .map(|(p, _)| p)
        .collect();

    // 3. 收集所有尚未折叠的纯文本工具结果节点（保留时间顺序）
    struct ToolResultRow<'a> {
        entry_id: &'a str,
        call_id: &'a str,
        tool_name: &'a str,
        text: String,
        has_images: bool,
        failed: bool,
    }
    let mut rows: Vec<ToolResultRow<'_>> = Vec::new();
    for entry in active_slice {
        let SessionEntryKind::Message {
            message:
                LlmMessage::ToolResult {
                    tool_call_id,
                    tool_name,
                    content,
                    is_error,
                    ..
                },
        } = &entry.kind
        else {
            continue;
        };
        let has_images = content
            .iter()
            .any(|b| matches!(b, ContentBlock::Image { .. }));
        let text = join_text_blocks(content);
        let failed = looks_like_tool_failure(&text, *is_error);
        rows.push(ToolResultRow {
            entry_id: &entry.id,
            call_id: tool_call_id.as_str(),
            tool_name: tool_name.as_str(),
            text,
            has_images,
            failed,
        });
    }

    let mut new_folds: HashMap<String, String> = HashMap::new();
    let mut saved_tokens = 0u64;
    let mut deduped_count = 0usize;
    let mut card_folded_count = 0usize;

    // 4. Pass 1A：同目标零损去重（从新到旧扫描，最新一次保留完整，较早同类调用替换为短指针）
    //    - 严格跳过失败输出、含图片输出以及已折叠项；
    //    - 若后续存在同一文件的全量 `read`，也一并取代更早的同文件局部/全量 `read`。
    let mut seen_dedupe: HashMap<String, String> = HashMap::new(); // dedupe_key -> latest entry_id
    let mut seen_full_read: HashMap<String, String> = HashMap::new(); // norm_path -> latest full read entry_id

    for row in rows.iter().rev() {
        if row.failed || row.has_images {
            continue;
        }
        let Some(meta) = call_meta.get(row.call_id) else {
            continue;
        };

        let superseded_by: Option<String> = if let Some(ref key) = meta.dedupe_key {
            if let Some(latest_eid) = seen_dedupe.get(key) {
                Some(latest_eid.clone())
            } else if let Some(ref rp) = meta.read_norm_path
                && let Some(latest_full_eid) = seen_full_read.get(rp)
            {
                Some(latest_full_eid.clone())
            } else {
                seen_dedupe.insert(key.clone(), row.entry_id.to_string());
                if meta.read_is_full
                    && let Some(ref rp) = meta.read_norm_path
                {
                    seen_full_read.insert(rp.clone(), row.entry_id.to_string());
                }
                None
            }
        } else {
            None
        };

        if let Some(latest_eid) = superseded_by
            && !already_folded.contains(row.call_id)
            && row.text.len() >= 256
        {
            let target_label = meta
                .target_hint
                .as_deref()
                .unwrap_or(row.tool_name);
            let replacement = format!(
                "[superseded] earlier `{}` on `{}` replaced by newer call (entry `{latest_eid}`); \
                 original preserved at entry `{}` (`history_read(entry_id=\"{}\")`).",
                row.tool_name, target_label, row.entry_id, row.entry_id
            );
            let before_tok = (row.text.len() as u64 / 4).max(1);
            let after_tok = (replacement.len() as u64 / 4).max(1);
            if before_tok > after_tok + 16 {
                saved_tokens = saved_tokens.saturating_add(before_tok - after_tok);
                new_folds.insert(row.call_id.to_string(), replacement);
                deduped_count += 1;
            }
        }
    }

    // 5. Pass 1B：热尾之外大体积工具结果折叠为 6 级高熵结构索引卡片（尊重工作集防震荡 Pin）
    let keep_hot = match mode {
        MicroCompactMode::Emergency => 2,
        MicroCompactMode::Pressure | MicroCompactMode::Idle => KEEP_RECENT_TOOL_RESULTS,
    };
    let fold_cutoff = rows.len().saturating_sub(keep_hot);
    let min_chars = mode.fold_min_chars();

    for row in &rows[..fold_cutoff] {
        if row.failed
            || row.has_images
            || already_folded.contains(row.call_id)
            || new_folds.contains_key(row.call_id)
            || row.text.chars().count() < min_chars
        {
            continue;
        }
        let meta = call_meta.get(row.call_id);
        // 工作集防震荡：被反复重读 >= 2 次的文件，在非紧急模式下保护其最新完整副本不被折叠
        if mode != MicroCompactMode::Emergency
            && let Some(m) = meta
            && let Some(ref rp) = m.read_norm_path
            && working_set_paths.contains(rp)
        {
            continue;
        }
        let target_hint = meta.and_then(|m| m.target_hint.as_deref());
        let card = build_structural_tool_card(row.tool_name, target_hint, row.entry_id, &row.text);
        let before_tok = (row.text.len() as u64 / 4).max(1);
        let after_tok = (card.len() as u64 / 4).max(1);
        if before_tok > after_tok + 64 {
            saved_tokens = saved_tokens.saturating_add(before_tok - after_tok);
            new_folds.insert(row.call_id.to_string(), card);
            card_folded_count += 1;
        }
    }

    // 6. 同步检查双水位图片卸载（>16 MiB 或 >24 张图片 -> 批量卸载较早图片，保留最新 6 张）
    let mut offloaded_images = Vec::new();
    if let Some((img_ids, img_saved)) = plan_image_offload(active_slice, &already_offloaded_images)
    {
        offloaded_images = img_ids;
        saved_tokens = saved_tokens.saturating_add(img_saved);
    }

    if new_folds.is_empty() && offloaded_images.is_empty() {
        return None;
    }

    // 7. 缓存友好净回收门禁：热缓存压力期绝不为省一点点 Token 击穿大前缀 KV Cache
    let passes_gate = match mode {
        MicroCompactMode::Pressure => {
            if !offloaded_images.is_empty() {
                true
            } else if at_auto_trigger {
                saved_tokens >= 4_096
            } else {
                let ratio_floor = (context_window as f64 * PRESSURE_MIN_SAVED_RATIO) as u64;
                let required = ratio_floor.max(PRESSURE_MIN_NET_SAVED_TOKENS);
                saved_tokens >= required
            }
        }
        MicroCompactMode::Idle => saved_tokens >= 4_000 || !offloaded_images.is_empty(),
        MicroCompactMode::Emergency => saved_tokens >= 512 || !offloaded_images.is_empty(),
    };

    if !passes_gate {
        return None;
    }

    Some(MicroCompactPlan {
        folded_tool_results: new_folds,
        offloaded_image_entries: offloaded_images,
        estimated_tokens_saved: saved_tokens,
        deduped_count,
        card_folded_count,
        working_set_pinned: working_set_paths.into_iter().collect(),
        reason: mode.as_reason(),
    })
}

/// 仅检查是否触发双水位图片卸载（不折叠任何文本工具结果，用于常态低压力下的多模态防爆窗）。
pub fn plan_image_only_offload(tree: &SessionTree) -> Option<MicroCompactPlan> {
    let path = tree.path_to_leaf();
    let active_start = active_span_start_after_compaction(&path);
    let active_slice = &path[active_start..];
    let mut already_offloaded: HashSet<String> = HashSet::new();
    for entry in active_slice {
        if let SessionEntryKind::MicroCompact {
            offloaded_image_entries,
            ..
        } = &entry.kind
        {
            for id in offloaded_image_entries {
                already_offloaded.insert(id.clone());
            }
        }
    }
    let (img_ids, img_saved) = plan_image_offload(active_slice, &already_offloaded)?;
    Some(MicroCompactPlan {
        folded_tool_results: HashMap::new(),
        offloaded_image_entries: img_ids,
        estimated_tokens_saved: img_saved,
        deduped_count: 0,
        card_folded_count: 0,
        working_set_pinned: Vec::new(),
        reason: "image_watermark",
    })
}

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
                            .map(|l| format!(" ({})", l.trim().chars().take(80).collect::<String>()))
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
            LlmMessage::User { .. } => {}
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
    let path = tree.path_to_leaf();
    let tokens_before = tree.estimate_context_tokens();
    let cut_idx = find_safe_cut_index(&path, keep_recent_tokens.min(8_192))
        .ok_or_else(|| "历史过短，无法执行 Snip 急救裁剪".to_string())?;

    let prefix = &path[..cut_idx];
    let (read_files, modified_files) = extract_file_operations(prefix);
    let tool_evidence = extract_deterministic_tool_evidence(prefix);

    // 提取跨度内最后一条有实质正文的助手结论（作为工作记忆衔接）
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

    // 提取跨度内最近 4 条有效用户原话（剔除内部 `<goal-context>` 与纯催促词）
    let anchors = collect_verbatim_user_anchors(prefix, 4, 960, 6_144, 2_304);

    let mut summary = String::new();
    summary.push_str(
        "[Emergency Snip Checkpoint — generated deterministically without LLM after compaction fallback]\n\n",
    );
    summary.push_str("## 1. Active Constraints and Parameters\n");
    if let Some(goal) = active_goal {
        summary.push_str(&format!(
            "- Active Thread Goal (`{}`): {}\n",
            goal.status.display_label(),
            goal.objective.lines().next().unwrap_or("").trim()
        ));
    } else {
        summary.push_str("(see verbatim user anchors below; verify full earlier rules via `history_search` if needed)\n");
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

    let (archived_from_id, archived_to_id, archived_msg_count) = archived_range_metadata(prefix);
    if let (Some(from), Some(to)) = (&archived_from_id, &archived_to_id) {
        summary.push_str(&format!(
            "\nHistory archive: entries `{from}`..`{to}` ({archived_msg_count} messages preserved losslessly; use `history_search` / `history_read` if exact earlier details are needed)."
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
        audit_pinned_count: 0,
    })
}

/// 按时间顺序收集近期有效用户原话锚点（供 v2 第 4 节与 Snip 共用，跳过纯催促语与内部 `<goal-context>`）。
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
        let SessionEntryKind::Message {
            message: LlmMessage::User { content, .. },
        } = &entry.kind
        else {
            continue;
        };
        let raw = join_text_blocks(content);
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || crate::kernel::goal::steering::is_internal_goal_context(trimmed)
            || is_trivial_nudge_message(trimmed)
        {
            continue;
        }
        // 单条超长粘贴（如 >2304 B）裁剪保留有界原话，避免挤爆第 4 节净空
        let bounded = if trimmed.len() > max_single_bytes {
            let mut end = max_single_bytes;
            while end > 0 && !trimmed.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}… [trimmed; full text in entry `{}`]", &trimmed[..end], entry.id)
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
    let lower = trimmed.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '.' | '。' | '!' | '！' | ',' | '，' | '?' | '？')
    }).to_ascii_lowercase();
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
pub fn archived_range_metadata(entries: &[&SessionEntry]) -> (Option<String>, Option<String>, usize) {
    let mut first_id: Option<String> = None;
    let mut last_id: Option<String> = None;
    let mut count = 0usize;
    for e in entries {
        if matches!(e.kind, SessionEntryKind::Message { .. }) {
            if first_id.is_none() {
                first_id = Some(e.id.clone());
            }
            last_id = Some(e.id.clone());
            count += 1;
        }
    }
    (first_id, last_id, count)
}

/// 计算活跃区段起点（从最后一条 `Compaction` 检查点之后的第一个节点算起；若其带有 `first_kept_entry_id` 则从该保留起点算起）。
pub fn active_span_start_after_compaction(path: &[&SessionEntry]) -> usize {
    let Some(comp_idx) = path
        .iter()
        .rposition(|e| matches!(e.kind, SessionEntryKind::Compaction { .. }))
    else {
        return 0;
    };
    if let SessionEntryKind::Compaction {
        first_kept_entry_id: Some(kept_id),
        ..
    } = &path[comp_idx].kind
        && let Some(pos) = path[..comp_idx].iter().position(|e| e.id == *kept_id)
    {
        return pos;
    }
    comp_idx + 1
}

fn build_call_meta(name: &str, args: &Value, cwd: &str) -> CallMeta {
    match name {
        "read" => {
            let raw_path = args["path"].as_str().unwrap_or("").trim();
            let norm = normalize_tool_path(cwd, raw_path);
            let offset = args["offset"].as_u64();
            let limit = args["limit"].as_u64();
            let read_is_full = offset.is_none() && limit.is_none();
            let dedupe_key = (!norm.is_empty()).then(|| {
                format!(
                    "read|{}|{}|{}",
                    norm,
                    offset.map_or_else(|| "*".into(), |v| v.to_string()),
                    limit.map_or_else(|| "*".into(), |v| v.to_string())
                )
            });
            CallMeta {
                dedupe_key,
                target_hint: (!raw_path.is_empty()).then(|| raw_path.to_string()),
                read_norm_path: (!norm.is_empty()).then_some(norm),
                read_is_full,
            }
        }
        "ls" | "find" | "grep" => {
            let raw_path = args["path"].as_str().unwrap_or(".").trim();
            let norm = normalize_tool_path(cwd, raw_path);
            let mut canonical = BTreeMap::new();
            if let Some(obj) = args.as_object() {
                for (k, v) in obj {
                    if k == "path" {
                        canonical.insert(k.clone(), Value::String(norm.clone()));
                    } else {
                        canonical.insert(k.clone(), v.clone());
                    }
                }
            }
            let key_json = serde_json::to_string(&canonical).unwrap_or_default();
            let hint = match name {
                "grep" => {
                    let pat = args["pattern"].as_str().unwrap_or("");
                    Some(format!("{pat} @ {raw_path}"))
                }
                "find" => {
                    let pat = args["pattern"].as_str().unwrap_or("*");
                    Some(format!("{pat} @ {raw_path}"))
                }
                _ => Some(raw_path.to_string()),
            };
            CallMeta {
                dedupe_key: Some(format!("{name}|{key_json}")),
                target_hint: hint,
                read_norm_path: None,
                read_is_full: false,
            }
        }
        "bash" => {
            let cmd = args["command"].as_str().unwrap_or("").trim();
            let normalized_cmd = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
            let dedupe_key = is_safe_readonly_shell_cmd(&normalized_cmd)
                .then(|| format!("bash|{}|{}", normalize_tool_path(cwd, "."), normalized_cmd));
            CallMeta {
                dedupe_key,
                target_hint: (!normalized_cmd.is_empty())
                    .then(|| normalized_cmd.chars().take(80).collect()),
                read_norm_path: None,
                read_is_full: false,
            }
        }
        "edit" | "write" => {
            let raw_path = args["path"].as_str().unwrap_or("").trim();
            CallMeta {
                dedupe_key: None,
                target_hint: (!raw_path.is_empty()).then(|| raw_path.to_string()),
                read_norm_path: None,
                read_is_full: false,
            }
        }
        _ => CallMeta {
            dedupe_key: None,
            target_hint: None,
            read_norm_path: None,
            read_is_full: false,
        },
    }
}

/// 严格白名单判断一条 `bash` 命令是否为幂等只读查询（排除管道、重定向、链式拼接与写操作）。
fn is_safe_readonly_shell_cmd(cmd: &str) -> bool {
    if cmd.is_empty()
        || cmd.contains('|')
        || cmd.contains('>')
        || cmd.contains('<')
        || cmd.contains(';')
        || cmd.contains("&&")
        || cmd.contains("$(")
        || cmd.contains('`')
    {
        return false;
    }
    let lower = cmd.to_ascii_lowercase();
    let prefixes = [
        "git status",
        "git diff",
        "git log",
        "git branch",
        "git show ",
        "ls",
        "dir",
        "pwd",
        "get-childitem",
        "get-location",
    ];
    prefixes.iter().any(|p| {
        lower == p.trim()
            || lower.starts_with(&format!("{} ", p.trim()))
            || lower.starts_with(p)
    })
}

/// 基于 `cwd` 对路径做词法归一化（Windows 大小写不敏感、统一 `/` 分隔符），避免 `./a.rs` 与 `D:\repo\a.rs` 无法去重。
pub fn normalize_tool_path(cwd: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let p = Path::new(trimmed);
    let joined: PathBuf = if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(cwd).join(p)
    };
    let mut parts: Vec<String> = Vec::new();
    for comp in joined.components() {
        match comp {
            Component::Prefix(pre) => parts.push(pre.as_os_str().to_string_lossy().into_owned()),
            Component::RootDir => {}
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.len() > 1 {
                    parts.pop();
                }
            }
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
        }
    }
    let normalized = parts.join("/");
    if cfg!(windows) {
        normalized.to_ascii_lowercase()
    } else {
        normalized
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
