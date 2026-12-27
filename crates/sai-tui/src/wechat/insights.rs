//! 【微信接入】【移动端只读观测卡片渲染】面向手机窄屏输出紧凑清晰的会话状态、
//! 综合概览（`/now`）、末尾时间线动态（`/tail`）、文件改动统计（`/diff`）、
//! 后台任务与并行 Worker（`/bg`）、长程目标（`/goal`）与增强版 `/status` / `/todo` / `/help`。

use std::collections::BTreeMap;

use crate::acp::{PlanItem, ToolDiff};
use crate::todo::{TodoStatus, count_items, parse_status};
use crate::transcript::{Entry, EntryKind, format_duration, format_short, short_id};

use super::commands::StatusSnapshot;

/// 单条后台 Shell 任务在微信卡片中的只读摘要。
#[derive(Debug, Clone)]
pub struct BgTaskSummary {
    pub label: String,
    pub elapsed_secs: u64,
}

/// 单个并行后台会话或 Worker 在微信卡片中的只读摘要。
#[derive(Debug, Clone)]
pub struct ParallelSlotSummary {
    pub label: String,
    pub status: String,
    pub elapsed_secs: Option<u64>,
    pub action: Option<String>,
    pub has_pending_permission: bool,
}

/// 当前会话长程目标在微信卡片中的只读摘要。
#[derive(Debug, Clone)]
pub struct GoalSummary {
    pub status_label: String,
    pub objective: String,
    pub tokens_used: u64,
    pub token_budget: Option<u64>,
    pub elapsed_secs: u64,
}

/// 扩展实时状态信息（供 `/status` 与 `/now` 复用）。
pub struct LiveExtras<'a> {
    pub active_action: Option<&'a str>,
    pub pending_permission_summary: Option<&'a str>,
    pub goal: Option<&'a GoalSummary>,
    pub parallel_running: usize,
    pub parallel_waiting: usize,
}

/// 渲染增强版当前会话完整状态卡片（`/status`）。
///
/// 参数:
/// - `snap`: 会话基础状态快照
/// - `extras`: 实时动作、待审批、目标与并行会话扩展摘要
///
/// 返回:
/// - 微信纯文本状态报告
pub fn format_status_card_with_extras(
    snap: &StatusSnapshot<'_>,
    extras: &LiveExtras<'_>,
) -> String {
    let sid = snap
        .session_id
        .map(short_id)
        .unwrap_or_else(|| "未连接".into());
    let title = snap
        .title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("未命名会话");
    let pct = if snap.context_window > 0 {
        (snap.context_used as f64 / snap.context_window as f64) * 100.0
    } else {
        0.0
    };
    let denom = snap.total_input + snap.total_cached_read;
    let hit = (snap.total_cached_read * 100)
        .checked_div(denom)
        .unwrap_or(0);
    let model_line = if snap.effort.trim().is_empty() {
        snap.model.to_string()
    } else {
        format!("{} (思考: {})", snap.model, snap.effort)
    };
    let mut lines = vec![
        format!("[会话状态] {}", snap.instance_label),
        format!("状态: {} · 模式: {}", snap.activity_label, snap.mode),
        format!("模型: {model_line}"),
        format!("会话: #{sid} · {title}"),
        format!("工作区: {}", snap.cwd),
        format!(
            "上下文: {}/{} ({:.1}%) · 输入 {} / 输出 {} / 缓存命中 {}%",
            format_short(snap.context_used),
            format_short(snap.context_window),
            pct,
            format_short(snap.total_input),
            format_short(snap.total_output),
            hit
        ),
        format!(
            "队列: {}（待发 {} 条）· 后台任务: {} 项",
            snap.queue_mode_label, snap.queued_count, snap.background_count
        ),
    ];
    if let Some(action) = extras
        .active_action
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("当前进度: {}", clip_inline(action, 90)));
    }
    if let Some(perm) = extras
        .pending_permission_summary
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!(
            "待审批: {}（发送 /pending 重看卡片）",
            clip_inline(perm, 80)
        ));
    }
    if let Some(goal) = extras.goal {
        let budget = goal
            .token_budget
            .map(|b| format!("/{}", format_short(b)))
            .unwrap_or_default();
        lines.push(format!(
            "长程目标: [{}] {}{budget} · {} · {}",
            goal.status_label,
            format_short(goal.tokens_used),
            format_secs(goal.elapsed_secs),
            clip_inline(&goal.objective, 60)
        ));
    }
    if extras.parallel_running > 0 || extras.parallel_waiting > 0 {
        lines.push(format!(
            "并行会话/Worker: 运行中 {} · 待审批 {}（发 /bg 查看）",
            extras.parallel_running, extras.parallel_waiting
        ));
    }
    if !snap.plan_items.is_empty() {
        let counts = count_items(snap.plan_items);
        let current_step = snap
            .plan_items
            .iter()
            .find(|i| parse_status(&i.status) == TodoStatus::InProgress)
            .map(|i| format!(" · 正在做: {}", clip_inline(&i.content, 50)))
            .unwrap_or_default();
        lines.push(format!(
            "任务清单: {}/{}{current_step}",
            counts.finished(),
            counts.total
        ));
    }
    lines.join("\n")
}

