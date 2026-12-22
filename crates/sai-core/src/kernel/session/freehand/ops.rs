//! 【上下文自管理】【工具动作执行与状态尺生成】实现 `context_freehand` 工具的 5 个核心动作
//! （`inspect` / `recall` / `shorten` / `drop` / `handoff`）以及每轮工具回合结束附着的
//! `[context_freehand]` 状态尺格式化器。

use std::collections::HashSet;

use serde_json::Value;

use crate::kernel::ai::ContentBlock;
use crate::kernel::session::{SessionEntryKind, SessionTree};
use crate::kernel::tools::ToolOutput;

use super::projection::{
    content_size, message_content, message_role_label, read_only_summary, render_blocks,
};
use super::{
    FreehandTurnCollector, HANDOFF_APPLIED_MARK, INSPECT_PAGE_SIZE, PendingFreehandAction as Edit,
    batch::{self, Op},
    estimate,
    recall::Reads,
    selection::Snapshot,
    validation,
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
        let Some(usage) = entry.assistant_usage() else {
            continue;
        };
        totals.input = totals
            .input
            .saturating_add(usage.input)
            .saturating_add(usage.cache_read)
            .saturating_add(usage.cache_write);
        totals.cache_read = totals.cache_read.saturating_add(usage.cache_read);
        totals.output = totals.output.saturating_add(usage.output);
        totals.cost_usd += usage.cost_usd;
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
/// - `saved_chars`: 本轮已计入估算的节省量，只用于标注 `~`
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
    let used = if context_window > 0 && !handoff {
        tree.estimate_context_tokens_with_overhead(fixed_prefix_tokens)
    } else {
        0
    };
    meter_at(tree, context_window, used, saved_chars, edit_count, handoff)
}

