//! 【内置内核】【Jev 参与过程 TUI 事件广播】将 Jev 回合前导预选与权限自动审计的开始、
//! 命中得分、自动放行/拦截与降级回退实时发射为紧凑时间线卡片，供 TUI 正文与底部状态行展示。

use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::acp::{AcpEvent, SessionUpdate};
use crate::kernel::jev::{AuditOutcome, Candidate, CandidateKind, DetailedSelection};

/// Jev 路由评估卡片在 ACP 协议中使用的专属工具类别标识。
pub const JEV_ROUTE_KIND: &str = "jev_route";
/// Jev 权限审计卡片在 ACP 协议中使用的专属工具类别标识。
pub const JEV_AUDIT_KIND: &str = "jev_audit";

/// 候选集分类数量快照。
#[derive(Debug, Clone, Copy, Default)]
pub struct CandidateCounts {
    pub tools: usize,
    pub skills: usize,
    pub memories: usize,
}

impl CandidateCounts {
    /// 统计候选切片中工具、技能与记忆的各自条数。
    pub fn from_candidates(candidates: &[Candidate]) -> Self {
        let mut counts = Self::default();
        for cand in candidates {
            match cand.kind {
                CandidateKind::Tool => counts.tools += 1,
                CandidateKind::Skill => counts.skills += 1,
                CandidateKind::Memory => counts.memories += 1,
            }
        }
        counts
    }

    /// 返回三类候选总数。
    pub const fn total(self) -> usize {
        self.tools + self.skills + self.memories
    }
}