/// 兼容旧调用的默认状态卡片渲染（不含扩展字段）。
#[allow(dead_code)]
pub fn format_status_card(snap: &StatusSnapshot<'_>) -> String {
    format_status_card_with_extras(
        snap,
        &LiveExtras {
            active_action: None,
            pending_permission_summary: None,
            goal: None,
            parallel_running: 0,
            parallel_waiting: 0,
        },
    )
}

/// 渲染增强版任务清单卡片（`/todo`、`/todos`），可选附带当前长程目标摘要。
///
/// 参数:
/// - `items`: 当前任务步骤切片
/// - `goal`: 可选当前长程目标摘要
///
/// 返回:
/// - 微信纯文本任务清单
pub fn format_todo_card_with_goal(items: &[PlanItem], goal: Option<&GoalSummary>) -> String {
    if items.is_empty() && goal.is_none() {
        return "当前会话暂无任务清单。".into();
    }
    let mut lines = Vec::new();
    if let Some(g) = goal {
        lines.push(format!(
            "[目标] {} · {}（{}）",
            g.status_label,
            clip_inline(&g.objective, 70),
            format_secs(g.elapsed_secs)
        ));
    }
    if items.is_empty() {
        lines.push("任务清单: 暂无步骤（模型未调用 update_plan）。".into());
        return lines.join("\n");
    }
    let counts = count_items(items);
    let pct = (counts.finished() * 100)
        .checked_div(counts.total)
        .unwrap_or(0);
    lines.push(format!(
        "[任务清单] 进度 {}/{} ({pct}%)",
        counts.finished(),
        counts.total
    ));
    for (idx, item) in items.iter().enumerate() {
        let mark = match parse_status(&item.status) {
            TodoStatus::Completed => "[x]",
            TodoStatus::InProgress => "[~]",
            TodoStatus::Failed => "[!]",
            TodoStatus::Skipped => "[-]",
            TodoStatus::Pending => "[ ]",
        };
        lines.push(format!("{}. {mark} {}", idx + 1, item.content));
    }
    lines.join("\n")
}

/// 兼容旧调用的纯任务清单渲染。
#[allow(dead_code)]
pub fn format_todo_card(items: &[PlanItem]) -> String {
    format_todo_card_with_goal(items, None)
}

