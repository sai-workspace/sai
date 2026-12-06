//! 【正文渲染】【回合过程折叠条】将已完成回合中“最后一条助手正文之前”的思考、工具、计划与中间回复
//! 渲染为紧凑单行摘要条，并支持原地展开与从顶部或底部一键再次收起。

use std::collections::HashMap;

use ratatui::style::Style;
use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::theme;
use crate::transcript::{Entry, EntryKind, Transcript, TurnProcessFold};

use super::{RenderRow, RowAction, RowCopyMeta, ToolLabelStyle};

/// 正文构建期按起始下标与锚点下标建立的回合折叠快速索引。
pub(super) struct TurnFoldLookup {
    /// 按过程起始条目下标索引（用于折叠跳过或输出展开顶部控制条）
    pub by_start: HashMap<usize, TurnProcessFold>,
    /// 仅包含处于展开态的回合，按最终正文下标索引（用于在正文前输出底部收起条）
    pub expanded_by_anchor: HashMap<usize, TurnProcessFold>,
}

impl TurnFoldLookup {
    /// 从当前对话记录构建回合过程折叠索引表。
    ///
    /// 参数:
    /// - `transcript`: 当前会话对话记录
    ///
    /// 返回:
    /// - 供 `build_body` O(1) 查询的折叠索引表
    pub(super) fn from_transcript(transcript: &Transcript) -> Self {
        let folds = transcript.active_turn_folds();
        let mut by_start = HashMap::with_capacity(folds.len());
        let mut expanded_by_anchor = HashMap::new();
        for fold in folds {
            by_start.insert(fold.start_idx, fold);
            if !fold.collapsed {
                expanded_by_anchor.insert(fold.anchor_idx, fold);
            }
        }
        Self {
            by_start,
            expanded_by_anchor,
        }
    }

    /// 若当前下标 `idx` 命中某回合过程折叠起点，执行折叠跳过或渲染展开顶部控制条。
    ///
    /// 返回:
    /// - `Some(Some(next_idx))` 表示该回合处于收起态，调用方应直接跳至 `next_idx`；
    /// - `Some(None)` 表示已输出展开顶部控制条，调用方应跳过常规段前空行继续绘制过程明细；
    /// - `None` 表示当前下标未命中任何折叠起点
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_at_start(
        &self,
        idx: usize,
        entries: &[Entry],
        width: u16,
        busy: bool,
        elapsed_ms: u64,
        tool_labels: ToolLabelStyle,
        entry_starts: &mut HashMap<u64, usize>,
        rows: &mut Vec<RenderRow>,
    ) -> Option<Option<usize>> {
        let &fold = self.by_start.get(&idx)?;
        if idx > 0 {
            rows.push(super::blank_row(entries[idx].id));
        }
        let slice = &entries[fold.start_idx..fold.anchor_idx];
        if fold.collapsed {
            let row_start = rows.len();
            for e in slice {
                entry_starts.insert(e.id, row_start);
            }
            build_collapsed_turn_fold(
                fold.anchor_id,
                slice,
                width,
                busy,
                elapsed_ms,
                tool_labels,
                rows,
            );
            return Some(Some(fold.anchor_idx));
        }
        build_expanded_turn_fold_header(
            fold.anchor_id,
            slice,
            width,
            busy,
            elapsed_ms,
            tool_labels,
            rows,
        );
        Some(None)
    }
}

/// 折叠区间内各类过程条目的统计汇总。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct TurnProcessStats {
    pub thoughts: usize,
    pub tools: usize,
    pub failed_tools: usize,
    pub running_tools: usize,
    pub plans: usize,
    pub interim_replies: usize,
    pub notices: usize,
    pub error_notices: usize,
}