/// 【上下文自管理】【状态文本】按 tree、context_window 和已计量的 est 生成状态行，saved_chars、edit_count、handoff 标记本轮结果。
pub(super) fn meter_at(
    tree: &SessionTree,
    context_window: u64,
    est: u64,
    saved_chars: usize,
    edit_count: usize,
    handoff: bool,
) -> String {
    let branch = tree.path_to_leaf();
    let turns = branch
        .iter()
        .filter(|entry| entry.assistant_usage().is_some())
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
        if est == 0 {
            format!("unknown / {} tokens", format_thousands(context_window))
        } else {
            let adjusted = est;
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

/// 【上下文自管理】【工具执行】按 tree、context_window 和 fixed_prefix_tokens 处理 args，只向 collector 提交整批校验成功的动作，返回工具回执。
pub fn execute_freehand_action(
    tree: &SessionTree,
    context_window: u64,
    fixed_prefix_tokens: u64,
    collector: &mut FreehandTurnCollector,
    args: &Value,
) -> ToolOutput {
    match execute(tree, context_window, fixed_prefix_tokens, collector, args) {
        Ok(out) => out,
        Err(error) => {
            let error = if error.starts_with("ops[") {
                error
            } else {
                format!("ops[0] {error}")
            };
            if args.get("preview").and_then(Value::as_bool) != Some(true)
                && (collector.total_tool_calls > 1 || !collector.actions.is_empty())
            {
                collector.failed = Some(error.clone());
                collector.actions.clear();
                collector.action_indices.clear();
            }
            ToolOutput::err_text(error)
        }
    }
}

/// 【上下文自管理】【整批排队】基于 tree 和 collector 快照读取 args，按 window 与 fixed 估算，返回排队回执或错误。
fn execute(
    tree: &SessionTree,
    window: u64,
    fixed: u64,
    collector: &mut FreehandTurnCollector,
    args: &Value,
) -> Result<ToolOutput, String> {
    let request = batch::parse(args)?;
    // 【上下文自管理】【末段约定】读取结果需要继续推理，只允许在预览中同时查看原文和估算写入
    if request.writes()
        && (collector.total_tool_calls != 1 || !request.preview && !request.terminal())
    {
        return Err("final_write_required: Read or preview first. Finish other tools and answer the user before one final write-only context_freehand call. Call handoff alone. No text follows a successful write.".into());
    }
    let snapshot = Snapshot::new(tree, collector, request.legacy);
    let mut candidate = collector.clone();
    let mut reads = Reads::default();
    let mut report = Vec::new();
    let mut recall_index = 0;
    // 1. 【上下文自管理】【先读快照】所有范围只针对调用前的记录，不能在同批次引用尚未生成的摘要
    for (index, op) in request.ops.iter().enumerate() {
        let result = match op {
            Op::Inspect { archived, offset } => {
                let out = execute_inspect(
                    tree, window, fixed, collector, &snapshot, *archived, *offset,
                );
                if out.is_error {
                    Err(out.display_output)
                } else {
                    report.push(out.display_output);
                    Ok(())
                }
            }
            Op::Recall { ids, offset } => {
                recall_index = index;
                reads.add(&snapshot, ids, *offset)
            }
            _ => validation::plan(&snapshot, collector, &mut candidate.actions, op).map(|()| {
                if candidate.action_indices.len() < candidate.actions.len() {
                    candidate.action_indices.push(index);
                }
            }),
        };
        result.map_err(|e| format!("ops[{index}] {e}"))?;
    }
    let mut out = reads
        .page(&snapshot)
        .map_err(|e| format!("ops[{recall_index}] {e}"))?;
    if request.writes() {
        if let Some(error) = &collector.failed {
            return Err(format!("turn_rejected: {error}"));
        }
        let stamp = validation::stamp(tree, &collector.assistant_entry_id, &[])?;
        if collector.snapshot.as_ref().is_some_and(|s| s != &stamp) {
            return Err("stale_snapshot".into());
        }
        candidate.snapshot = Some(stamp);
        candidate.calls += 1;
        candidate.operations += request.ops.len();
        let mut effects = Vec::new();
        for edit in &candidate.actions {
            let ids = snapshot
                .rows
                .iter()
                .filter(|r| edit.targets().contains(&r.entry_id))
                .map(|r| r.display_id())
                .collect::<Vec<_>>()
                .join(",");
            effects.push(match edit {
                Edit::Shorten { .. } => format!("shorten {ids}"),
                Edit::Merge { id, .. } => format!("merge {ids} -> {id}"),
                Edit::Drop { .. } => format!("drop {ids}"),
                Edit::Handoff { keep_from_id, .. } => format!(
                    "handoff keep_from={}",
                    keep_from_id.as_deref().unwrap_or("none")
                ),
            });
        }
        let receipt = format!("queued: {}", effects.join("; "));
        let base_report = if report.is_empty() {
            receipt.clone()
        } else {
            format!("{}\n{}", report.join("\n"), receipt)
        };
        let costs = estimate::preview(
            tree,
            &snapshot,
            &candidate,
            window,
            fixed,
            &base_report,
            &out.content,
        )?;
        // 2. 【上下文自管理】【发布草稿】预览不占用摘要编号、不修改收集器，正式回执只标记为排队
        if request.preview {
            report.push(format!("preview: {}\n{costs}", effects.join("; ")));
        } else {
            report.push(receipt);
            *collector = candidate;
        }
    }
    if !report.is_empty() {
        let text = report.join("\n");
        if out.display_output.is_empty() {
            return Ok(ToolOutput::ok_text(text));
        }
        out.display_output = format!("{text}\n{}", out.display_output);
        out.content.insert(0, ContentBlock::Text { text });
    }
    Ok(out)
}

/// 【上下文自管理】【查询快照】以 window 和 fixed 为预算，按 collector 配置、snapshot 分支和 archived 分类从 offset 分页返回 tree 记录。
fn execute_inspect(
    tree: &SessionTree,
    window: u64,
    fixed: u64,
    collector: &FreehandTurnCollector,
    snapshot: &Snapshot<'_>,
    archived: bool,
    offset: usize,
) -> ToolOutput {
    let visible: HashSet<_> = snapshot.rows.iter().map(|r| &r.entry_id).collect();
    let originals: Vec<_> = snapshot
        .originals
        .iter()
        .copied()
        .filter(|e| !visible.contains(&e.id) && !snapshot.busy.contains(&e.id))
        .collect();
    let mut header_lines = vec![
        format_meter(tree, window, fixed, 0, 0, false),
        format!(
            "auto_compact_enabled={} auto_compact_threshold={}",
            collector.auto_compact && window > 0,
            crate::kernel::session::compaction::auto_compact_threshold(window, collector.settings)
        ),
        super::status::operation_totals(tree),
    ];
    if let Some(ro) = read_only_summary(&snapshot.rows) {
        header_lines.push(ro);
    }
    if !originals.is_empty() {
        header_lines.push(format!(
            "Archived: {} (inspect archived=true, then recall by id)",
            originals.len()
        ));
    }
    let mut items = Vec::new();
    if archived {
        for e in originals {
            if let SessionEntryKind::Message { message } = &e.kind {
                items.push((&e.id, e.ctx.as_ref().unwrap().number.to_string(), message));
            }
        }
    } else {
        for r in &snapshot.rows {
            if r.editable && !snapshot.busy.contains(&r.entry_id) {
                items.push((&r.entry_id, r.display_id(), &r.message));
            }
        }
    }
    if items.is_empty() {
        header_lines.push(if archived {
            "No archived entries.".into()
        } else {
            "No editable entries.".into()
        });
        return ToolOutput::ok_text(header_lines.join("\n"));
    }
    if offset >= items.len() {
        return ToolOutput::err_text(format!("invalid_offset: {offset}; entries {}", items.len()));
    }
    let end = (offset + INSPECT_PAGE_SIZE).min(items.len());
    let more = if end < items.len() {
        format!("; next offset: {end}")
    } else {
        String::new()
    };
    header_lines.push(format!(
        "{} entries ({}–{end} of {}, oldest first{more}):",
        if archived { "Archived" } else { "Active" },
        offset + 1,
        items.len()
    ));
    if items.len() > INSPECT_PAGE_SIZE {
        let mut sized = items
            .iter()
            .map(|(_, id, msg)| (content_size(message_content(msg), false), id))
            .collect::<Vec<_>>();
        sized.sort_by_key(|(chars, _)| std::cmp::Reverse(*chars));
        header_lines.push(format!(
            "Largest: {}",
            sized
                .iter()
                .take(5)
                .map(|(n, id)| format!("{id} ({n} chars)"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for (raw, id, msg) in &items[offset..end] {
        let blocks = message_content(msg);
        let preview = single_line_preview(&render_blocks(blocks), 100);
        let role = message_role_label(msg);
        let chars = content_size(blocks, false);
        header_lines.push(format!("#{id}  {raw}  {role}  {chars} chars  {preview}"));
    }
    ToolOutput::ok_text(header_lines.join("\n"))
}

/// 将任意文本裁剪为单行紧凑预览（按 Unicode 字符数截断并折叠空白）。
fn single_line_preview(raw: &str, max_chars: usize) -> String {
    let clipped: String = raw.chars().take(max_chars).collect();
    clipped.split_whitespace().collect::<Vec<_>>().join(" ")
}