/// 【微信接入】【一键综合概览 `/now`】在单屏内汇聚核心状态、待审批提示、
/// Todo 进度与末尾最近 4 条动态，适合手机端快速扫一眼当前进展。
pub fn format_now_card(
    snap: &StatusSnapshot<'_>,
    extras: &LiveExtras<'_>,
    entries: &[Entry],
    is_generating: bool,
) -> String {
    let pct = if snap.context_window > 0 {
        (snap.context_used as f64 / snap.context_window as f64) * 100.0
    } else {
        0.0
    };
    let mut lines = vec![
        format!("[最新概览] {}", snap.instance_label),
        format!(
            "状态: {} · {} · {} · 上下文 {:.0}%",
            snap.activity_label, snap.model, snap.mode, pct
        ),
    ];
    if let Some(action) = extras
        .active_action
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("进行中: {}", clip_inline(action, 80)));
    }
    if let Some(perm) = extras
        .pending_permission_summary
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!(
            "待审批: {}（发 /pending 处理）",
            clip_inline(perm, 70)
        ));
    }
    if let Some(goal) = extras.goal {
        lines.push(format!(
            "目标[{}]: {}",
            goal.status_label,
            clip_inline(&goal.objective, 65)
        ));
    }
    if snap.background_count > 0 || extras.parallel_running > 0 || extras.parallel_waiting > 0 {
        lines.push(format!(
            "后台: 命令 {} · 并行运行 {} · 待审 {}",
            snap.background_count, extras.parallel_running, extras.parallel_waiting
        ));
    }

    // 1. 紧凑 Todo 摘要（优先展示进行中与前几条待办）
    if !snap.plan_items.is_empty() {
        let counts = count_items(snap.plan_items);
        lines.push(String::new());
        lines.push(format!("Todo ({}/{}):", counts.finished(), counts.total));
        let mut shown = 0usize;
        for item in snap.plan_items {
            let st = parse_status(&item.status);
            if st == TodoStatus::Completed && counts.total > 4 {
                continue;
            }
            let mark = todo_mark(st);
            lines.push(format!("  {mark} {}", clip_inline(&item.content, 68)));
            shown += 1;
            if shown >= 4 {
                break;
            }
        }
        if shown == 0 {
            lines.push("  全部步骤已完成。".into());
        }
    }

    // 2. 末尾最近 4 条时间线动态（跳过纯空思考与计划卡）
    let tail_lines = collect_tail_digest_lines(entries, 4, is_generating);
    lines.push(String::new());
    if tail_lines.is_empty() {
        lines.push("末尾动态: 暂无记录。".into());
    } else {
        lines.push("末尾动态:".into());
        for tl in tail_lines {
            lines.push(format!("  {tl}"));
        }
    }
    lines.push(String::new());
    lines.push("更多: /tail [n] 看末尾 · /todo 看清单 · /diff 看改动 · /bg 看后台".into());
    lines.join("\n")
}

/// 【微信接入】【末尾动态 `/tail [n]`】展示当前会话末尾最近 `count` 条可读时间线动态
/// （工具状态/输出尾部、助手回复片段、用户提问与异常提示），支持生成中实时查看进度。
pub fn format_tail_card(entries: &[Entry], count: usize, is_generating: bool) -> String {
    let limit = count.clamp(1, 20);
    let lines_body = collect_tail_digest_lines(entries, limit, is_generating);
    if lines_body.is_empty() {
        return "当前会话暂无时间线动态。".into();
    }
    let state_tag = if is_generating { " · 生成中" } else { "" };
    let mut out = vec![format!(
        "[末尾动态] 最近 {} 条{state_tag}",
        lines_body.len()
    )];
    for (idx, line) in lines_body.into_iter().enumerate() {
        out.push(format!("{}. {line}", idx + 1));
    }
    out.join("\n")
}