impl TurnProcessStats {
    /// 统计给定折叠过程切片内的条目构成与运行/失败状态。
    ///
    /// 参数:
    /// - `entries`: 本轮最终助手正文前的过程条目切片
    ///
    /// 返回:
    /// - 聚合后的统计结构
    pub(super) fn from_entries(entries: &[Entry]) -> Self {
        let mut stats = Self::default();
        for entry in entries {
            match &entry.kind {
                EntryKind::Thought { .. } => stats.thoughts += 1,
                EntryKind::Tool { status, .. } => {
                    stats.tools += 1;
                    match status.trim().to_ascii_lowercase().as_str() {
                        "failed" | "error" | "cancelled" | "canceled" => stats.failed_tools += 1,
                        "completed" | "done" | "succeeded" | "escalated" | "degraded"
                        | "pending" => {}
                        _ => stats.running_tools += 1,
                    }
                }
                EntryKind::Plan { .. } => stats.plans += 1,
                EntryKind::Assistant { .. } => {
                    if !entry.text.trim().is_empty() {
                        stats.interim_replies += 1;
                    }
                }
                EntryKind::Notice { is_error } => {
                    stats.notices += 1;
                    if *is_error {
                        stats.error_notices += 1;
                    }
                }
                EntryKind::User { .. } => {}
            }
        }
        stats
    }
}

/// 依据统计结果聚合前导状态图标与样式（全部成功绿勾，部分异常琥珀警告，全失败标红，运行中展示动效）。
fn aggregate_status(stats: &TurnProcessStats, busy: bool, elapsed_ms: u64) -> (&'static str, Style) {
    if stats.running_tools > 0 {
        let cell = if busy {
            crate::ui::motion::tool_indicator(elapsed_ms)
        } else {
            crate::ui::motion::background_indicator(elapsed_ms)
        };
        return (cell.glyph, cell.style);
    }
    let all_tools_failed = stats.tools > 0 && stats.failed_tools == stats.tools;
    if all_tools_failed || (stats.tools == 0 && stats.error_notices > 0) {
        ("✕", theme::error())
    } else if stats.failed_tools > 0 || stats.error_notices > 0 {
        ("△", theme::warn())
    } else {
        ("✓", theme::good())
    }
}

/// 组装折叠控制行（收起态摘要行与展开态顶部控制行共用同一布局结构）。
#[allow(clippy::too_many_arguments)]
fn build_turn_fold_bar(
    anchor_id: u64,
    entries: &[Entry],
    collapsed: bool,
    width: u16,
    busy: bool,
    elapsed_ms: u64,
    tool_labels: ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    if entries.is_empty() {
        return;
    }
    let stats = TurnProcessStats::from_entries(entries);
    let (icon, icon_style) = aggregate_status(&stats, busy, elapsed_ms);
    let all_tools_failed = stats.tools > 0 && stats.failed_tools == stats.tools;

    // 1. 汇总过程构成文本（思考 / 工具 / 计划 / 中间回复 / 提示）
    let mut parts: Vec<String> = Vec::with_capacity(5);
    if stats.thoughts > 0 {
        parts.push(tool_labels.turn_fold_thoughts(stats.thoughts));
    }
    if stats.tools > 0 {
        parts.push(tool_labels.turn_fold_tools(stats.tools));
    }
    if stats.plans > 0 {
        parts.push(tool_labels.turn_fold_plans(stats.plans));
    }
    if stats.interim_replies > 0 {
        parts.push(tool_labels.turn_fold_interim_replies(stats.interim_replies));
    }
    if stats.notices > 0 {
        parts.push(tool_labels.turn_fold_notices(stats.notices));
    }

    let title = tool_labels.turn_fold_title(collapsed);
    let summary_body = if parts.is_empty() {
        title.to_string()
    } else {
        format!("{title} · {}", parts.join(" · "))
    };
    let failed_suffix = if stats.failed_tools > 0 {
        tool_labels.read_group_failed_suffix(stats.failed_tools)
    } else {
        String::new()
    };
    let running_suffix = if stats.running_tools > 0 {
        tool_labels.turn_fold_running_suffix(stats.running_tools)
    } else {
        String::new()
    };
    let fold_mark = if collapsed { " ▸" } else { " ▾" };

    // 2. 按正文可用宽度裁剪主文案，确保窄终端下尾缀与折展箭头不被挤出视野
    let reserved = 2
        + failed_suffix.width()
        + running_suffix.width()
        + fold_mark.width();
    let budget = usize::from(width).saturating_sub(reserved).max(6) as u16;
    let clipped = linebreak::clip(&summary_body, budget);

    let mut spans = vec![
        Span::styled(format!("{icon} "), icon_style),
        Span::styled(clipped, theme::dim()),
    ];
    if !failed_suffix.is_empty() {
        spans.push(Span::styled(
            failed_suffix,
            if all_tools_failed {
                theme::error()
            } else {
                theme::warn()
            },
        ));
    }
    if !running_suffix.is_empty() {
        spans.push(Span::styled(running_suffix, theme::warn()));
    }
    spans.push(Span::styled(fold_mark, theme::faint()));

    out.push(RenderRow {
        entry_id: anchor_id,
        spans,
        links: Vec::new(),
        buttons: Vec::new(),
        action: RowAction::ToggleTurnFold,
        copy_meta: RowCopyMeta {
            content_left: 0,
            decorative: true,
            join_previous: false,
        },
    });
}

