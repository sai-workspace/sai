//! 【上下文自管理】【工具动作执行与状态尺生成】实现 `context_freehand` 工具的 5 个核心动作
//! （`inspect` / `recall` / `shorten` / `drop` / `handoff`）以及每轮工具回合结束附着的
//! `[context_freehand]` 状态尺格式化器。

use std::collections::HashSet;

use serde_json::Value;

use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::session::{SessionEntryKind, SessionTree};
use crate::kernel::tools::ToolOutput;

use super::projection::{
    archived_entries, content_size, editable_entries, message_content, message_role_label,
    project_branch_entries, read_only_summary, render_blocks, source_message_for_recall,
};
use super::rules::{drop_group, tool_group, valid_keep_from};
use super::{
    FreehandTurnCollector, HANDOFF_APPLIED_MARK, INSPECT_PAGE_SIZE, PendingFreehandAction,
    RECALL_PAGE_SIZE, SUMMARY_LIMIT,
};

/// 整个会话树累计的输入/缓存读取/输出 Token 与美元费用统计（切分支不缩水，对标 `pi-context-freehand`）。
#[derive(Debug, Default, Clone, Copy)]
pub struct UsageTotals {
    pub input: u64,
    pub cache_read: u64,
    pub output: u64,
    pub cost_usd: f64,
}

/// 统计会话树全局累计 Token 与费用消耗。
///
/// 参数:
/// - `tree`: 当前会话树
///
/// 返回:
/// - [`UsageTotals`] 累计快照
pub fn usage_totals(tree: &SessionTree) -> UsageTotals {
    let mut totals = UsageTotals::default();
    for entry in &tree.entries {
        if let SessionEntryKind::Message {
            message: LlmMessage::Assistant(asst),
        } = &entry.kind
        {
            totals.input = totals
                .input
                .saturating_add(asst.usage.input)
                .saturating_add(asst.usage.cache_read)
                .saturating_add(asst.usage.cache_write);
            totals.cache_read = totals.cache_read.saturating_add(asst.usage.cache_read);
            totals.output = totals.output.saturating_add(asst.usage.output);
            totals.cost_usd += asst.usage.cost_usd;
        }
    }
    totals
}

/// 将无符号整数格式化为带英文千分位逗号的字符串（如 `12,345`）。
///
/// 参数:
/// - `value`: 待格式化整数
///
/// 返回:
/// - 带千分位分隔符的字符串
pub fn format_thousands(value: u64) -> String {
    let raw = value.to_string();
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    for (idx, &ch) in bytes.iter().enumerate() {
        if idx > 0 && (bytes.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch as char);
    }
    out
}