/// 【微信接入】【文件改动汇总 `/diff [文件名|序号]`】汇总当前会话全部工具产生的结构化 `ToolDiff`，
/// 无参数时列出全部改动文件及增删行数，指定文件名或序号时展示精简 Diff 预览。
pub fn format_diff_card(entries: &[Entry], filter: &str) -> String {
    let mut by_file: BTreeMap<String, Vec<&ToolDiff>> = BTreeMap::new();
    for entry in entries {
        if let EntryKind::Tool { diffs, .. } = &entry.kind {
            for d in diffs {
                let key = d.path.trim();
                if !key.is_empty() {
                    by_file.entry(key.to_string()).or_default().push(d);
                }
            }
        }
    }
    if by_file.is_empty() {
        return "当前会话尚无记录到的文件改动。".into();
    }
    let files: Vec<(String, Vec<&ToolDiff>)> = by_file.into_iter().collect();
    let trimmed = filter.trim();
    if trimmed.is_empty() {
        let mut total_add = 0usize;
        let mut total_del = 0usize;
        let mut lines = vec![format!("[文件改动] 共 {} 个文件", files.len())];
        for (idx, (path, list)) in files.iter().enumerate() {
            let (add, del) = sum_diff_counts(list);
            total_add += add;
            total_del += del;
            lines.push(format!("{}. {path} (+{add} / -{del})", idx + 1));
        }
        lines.push(format!("合计: +{total_add} / -{total_del} 行"));
        lines.push("发送 /diff <序号或文件名> 查看单文件变更片段。".into());
        return lines.join("\n");
    }

    // 按序号或路径子串匹配单个文件展示紧凑差异预览
    let target = if let Ok(num) = trimmed.parse::<usize>()
        && num >= 1
        && num <= files.len()
    {
        Some(&files[num - 1])
    } else {
        let lower = trimmed.to_ascii_lowercase();
        files
            .iter()
            .find(|(p, _)| p.to_ascii_lowercase().contains(&lower))
    };
    let Some((path, list)) = target else {
        return format!("未找到匹配「{trimmed}」的改动文件，可发 /diff 查看完整清单。");
    };
    let (add, del) = sum_diff_counts(list);
    let mut lines = vec![format!("[改动预览] {path} (+{add} / -{del})")];
    if let Some(last) = list.last() {
        lines.push(render_compact_diff_snippet(last, 24));
    }
    lines.join("\n")
}

/// 【微信接入】【后台与并行任务 `/bg`】汇总运行中后台 Shell 任务、并行后台会话与 Worker 状态。
pub fn format_bg_card(bg_tasks: &[BgTaskSummary], slots: &[ParallelSlotSummary]) -> String {
    if bg_tasks.is_empty() && slots.is_empty() {
        return "当前没有运行中的后台命令或并行会话/Worker。".into();
    }
    let mut lines = vec!["[后台与并行任务]".to_string()];
    if !bg_tasks.is_empty() {
        lines.push(format!("后台命令 ({}):", bg_tasks.len()));
        for (idx, t) in bg_tasks.iter().enumerate() {
            lines.push(format!(
                "  {}. {} ({})",
                idx + 1,
                clip_inline(&t.label, 64),
                format_secs(t.elapsed_secs)
            ));
        }
    }
    if !slots.is_empty() {
        if !bg_tasks.is_empty() {
            lines.push(String::new());
        }
        lines.push(format!("并行会话 / Worker ({}):", slots.len()));
        for (idx, s) in slots.iter().enumerate() {
            let dur = s
                .elapsed_secs
                .map(|sec| format!(" · {}", format_secs(sec)))
                .unwrap_or_default();
            let act = s
                .action
                .as_deref()
                .map(|a| format!(" · {}", clip_inline(a, 42)))
                .unwrap_or_default();
            let perm = if s.has_pending_permission {
                " [待审批]"
            } else {
                ""
            };
            lines.push(format!(
                "  {}. [{}] {}{perm}{dur}{act}",
                idx + 1,
                s.status,
                s.label
            ));
        }
        if slots.iter().any(|s| s.has_pending_permission) {
            lines.push("提示: 发送 /pending 重看待审批卡片，或直接回复 y / n 审批。".into());
        }
    }
    lines.join("\n")
}

/// 【微信接入】【长程目标只读卡片 `/goal`】展示当前会话长程目标状态、预算与耗时。
pub fn format_goal_card(goal: Option<&GoalSummary>) -> String {
    let Some(g) = goal else {
        return "当前会话暂无长程目标。\n用法: 发送 /goal <目标描述> [--budget 500k] 启动长程目标。".into();
    };
    let mut lines = vec![
        format!("[长程目标] 状态: {}", g.status_label),
        format!("目标: {}", clip_inline(&g.objective, 200)),
        format!("已耗时: {}", format_secs(g.elapsed_secs)),
    ];
    if let Some(budget) = g.token_budget {
        let pct = (g.tokens_used * 100).checked_div(budget).unwrap_or(0);
        lines.push(format!(
            "Token 消耗: {} / {} ({pct}%)",
            format_short(g.tokens_used),
            format_short(budget)
        ));
    } else {
        lines.push(format!("Token 消耗: {}", format_short(g.tokens_used)));
    }
    lines.push("控制: /goal pause · /goal resume · /goal edit <内容> · /goal clear".into());
    lines.join("\n")
}