/// 【内置内核】【广播 Jev 路由开始事件】在发起 System One Noul 批量评估前推送进行中卡片。
///
/// 参数:
/// - `tx`: ACP 事件发送通道
/// - `session_id`: 当前会话 ID
/// - `call_id`: 本次 Jev 路由事件唯一 ID
/// - `counts`: 候选分类统计
/// - `threshold`: 当前概率门槛
pub fn emit_jev_route_start(
    tx: &mpsc::UnboundedSender<AcpEvent>,
    session_id: &str,
    call_id: &str,
    counts: CandidateCounts,
    threshold: f64,
) {
    let title = format!(
        "评估 {} 项候选（工具 {} · 技能 {} · 记忆 {}）",
        counts.total(),
        counts.tools,
        counts.skills,
        counts.memories
    );
    let _ = tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::ToolCall {
            call_id: call_id.to_string(),
            name: JEV_ROUTE_KIND.into(),
            title,
            kind: JEV_ROUTE_KIND.into(),
            status: "in_progress".into(),
            raw_input: Some(json!({
                "phase": "preselect",
                "candidates": counts.total(),
                "tools": counts.tools,
                "skills": counts.skills,
                "memories": counts.memories,
                "threshold": threshold,
            })),
            output: None,
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
}

/// 【内置内核】【广播 Jev 路由完成事件】将命中资源、概率得分与耗时回写至时间线卡片。
///
/// 参数:
/// - `tx`: ACP 事件发送通道
/// - `session_id`: 当前会话 ID
/// - `call_id`: 本次 Jev 路由事件唯一 ID
/// - `detailed`: 带概率分数的筛选结果
/// - `counts`: 候选分类统计
/// - `threshold`: 当前概率门槛
/// - `elapsed_ms`: 本次评估墙钟耗时（毫秒）
pub fn emit_jev_route_finish(
    tx: &mpsc::UnboundedSender<AcpEvent>,
    session_id: &str,
    call_id: &str,
    detailed: &DetailedSelection,
    counts: CandidateCounts,
    threshold: f64,
    elapsed_ms: u128,
) {
    // 1. 组装折叠态单行摘要：命中时直接呈现各类解锁名称，未命中时说明候选总数与耗时
    let title = if detailed.selection.is_empty() {
        format!("评估 {} 项，无新增命中 ({elapsed_ms}ms)", counts.total())
    } else {
        let mut parts = Vec::new();
        if !detailed.selection.tools.is_empty() {
            parts.push(format!(
                "工具 {}",
                compact_names(&detailed.selection.tools, 2)
            ));
        }
        if !detailed.selection.skills.is_empty() {
            parts.push(format!(
                "技能 {}",
                compact_names(&detailed.selection.skills, 2)
            ));
        }
        if !detailed.selection.memories.is_empty() {
            parts.push(format!(
                "记忆 {}",
                compact_names(&detailed.selection.memories, 2)
            ));
        }
        format!("{} ({elapsed_ms}ms)", parts.join(" · "))
    };

    // 2. 组装展开态结构化得分明细（含近阈值参考项，方便调整 /jev 阈值）
    let mut lines = vec![format!(
        "阶段: 回合前导预选 | 候选: {}（工具 {} / 技能 {} / 记忆 {}）| 阈值: {:.2} | 耗时: {}ms",
        counts.total(),
        counts.tools,
        counts.skills,
        counts.memories,
        threshold,
        elapsed_ms
    )];
    if detailed.selected.is_empty() {
        lines.push("命中结果: 无达标候选".into());
    } else {
        lines.push(format!("命中结果 ({} 项):", detailed.selected.len()));
        for item in &detailed.selected {
            lines.push(format!(
                "  [{}] {}  p={:.2}",
                kind_cn(item.kind),
                item.name,
                item.probability
            ));
        }
    }
    if !detailed.near_misses.is_empty() {
        lines.push("未达标参考（按概率降序）:".into());
        for item in &detailed.near_misses {
            lines.push(format!(
                "  [{}] {}  p={:.2}",
                kind_cn(item.kind),
                item.name,
                item.probability
            ));
        }
    }

    let _ = tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::ToolCallUpdate {
            call_id: call_id.to_string(),
            name: None,
            title: Some(title),
            kind: None,
            status: Some("completed".into()),
            raw_input: None,
            output: Some(lines.join("\n")),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
}

/// 【内置内核】【广播 Jev 路由降级事件】网络超时或服务异常时以非致命降级状态收敛卡片。
///
/// 参数:
/// - `tx`: ACP 事件发送通道
/// - `session_id`: 当前会话 ID
/// - `call_id`: 本次 Jev 路由事件唯一 ID
/// - `reason`: 降级错误说明
/// - `elapsed_ms`: 耗时（毫秒）
pub fn emit_jev_route_degraded(
    tx: &mpsc::UnboundedSender<AcpEvent>,
    session_id: &str,
    call_id: &str,
    reason: &str,
    elapsed_ms: u128,
) {
    let brief = clip_inline(reason, 96);
    let title = format!("评估降级，直连主模型 ({elapsed_ms}ms)");
    let output = format!("状态: 已安全跳过预选并继续主对话\n耗时: {elapsed_ms}ms\n原因: {brief}");
    let _ = tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::ToolCallUpdate {
            call_id: call_id.to_string(),
            name: None,
            title: Some(title),
            kind: None,
            status: Some("degraded".into()),
            raw_input: None,
            output: Some(output),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
}

/// 【内置内核】【广播 Jev 权限审计开始事件】在发起 System One Choice 权限审核前推送进行中卡片。
///
/// 参数:
/// - `tx`: ACP 事件发送通道
/// - `session_id`: 当前会话 ID
/// - `audit_call_id`: 本次审计事件唯一 ID
/// - `tool_name`: 被审核工具名称
/// - `tool_title`: 被审核操作简述
/// - `min_probability`: 生效概率门槛
/// - `min_confidence`: 生效置信度门槛
pub fn emit_jev_audit_start(
    tx: &mpsc::UnboundedSender<AcpEvent>,
    session_id: &str,
    audit_call_id: &str,
    tool_name: &str,
    tool_title: &str,
    min_probability: f64,
    min_confidence: f64,
) {
    let brief = clip_inline(tool_title, 48);
    let title = format!("审核 {tool_name}: {brief}");
    let _ = tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::ToolCall {
            call_id: audit_call_id.to_string(),
            name: JEV_AUDIT_KIND.into(),
            title,
            kind: JEV_AUDIT_KIND.into(),
            status: "in_progress".into(),
            raw_input: Some(json!({
                "tool": tool_name,
                "target": tool_title,
                "minimumProbability": min_probability,
                "minimumConfidence": min_confidence,
            })),
            output: None,
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
}

/// 【内置内核】【广播 Jev 权限审计结果事件】按自动放行、自动拦截或降级转人工更新卡片状态与明细。
///
/// 参数:
/// - `tx`: ACP 事件发送通道
/// - `session_id`: 当前会话 ID
/// - `audit_call_id`: 本次审计事件唯一 ID
/// - `tool_name`: 被审核工具名称
/// - `tool_title`: 被审核操作简述
/// - `outcome`: Jev 审计裁决结果
/// - `elapsed_ms`: 审计耗时（毫秒）
pub fn emit_jev_audit_finish(
    tx: &mpsc::UnboundedSender<AcpEvent>,
    session_id: &str,
    audit_call_id: &str,
    tool_name: &str,
    tool_title: &str,
    outcome: &AuditOutcome,
    elapsed_ms: u128,
) {
    let brief = clip_inline(tool_title, 44);
    let (status, title, output) = match outcome {
        AuditOutcome::Allow(summary) => {
            let metrics = extract_parenthesized_metrics(summary);
            let title = if metrics.is_empty() {
                format!("自动放行 {tool_name} ({elapsed_ms}ms)")
            } else {
                format!("自动放行 {tool_name} ({metrics} · {elapsed_ms}ms)")
            };
            let out = format!(
                "裁决: 自动放行\n工具: {tool_name}\n操作: {brief}\n耗时: {elapsed_ms}ms\n详情: {summary}"
            );
            ("completed", title, out)
        }
        AuditOutcome::Deny(reason) => {
            let metrics = extract_parenthesized_metrics(reason);
            let title = if metrics.is_empty() {
                format!("自动拦截 {tool_name} ({elapsed_ms}ms)")
            } else {
                format!("自动拦截 {tool_name} ({metrics} · {elapsed_ms}ms)")
            };
            let out = format!(
                "裁决: 自动拦截\n工具: {tool_name}\n操作: {brief}\n耗时: {elapsed_ms}ms\n详情: {reason}"
            );
            ("failed", title, out)
        }
        AuditOutcome::Escalate(esc) => {
            let title = format!("{} · {tool_name} ({elapsed_ms}ms)", esc.kind.drawer_badge());
            let out = format!(
                "裁决: 降级转人工确认\n工具: {tool_name}\n操作: {brief}\n耗时: {elapsed_ms}ms\n归因: {}",
                esc.summary
            );
            ("escalated", title, out)
        }
    };

    let _ = tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::ToolCallUpdate {
            call_id: audit_call_id.to_string(),
            name: None,
            title: Some(title),
            kind: None,
            status: Some(status.into()),
            raw_input: None,
            output: Some(output),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
}

/// 【内置内核】【回放历史 Jev 预选卡片】在 `/resume` 或 `/tree` 回放历史会话路径时，
/// 将落盘的 `<jev-preselect>` 内部块还原为紧凑折叠的 `jev_route` 卡片而非空白消失。
///
/// 参数:
/// - `entry_id`: 会话树节点 ID
/// - `raw_text`: `<jev-preselect>...</jev-preselect>` 原始文本
///
/// 返回:
/// - 解析成功时返回 `SessionUpdate::ToolCall`，结构不完整时返回 `None`
pub fn replay_preselect_tool_update(entry_id: &str, raw_text: &str) -> Option<SessionUpdate> {
    let trimmed = raw_text.trim();
    let body = trimmed
        .strip_prefix("<jev-preselect>")?
        .strip_suffix("</jev-preselect>")?
        .trim();
    let payload: Value = serde_json::from_str(body).ok()?;
    let tools = extract_name_list(&payload["tools"]);
    let mut skills = extract_name_list(&payload["sai_builtin_skills"]);
    skills.extend(extract_name_list(&payload["skills"]));
    let memories = extract_name_list(&payload["memories"]);
    if tools.is_empty() && skills.is_empty() && memories.is_empty() {
        return None;
    }

    let mut parts = Vec::new();
    let mut detail_lines = vec!["阶段: 回合前导预选（历史回放）".to_string()];
    if !tools.is_empty() {
        parts.push(format!("工具 {}", compact_names(&tools, 2)));
        detail_lines.push(format!("解锁工具: {}", tools.join(", ")));
    }
    if !skills.is_empty() {
        parts.push(format!("技能 {}", compact_names(&skills, 2)));
        detail_lines.push(format!("预告技能: {}", skills.join(", ")));
    }
    if !memories.is_empty() {
        parts.push(format!("记忆 {}", compact_names(&memories, 2)));
        detail_lines.push(format!("注入记忆: {}", memories.join(", ")));
    }

    Some(SessionUpdate::ToolCall {
        call_id: format!("jev-replay-{entry_id}"),
        name: JEV_ROUTE_KIND.into(),
        title: parts.join(" · "),
        kind: JEV_ROUTE_KIND.into(),
        status: "completed".into(),
        raw_input: None,
        output: Some(detail_lines.join("\n")),
        diffs: Vec::new(),
        images: Vec::new(),
    })
}

fn extract_name_list(val: &Value) -> Vec<String> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item["name"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn compact_names(names: &[String], max_inline: usize) -> String {
    if names.len() <= max_inline {
        names.join(", ")
    } else {
        let head = names[..max_inline].join(", ");
        format!("{head} (+{})", names.len() - max_inline)
    }
}

fn kind_cn(kind: CandidateKind) -> &'static str {
    match kind {
        CandidateKind::Tool => "工具",
        CandidateKind::Skill => "技能",
        CandidateKind::Memory => "记忆",
    }
}

fn extract_parenthesized_metrics(text: &str) -> &str {
    let Some(start) = text.rfind('（') else {
        return "";
    };
    let rest = &text[start + '（'.len_utf8()..];
    rest.split('）').next().unwrap_or("")
}

fn clip_inline(text: &str, max_chars: usize) -> String {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        compact
    } else {
        let head: String = compact.chars().take(max_chars).collect();
        format!("{head}…")
    }
}