/// 【上下文自管理】【生成状态尺】组装标准 `[context_freehand]` 单行状态尺，
/// 汇总当前分支轮次号、上下文占用比、已应用编辑/交接标记、累计用量与会话耗时。
///
/// 参数:
/// - `tree`: 当前会话树
/// - `context_window`: 模型有效上下文窗口上限
/// - `fixed_prefix_tokens`: 冻结系统提示词与静态工具 Schema 估算 Token 数
/// - `saved_chars`: 本轮编辑减少的字符数（用于即时估算新占用并标注 `~`）
/// - `edit_count`: 本轮落盘的 `shorten`/`drop` 条目数
/// - `handoff`: 本轮是否执行了 `handoff`
///
/// 返回:
/// - 单行 `[context_freehand] ...` 状态文本
pub fn format_meter(
    tree: &SessionTree,
    context_window: u64,
    fixed_prefix_tokens: u64,
    saved_chars: usize,
    edit_count: usize,
    handoff: bool,
) -> String {
    let branch = tree.path_to_leaf();
    let turns = branch
        .iter()
        .filter(|entry| {
            matches!(
                entry.kind,
                SessionEntryKind::Message {
                    message: LlmMessage::Assistant(_)
                }
            )
        })
        .count();
    let total = usage_totals(tree);

    // 1. 组装上下文窗口占用段
    let context_str = if handoff {
        if context_window > 0 {
            format!(
                "unknown until the next response / {} tokens",
                format_thousands(context_window)
            )
        } else {
            "unknown until the next response".to_string()
        }
    } else if context_window > 0 {
        let est = tree.estimate_context_tokens_with_overhead(fixed_prefix_tokens);
        if est == 0 {
            format!("unknown / {} tokens", format_thousands(context_window))
        } else {
            let adjusted = est.saturating_sub((saved_chars as u64 + 2) / 4);
            let pct = ((adjusted as f64 / context_window as f64) * 100.0).round() as u64;
            let tilde = if saved_chars > 0 { "~" } else { "" };
            format!(
                "{tilde}{} / {} tokens ({pct}%)",
                format_thousands(adjusted),
                format_thousands(context_window)
            )
        }
    } else {
        "unknown".to_string()
    };

    // 2. 组装编辑/交接应用结果段与累计会话耗时段
    let applied_str = if handoff {
        format!(" | {HANDOFF_APPLIED_MARK}")
    } else if edit_count > 0 {
        let suffix = if edit_count == 1 { "" } else { "s" };
        format!(" | {edit_count} edit{suffix} applied")
    } else {
        String::new()
    };

    let elapsed_str = chrono::DateTime::parse_from_rfc3339(&tree.header.timestamp)
        .ok()
        .map(|started| {
            let mins = ((chrono::Utc::now().timestamp_millis() - started.timestamp_millis()).max(0)
                as f64)
                / 60_000.0;
            format!(" | {mins:.1} min elapsed")
        })
        .unwrap_or_default();

    format!(
        "[context_freehand] turn {turns} | context {context_str}{applied_str} | total in {} (cached {}) out {}, ${:.4}{elapsed_str}",
        format_thousands(total.input),
        format_thousands(total.cache_read),
        format_thousands(total.output),
        total.cost_usd
    )
}

/// 生成 `handoff` 排队回执文案。
pub fn handoff_receipt(keep_from_id: Option<&str>) -> String {
    match keep_from_id {
        Some(id) => {
            format!("The context will hand off (keeping {id} onward) if this tool batch completes.")
        }
        None => "The context will hand off (starting fresh) if this tool batch completes.".into(),
    }
}

/// 【上下文自管理】【执行工具动作】分发并执行 `inspect` / `recall` / `shorten` / `drop` / `handoff`。
///
/// 参数:
/// - `tree`: 当前会话树只读引用
/// - `context_window`: 模型有效上下文窗口上限
/// - `fixed_prefix_tokens`: 冻结系统提示词与静态工具 Schema 估算 Token 数
/// - `collector`: 当前回合待提交动作收集器
/// - `args`: 模型传入的 JSON 参数对象
///
/// 返回:
/// - 标准化 [`ToolOutput`]（含纯文本及 `recall` 首页附带的原始图片块）
pub fn execute_freehand_action(
    tree: &SessionTree,
    context_window: u64,
    fixed_prefix_tokens: u64,
    collector: &mut FreehandTurnCollector,
    args: &Value,
) -> ToolOutput {
    let Some(action) = args["action"].as_str().map(str::trim) else {
        return ToolOutput::err_text(
            "Missing required parameter `action` (expected: inspect, shorten, drop, recall, handoff).",
        );
    };

    match action {
        "recall" => execute_recall(tree, args),
        "inspect" => execute_inspect(tree, context_window, fixed_prefix_tokens, collector, args),
        "shorten" => execute_shorten(tree, collector, args),
        "drop" => execute_drop(tree, collector, args),
        "handoff" => execute_handoff(tree, collector, args),
        other => ToolOutput::err_text(format!(
            "Unknown context_freehand action `{other}` (expected: inspect, shorten, drop, recall, handoff)."
        )),
    }
}