/// 渲染微信文本对话指令总览帮助卡片（`/help`）。
pub fn format_help_card() -> String {
    [
        "[微信指令帮助]",
        "实时观测与进度（随时可用，不打断审批）:",
        "  /now                一屏总览状态、Todo 与末尾动态（别名 /最新 /概览）",
        "  /status             查看模型、上下文、目标与队列详情（别名 /状态）",
        "  /todo               查看任务清单与进度百分比（别名 /todos /任务）",
        "  /tail [n]           查看末尾最近 n 条工具/回复动态（别名 /log /进度 /末尾）",
        "  /diff [序号|文件名] 查看本次会话文件改动统计与片段（别名 /改动）",
        "  /bg                 查看后台命令与并行会话/Worker 状态（别名 /workers /后台）",
        "  /pending            重发当前待审批权限卡或提问卡（别名 /审批）",
        "  /last [n]           重看最近第 n 条完整助手回复（别名 /最近）",
        "  /goal [子命令]      无参查看目标进度；带参透传创建/暂停/恢复/清除",
        "",
        "会话与工作区:",
        "  /new [路径或目录名] 创建新会话（/new ? 交互选目录）",
        "  /ws [路径]          切换工作区并新建会话（别名 /cd /工作区）",
        "  /resume [关键词|all] 浏览并切换历史会话（别名 /switch /会话）",
        "",
        "模型与执行策略:",
        "  /model [序号|名称]  切换模型（别名 /模型）",
        "  /effort [等级]      切换思考等级（别名 /思考）",
        "  /mode [模式]        切换执行模式（别名 /模式）",
        "  /queue [操作]       管理待发队列与插话模式（别名 /队列）",
        "  /stop · /cancel     中断当前回复 / 取消交互菜单",
        "  /compact · /jev · /tools · /codemode  透传内核控制指令",
        "",
        "多实例与发图:",
        "  /ls · /use <N>      查看在线实例并切换焦点（或用 #N 消息 定向）",
        "  发送图片后发 /end   暂存多张图片，发 /end [说明] 一次提交",
    ]
    .join("\n")
}

/// 从时间线末尾提取最多 `limit` 条高信噪比单行摘要（跳过计划卡与空白思考块）。
fn collect_tail_digest_lines(entries: &[Entry], limit: usize, is_generating: bool) -> Vec<String> {
    let mut picked = Vec::new();
    for (rev_idx, entry) in entries.iter().rev().enumerate() {
        let line = match &entry.kind {
            EntryKind::Plan { .. } | EntryKind::ContextCompacted => continue,
            EntryKind::Thought { .. } => {
                if rev_idx == 0 && is_generating {
                    let preview = clip_inline(&entry.text, 60);
                    if preview.is_empty() {
                        "[思考中] …".to_string()
                    } else {
                        format!("[思考中] {preview}")
                    }
                } else {
                    continue;
                }
            }
            EntryKind::User { images, .. } => {
                let body = clip_inline(&entry.text, 80);
                let img_tag = if images.is_empty() {
                    String::new()
                } else {
                    format!(" [含{}图]", images.len())
                };
                format!("[用户] {body}{img_tag}")
            }
            EntryKind::Assistant { done_line } => {
                let body = clip_tail(&entry.text, 140);
                if body.is_empty() {
                    continue;
                }
                let tag = if done_line.is_none() && rev_idx == 0 && is_generating {
                    "[助手·输出中]"
                } else {
                    "[助手]"
                };
                format!("{tag} {body}")
            }
            EntryKind::Tool {
                name,
                title,
                status,
                output,
                diffs,
                ..
            } => {
                let st_label = match status.trim().to_ascii_lowercase().as_str() {
                    "completed" | "done" | "succeeded" => "完成",
                    "failed" | "error" => "失败",
                    "cancelled" | "canceled" => "已取消",
                    _ => "执行中",
                };
                let label = if title.trim().is_empty() {
                    name.as_str()
                } else {
                    title.as_str()
                };
                let mut detail = String::new();
                if !diffs.is_empty() {
                    let (add, del) = sum_diff_refs(diffs);
                    detail = format!(" ({}文件 +{add}/-{del})", diffs.len());
                } else if st_label == "失败" && !output.trim().is_empty() {
                    detail = format!(" -> {}", clip_inline(output, 60));
                } else if st_label == "执行中" && !output.trim().is_empty() {
                    detail = format!(" | {}", clip_tail(output, 50));
                }
                format!("[工具·{st_label}] {}{detail}", clip_inline(label, 68))
            }
            EntryKind::Notice { is_error } => {
                let tag = if *is_error { "[错误]" } else { "[提示]" };
                format!("{tag} {}", clip_inline(&entry.text, 90))
            }
            EntryKind::GoalTurn { round, .. } => {
                format!("[目标·第{round}轮] {}", clip_inline(&entry.text, 72))
            }
        };
        picked.push(line);
        if picked.len() >= limit {
            break;
        }
    }
    picked.reverse();
    picked
}