/// 【正文渲染】【收起态过程摘要条】将本轮最终正文前的全部过程压缩为单行可点击摘要。
///
/// 参数:
/// - `anchor_id`: 最终助手正文条目 ID
/// - `entries`: 被折叠的过程条目切片
/// - `width`: 正文可用列宽
/// - `busy`: 当前会话是否处于生成活跃态
/// - `elapsed_ms`: 应用运行时长（毫秒）
/// - `tool_labels`: 工具标签语言风格
/// - `out`: 正文渲染行集合
#[allow(clippy::too_many_arguments)]
pub(super) fn build_collapsed_turn_fold(
    anchor_id: u64,
    entries: &[Entry],
    width: u16,
    busy: bool,
    elapsed_ms: u64,
    tool_labels: ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    build_turn_fold_bar(
        anchor_id,
        entries,
        true,
        width,
        busy,
        elapsed_ms,
        tool_labels,
        out,
    );
}

/// 【正文渲染】【展开态顶部控制条】在展开的过程明细上方绘制可点击收起的控制行。
///
/// 参数:
/// - `anchor_id`: 最终助手正文条目 ID
/// - `entries`: 展开展示的过程条目切片
/// - `width`: 正文可用列宽
/// - `busy`: 当前会话是否处于生成活跃态
/// - `elapsed_ms`: 应用运行时长（毫秒）
/// - `tool_labels`: 工具标签语言风格
/// - `out`: 正文渲染行集合
#[allow(clippy::too_many_arguments)]
pub(super) fn build_expanded_turn_fold_header(
    anchor_id: u64,
    entries: &[Entry],
    width: u16,
    busy: bool,
    elapsed_ms: u64,
    tool_labels: ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    build_turn_fold_bar(
        anchor_id,
        entries,
        false,
        width,
        busy,
        elapsed_ms,
        tool_labels,
        out,
    );
}

/// 【正文渲染】【展开态底部收起条】在展开的过程明细与最终答复正文之间绘制轻量收起按钮，避免长过程回滚寻找顶栏。
///
/// 参数:
/// - `anchor_id`: 最终助手正文条目 ID
/// - `width`: 正文可用列宽
/// - `tool_labels`: 工具标签语言风格
/// - `out`: 正文渲染行集合
pub(super) fn build_expanded_turn_fold_footer(
    anchor_id: u64,
    width: u16,
    tool_labels: ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    let label = linebreak::clip(tool_labels.turn_fold_collapse_footer(), width.max(6));
    out.push(RenderRow {
        entry_id: anchor_id,
        spans: vec![Span::styled(label, theme::faint())],
        links: Vec::new(),
        buttons: Vec::new(),
        action: RowAction::ToggleTurnFold,
        copy_meta: RowCopyMeta {
            content_left: 0,
            decorative: true,
            join_previous: false,
        },
    });
}