/// 执行 `recall`：按 2,000 Unicode 字符分页无损回读当前分支任意原始消息（首页附带原图）。
fn execute_recall(tree: &SessionTree, args: &Value) -> ToolOutput {
    let Some(id) = args["id"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return ToolOutput::err_text("A session entry ID is required.");
    };
    let Some(message) = source_message_for_recall(tree, id) else {
        return ToolOutput::err_text("No message entry with that ID on this branch.");
    };
    let blocks = message_content(message);
    let original = render_blocks(blocks);
    let chars: Vec<char> = original.chars().collect();
    let total_chars = chars.len();

    let offset = match parse_non_negative_usize(&args["offset"]) {
        Ok(v) => v,
        Err(msg) => return ToolOutput::err_text(msg),
    };
    if offset > total_chars {
        return ToolOutput::err_text("Invalid recall offset. Use an offset returned by recall.");
    }
    let end = (offset + RECALL_PAGE_SIZE).min(total_chars);
    let page_body: String = chars[offset..end].iter().collect();

    // 1. 仅在首页（offset == 0）原样重挂源消息中的全部图片块
    let images: Vec<ContentBlock> = if offset == 0 {
        blocks
            .iter()
            .filter(|b| matches!(b, ContentBlock::Image { .. }))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let image_note = if images.is_empty() {
        String::new()
    } else {
        let suffix = if images.len() == 1 { "" } else { "s" };
        format!("; {} image{suffix} attached", images.len())
    };
    let page_hint = if end < total_chars {
        format!("Next offset: {end}.")
    } else {
        "End of output.".to_string()
    };
    let header = format!(
        "Original entry {id} ({offset}–{end} of {total_chars}{image_note}). {page_hint}\n\n{page_body}"
    );

    let mut content = Vec::with_capacity(1 + images.len());
    content.push(ContentBlock::Text {
        text: header.clone(),
    });
    content.extend(images);
    ToolOutput {
        content,
        display_output: header,
        is_error: false,
        terminate: false,
        keep_open: false,
        diffs: Vec::new(),
        images: Vec::new(),
    }
}

/// 执行 `inspect`：按时间顺序分页列出当前活跃可编辑消息或已归档消息，超 30 条时附带 Top-5 最大条目提示。
fn execute_inspect(
    tree: &SessionTree,
    context_window: u64,
    fixed_prefix_tokens: u64,
    collector: &FreehandTurnCollector,
    args: &Value,
) -> ToolOutput {
    let archived_flag = args["archived"].as_bool().unwrap_or(false);
    let offset = match parse_non_negative_usize(&args["offset"]) {
        Ok(v) => v,
        Err(msg) => return ToolOutput::err_text(msg),
    };

    let projected = project_branch_entries(tree);
    let all_editable = editable_entries(&projected);
    let busy = current_turn_busy_ids(&all_editable, &collector.assistant_entry_id);
    let active_entries: Vec<_> = all_editable
        .iter()
        .filter(|e| !busy.contains(&e.id))
        .collect();
    let visible: HashSet<String> = all_editable.iter().map(|e| e.id.clone()).collect();
    let archived = archived_entries(&tree.path_to_leaf(), &visible, &busy);

    let meter_line = format_meter(tree, context_window, fixed_prefix_tokens, 0, 0, false);
    let mut header_lines = vec![meter_line];
    if !archived_flag {
        if let Some(ro) = read_only_summary(&projected) {
            header_lines.push(ro);
        }
        if !archived.is_empty() {
            header_lines.push(format!(
                "Archived: {} (inspect archived=true, then recall by id)",
                archived.len()
            ));
        }
    }

    // 1. 统一组装展示列表（活跃或归档）
    let items: Vec<(String, String, Vec<ContentBlock>)> = if archived_flag {
        archived
            .into_iter()
            .map(|a| (a.id, a.label, a.content))
            .collect()
    } else {
        active_entries
            .into_iter()
            .map(|e| {
                (
                    e.id.clone(),
                    message_role_label(&e.message),
                    message_content(&e.message).to_vec(),
                )
            })
            .collect()
    };

    if items.is_empty() {
        header_lines.push(if archived_flag {
            "No archived entries.".into()
        } else {
            "No editable entries.".into()
        });
        return ToolOutput::ok_text(header_lines.join("\n"));
    }

    if offset >= items.len() {
        let kind_label = if archived_flag { "Archived" } else { "Active" };
        return ToolOutput::err_text(format!(
            "Invalid inspect offset. {kind_label} entries: {}.",
            items.len()
        ));
    }

    let sized: Vec<(usize, &str, &str, &[ContentBlock], usize)> = items
        .iter()
        .enumerate()
        .map(|(idx, (id, label, content))| {
            (
                idx + 1,
                id.as_str(),
                label.as_str(),
                content.as_slice(),
                content_size(content, false),
            )
        })
        .collect();

    let end = (offset + INSPECT_PAGE_SIZE).min(sized.len());
    let more = if end < sized.len() {
        format!("; next offset: {end}")
    } else {
        String::new()
    };
    let section_title = if archived_flag { "Archived" } else { "Active" };
    header_lines.push(format!(
        "{section_title} entries ({}–{end} of {}, oldest first{more}):",
        offset + 1,
        sized.len()
    ));

    // 2. 超过单页容量时附带体积最大的前 5 条索引，帮助模型快速定位裁剪目标
    if sized.len() > INSPECT_PAGE_SIZE {
        let mut by_size = sized.clone();
        by_size.sort_by(|a, b| b.4.cmp(&a.4).then_with(|| a.0.cmp(&b.0)));
        let top5 = by_size
            .into_iter()
            .take(5)
            .map(|(idx, id, _, _, chars)| format!("#{idx} {id} ({chars} chars)"))
            .collect::<Vec<_>>()
            .join(", ");
        header_lines.push(format!("Largest: {top5}"));
    }

    for &(idx, id, label, content, chars) in &sized[offset..end] {
        let preview = single_line_preview(&render_blocks(content), 100);
        header_lines.push(format!("#{idx}  {id}  {label}  {chars} chars  {preview}"));
    }
    ToolOutput::ok_text(header_lines.join("\n"))
}

/// 执行 `shorten`：校验目标节点、摘要长度与可替换内容规模，排队待回合结束原子落盘。
fn execute_shorten(
    tree: &SessionTree,
    collector: &mut FreehandTurnCollector,
    args: &Value,
) -> ToolOutput {
    let Some(id) = args["id"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return ToolOutput::err_text("A session entry ID is required.");
    };
    let projected = project_branch_entries(tree);
    let all_editable = editable_entries(&projected);
    let busy = current_turn_busy_ids(&all_editable, &collector.assistant_entry_id);
    let Some(target) = all_editable
        .iter()
        .find(|e| e.id == id && !busy.contains(&e.id))
    else {
        return ToolOutput::err_text("No editable entry with that ID in the active context.");
    };

    let summary = args["summary"].as_str().map(str::trim).unwrap_or("");
    let summary_chars = summary.chars().count();
    if summary.is_empty() || summary_chars > SUMMARY_LIMIT {
        return ToolOutput::err_text(format!(
            "Provide a non-empty summary of at most {SUMMARY_LIMIT} characters."
        ));
    }
    if content_size(message_content(&target.message), true) == 0 {
        return ToolOutput::err_text(
            "This entry has nothing replaceable (only signed thinking and tool calls).",
        );
    }

    collector.actions.push(PendingFreehandAction::Shorten {
        id: id.to_string(),
        summary: summary.to_string(),
    });
    ToolOutput::ok_text(format!(
        "Edit for {id} will apply if this tool batch completes."
    ))
}

/// 执行 `drop`：解析目标所属原子组并校验角色交替约束，排队待回合结束原子落盘。
fn execute_drop(
    tree: &SessionTree,
    collector: &mut FreehandTurnCollector,
    args: &Value,
) -> ToolOutput {
    let Some(id) = args["id"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return ToolOutput::err_text("A session entry ID is required.");
    };
    let projected = project_branch_entries(tree);
    let all_editable = editable_entries(&projected);
    let busy = current_turn_busy_ids(&all_editable, &collector.assistant_entry_id);
    let already_dropped = collector.pending_dropped_ids();

    let Some(group) = drop_group(&all_editable, &busy, &projected, id, &already_dropped) else {
        return ToolOutput::err_text(
            "Cannot drop this entry: it is in your current turn, or removing it would leave two user or two assistant turns side by side. Use shorten, or drop the user message that starts its exchange instead.",
        );
    };

    let group_ids: Vec<String> = group.into_iter().map(|e| e.id).collect();
    let ids_joined = group_ids.join(", ");
    collector.actions.push(PendingFreehandAction::Drop {
        target_id: id.to_string(),
        group_ids,
    });
    ToolOutput::ok_text(format!(
        "Drop of {ids_joined} will apply if this tool batch completes; recall(id) still reads the originals."
    ))
}

/// 执行 `handoff`：校验摘要长度、可选保留起点合法性以及单工具回合独占约束，排队待回合结束原子落盘。
fn execute_handoff(
    tree: &SessionTree,
    collector: &mut FreehandTurnCollector,
    args: &Value,
) -> ToolOutput {
    let summary = args["summary"].as_str().map(str::trim).unwrap_or("");
    let summary_chars = summary.chars().count();
    if summary.is_empty() || summary_chars > SUMMARY_LIMIT {
        return ToolOutput::err_text(format!(
            "A handoff needs a summary of 1–{SUMMARY_LIMIT} characters."
        ));
    }

    let keep_from_id = args["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let projected = project_branch_entries(tree);
    let all_editable = editable_entries(&projected);
    let busy = current_turn_busy_ids(&all_editable, &collector.assistant_entry_id);
    let entries: Vec<_> = all_editable
        .into_iter()
        .filter(|e| !busy.contains(&e.id))
        .collect();

    if let Some(ref keep_id) = keep_from_id
        && !valid_keep_from(&projected, &entries, keep_id)
    {
        return ToolOutput::err_text(
            "Invalid handoff id. Pass a user or assistant entry that is not the first message in context, or omit id to start fresh.",
        );
    }

    // 1. 禁止与并行兄弟工具同轮调用，避免未读结果在交接瞬间被归档
    if collector.total_tool_calls != 1 {
        return ToolOutput::err_text(
            "Call handoff alone in its own turn, after reading every tool result you need. Nothing was handed off.",
        );
    }

    let receipt = handoff_receipt(keep_from_id.as_deref());
    collector.actions.push(PendingFreehandAction::Handoff {
        summary: summary.to_string(),
        keep_from_id,
    });
    ToolOutput::ok_text(receipt)
}

/// 计算当前正在执行工具批次所占用的节点 ID 集合（当前助手消息及其已有配对结果）。
pub(super) fn current_turn_busy_ids(
    all_editable: &[super::projection::EditableEntry],
    assistant_entry_id: &str,
) -> HashSet<String> {
    let mut busy = HashSet::new();
    busy.insert(assistant_entry_id.to_string());
    if let Some(owner_idx) = all_editable.iter().position(|e| e.id == assistant_entry_id) {
        for item in tool_group(all_editable, owner_idx) {
            busy.insert(item.id);
        }
    }
    busy
}

/// 解析可选非负整数参数 `offset`（缺省返回 `0`，负数或非法类型报错）。
fn parse_non_negative_usize(val: &Value) -> Result<usize, String> {
    if val.is_null() {
        return Ok(0);
    }
    if let Some(n) = val.as_u64() {
        return Ok(n as usize);
    }
    Err("Invalid offset: expected a non-negative integer.".into())
}

/// 将任意文本裁剪为单行紧凑预览（按 Unicode 字符数截断并折叠空白）。
fn single_line_preview(raw: &str, max_chars: usize) -> String {
    let clipped: String = raw.chars().take(max_chars).collect();
    clipped.split_whitespace().collect::<Vec<_>>().join(" ")
}