fn todo_mark(status: TodoStatus) -> &'static str {
    match status {
        TodoStatus::Completed => "[x]",
        TodoStatus::InProgress => "[~]",
        TodoStatus::Failed => "[!]",
        TodoStatus::Skipped => "[-]",
        TodoStatus::Pending => "[ ]",
    }
}

fn sum_diff_counts(list: &[&ToolDiff]) -> (usize, usize) {
    let mut add = 0usize;
    let mut del = 0usize;
    for d in list {
        let (a, r) = single_diff_counts(d);
        add += a;
        del += r;
    }
    (add, del)
}

fn sum_diff_refs(list: &[ToolDiff]) -> (usize, usize) {
    let mut add = 0usize;
    let mut del = 0usize;
    for d in list {
        let (a, r) = single_diff_counts(d);
        add += a;
        del += r;
    }
    (add, del)
}

fn single_diff_counts(d: &ToolDiff) -> (usize, usize) {
    let diff = similar::TextDiff::from_lines(d.old_text.as_str(), d.new_text.as_str());
    let mut add = 0usize;
    let mut del = 0usize;
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => add += 1,
            similar::ChangeTag::Delete => del += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    (add, del)
}

fn render_compact_diff_snippet(d: &ToolDiff, max_lines: usize) -> String {
    let diff = similar::TextDiff::from_lines(d.old_text.as_str(), d.new_text.as_str());
    let mut out = Vec::new();
    let mut truncated = false;
    for change in diff.iter_all_changes() {
        let prefix = match change.tag() {
            similar::ChangeTag::Insert => "+",
            similar::ChangeTag::Delete => "-",
            similar::ChangeTag::Equal => continue,
        };
        if out.len() >= max_lines {
            truncated = true;
            break;
        }
        let line = change.value().trim_end_matches(['\r', '\n']);
        out.push(format!("{prefix} {}", clip_inline(line, 88)));
    }
    if out.is_empty() {
        return "（内容无行级差异）".into();
    }
    if truncated {
        out.push(format!("…（仅展示前 {max_lines} 行变更）"));
    }
    out.join("\n")
}

fn format_secs(secs: u64) -> String {
    format_duration(std::time::Duration::from_secs(secs))
}

fn clip_inline(raw: &str, max_chars: usize) -> String {
    let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        compact
    } else {
        let head: String = compact.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

fn clip_tail(raw: &str, max_chars: usize) -> String {
    let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = compact.chars().count();
    if count <= max_chars {
        compact
    } else {
        let skip = count.saturating_sub(max_chars);
        let tail: String = compact.chars().skip(skip).collect();
        format!("…{tail}")
    }
}
