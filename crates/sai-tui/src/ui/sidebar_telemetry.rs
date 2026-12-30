//! 侧边栏待办（Todos）、上下文进度条与紧凑用量遥测区块渲染。

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::linebreak;
use crate::theme;
use crate::todo::{self, TodoStatus};
use crate::transcript::format_short;

use super::HoverTarget;
use super::format::format_compact_tokens;
use super::sidebar::{SidebarData, build_section_header, pad_hover_line};

/// 追加侧边栏待办（Todos）区块：保持多行步骤排版，标题恒定 `side_title` 并右对齐状态计数，图标统一对齐 0 列。
///
/// 参数:
/// - `lines`: 侧边栏行缓冲
/// - `data`: 侧边栏只读状态快照
/// - `w`: 侧边栏内容净宽
/// - `hover_bg`: 悬停态行背景色
///
/// 返回:
/// - `Some((start_row, end_row))` 待办区块行区间，供点击命中计算；无待办时返回 `None`
pub(super) fn append_todos_section(
    lines: &mut Vec<Line<'static>>,
    data: &SidebarData<'_>,
    w: u16,
    hover_bg: Color,
) -> Option<(usize, usize)> {
    if data.transcript.latest_plan.is_empty() {
        return None;
    }

    // 1. 统一左标题 + 右对齐计数（完成态仅右侧计数染绿，避免整行标题抢夺视觉焦点）
    lines.push(Line::default());
    let todo_start = lines.len();
    let todo_hover = matches!(data.hover, HoverTarget::SidebarTodo);
    let row_bg = if todo_hover {
        Style::new().bg(hover_bg)
    } else {
        Style::new()
    };
    let counts = todo::count_items(&data.transcript.latest_plan);
    let all_done = counts.all_done();
    let title_style = if todo_hover {
        let s = theme::accent_bold().patch(row_bg);
        if hover_bg == Color::Reset {
            s.add_modifier(Modifier::UNDERLINED)
        } else {
            s
        }
    } else {
        theme::side_title()
    };
    let (right_text, right_style) = if todo_hover {
        (
            data.tool_labels.sidebar_hover_action("jump").to_string(),
            theme::accent().patch(row_bg),
        )
    } else {
        let style = if all_done {
            theme::good()
        } else if counts.failed > 0 {
            theme::error()
        } else {
            theme::accent()
        };
        (format!("{}/{}", counts.finished(), counts.total), style)
    };
    lines.push(build_section_header(
        data.tool_labels.plan_title(),
        title_style,
        vec![Span::styled(right_text, right_style)],
        w,
        todo_hover,
        hover_bg,
    ));

    // 2. 多行滑动窗口步骤展示，图标对齐 0 列、文字对齐 2 列（与 Subagents/Sessions 共用唯一基准线）
    let (window, above, below) = todo::visible_window(&data.transcript.latest_plan, 6);
    let text_room = w.saturating_sub(2).max(4);
    if above > 0 {
        lines.push(pad_hover_line(
            vec![Span::styled(
                data.tool_labels.todo_omitted_above(above, true),
                theme::faint().patch(row_bg),
            )],
            w,
            todo_hover,
            hover_bg,
        ));
    }
    let elapsed_ms = crate::ui::motion::elapsed_ms(data.started_at.elapsed());
    for item in window {
        let st = todo::parse_status(&item.status);
        let (sym, sym_style, text_style) =
            todo::status_visual(st, data.busy && st == TodoStatus::InProgress, elapsed_ms);
        let shown_text_style = if all_done && !todo_hover {
            theme::dim().patch(row_bg)
        } else {
            text_style.patch(row_bg)
        };
        lines.push(pad_hover_line(
            vec![
                Span::styled(format!("{sym} "), sym_style.patch(row_bg)),
                Span::styled(linebreak::clip(&item.content, text_room), shown_text_style),
            ],
            w,
            todo_hover,
            hover_bg,
        ));
    }
    if below > 0 {
        lines.push(pad_hover_line(
            vec![Span::styled(
                data.tool_labels.todo_omitted_below(below),
                theme::faint().patch(row_bg),
            )],
            w,
            todo_hover,
            hover_bg,
        ));
    }

    Some((todo_start, lines.len()))
}

/// 追加侧边栏上下文窗口占用区块（保持默认 `427.6k / 1M · 40.8%` 与 `▰`/`▱` 进度条，悬停右侧提示详情入口）。
///
/// 参数:
/// - `lines`: 侧边栏行缓冲
/// - `data`: 侧边栏只读状态快照
/// - `w`: 侧边栏内容净宽
/// - `hover_bg`: 悬停态行背景色
///
/// 返回:
/// - `Some((start_row, end_row))` 上下文区块行区间；窗口未知时返回 `None`
pub(super) fn append_context_section(
    lines: &mut Vec<Line<'static>>,
    data: &SidebarData<'_>,
    w: u16,
    hover_bg: Color,
) -> Option<(usize, usize)> {
    if data.transcript.context_window == 0 {
        return None;
    }

    lines.push(Line::default());
    let ctx_start = lines.len();
    let ctx_hover = matches!(data.hover, HoverTarget::SidebarContext);
    let row_bg = if ctx_hover {
        Style::new().bg(hover_bg)
    } else {
        Style::new()
    };
    let ctx_title_style = if ctx_hover {
        let s = theme::accent_bold().patch(row_bg);
        if hover_bg == Color::Reset {
            s.add_modifier(Modifier::UNDERLINED)
        } else {
            s
        }
    } else {
        theme::side_title()
    };
    let ctx_meta_style = if ctx_hover {
        theme::text().patch(row_bg)
    } else {
        theme::dim()
    };
    let right_spans = if ctx_hover {
        vec![Span::styled(
            crate::i18n::t(data.tool_labels, "查看明细", "Details"),
            theme::accent().patch(row_bg),
        )]
    } else {
        Vec::new()
    };
    lines.push(build_section_header(
        data.tool_labels.sidebar_context_title(),
        ctx_title_style,
        right_spans,
        w,
        ctx_hover,
        hover_bg,
    ));

    let used = data.transcript.context_used;
    let win = data.transcript.context_window;
    let pct = (used as f64 / win.max(1) as f64) * 100.0;
    lines.push(pad_hover_line(
        vec![Span::styled(
            format!(
                "  {} / {} · {:.1}%",
                format_short(used),
                format_short(win),
                pct
            ),
            ctx_meta_style,
        )],
        w,
        ctx_hover,
        hover_bg,
    ));

    let bar_w = usize::from(w.saturating_sub(2)).clamp(8, 22);
    let raw_filled = ((used as f64 / win.max(1) as f64) * bar_w as f64).round() as usize;
    let filled = if used > 0 { raw_filled.max(1) } else { 0 }.min(bar_w);
    let empty = bar_w.saturating_sub(filled);
    let bar_fill_style = if pct >= 90.0 {
        theme::error()
    } else if pct >= 75.0 {
        theme::warn()
    } else {
        theme::accent()
    };
    lines.push(pad_hover_line(
        vec![
            Span::styled("  ", row_bg),
            Span::styled("▰".repeat(filled), bar_fill_style.patch(row_bg)),
            Span::styled("▱".repeat(empty), theme::faint().patch(row_bg)),
        ],
        w,
        ctx_hover,
        hover_bg,
    ));

    Some((ctx_start, lines.len()))
}

/// 追加紧凑用量遥测区块（紧邻上下文成组展示：左标题 + 右对齐缓存命中率，次行左输入输出 + 右总计）。
///
/// 参数:
/// - `lines`: 侧边栏行缓冲
/// - `data`: 侧边栏只读状态快照
/// - `w`: 侧边栏内容净宽
pub(super) fn append_usage_section(lines: &mut Vec<Line<'static>>, data: &SidebarData<'_>, w: u16) {
    let total_io = data.transcript.total_input + data.transcript.total_output;
    if total_io == 0 {
        return;
    }

    lines.push(Line::default());
    let denom = data.transcript.total_input + data.transcript.total_cached_read;
    let total_all = format_compact_tokens(total_io + data.transcript.total_cached_read);
    let right_header = if denom > 0 && data.transcript.total_cached_read > 0 {
        let hit = (data.transcript.total_cached_read * 100) / denom;
        let hit_style = if hit >= 50 {
            theme::good()
        } else {
            theme::dim()
        };
        vec![Span::styled(
            data.tool_labels.cache_hit_label(hit, false),
            hit_style,
        )]
    } else {
        vec![Span::styled(total_all.clone(), theme::dim())]
    };
    lines.push(build_section_header(
        data.tool_labels.sidebar_usage_title(),
        theme::side_title(),
        right_header,
        w,
        false,
        Color::Reset,
    ));

    let io_left = data.tool_labels.sidebar_usage_io(
        &format_compact_tokens(data.transcript.total_input),
        &format_compact_tokens(data.transcript.total_output),
    );
    let right_total = if denom > 0 && data.transcript.total_cached_read > 0 {
        vec![Span::styled(total_all, theme::faint())]
    } else {
        Vec::new()
    };
    lines.push(build_section_header(
        &io_left,
        theme::dim(),
        right_total,
        w,
        false,
        Color::Reset,
    ));
}

/// 追加当前会话长程目标（Goal）卡片：展示状态徽标、单行目标预览、实时耗时与可选预算进度条。
pub(super) fn append_goal_section(
    lines: &mut Vec<Line<'static>>,
    data: &SidebarData<'_>,
    w: u16,
    hover_bg: Color,
) -> Option<(usize, usize)> {
    let gv = data.current_goal?;
    let g = &gv.goal;
    let elapsed = gv.live_time_used_seconds(
        std::time::Instant::now(),
        data.transcript
            .turn_started
            .filter(|_| data.busy && !data.mode_label.eq_ignore_ascii_case("plan")),
    );
    lines.push(Line::default());
    let start = lines.len();
    let hovered = matches!(data.hover, HoverTarget::SidebarGoal);
    let row_bg = if hovered {
        Style::new().bg(hover_bg)
    } else {
        Style::new()
    };
    let title_style = if hovered {
        let s = theme::accent_bold().patch(row_bg);
        if hover_bg == Color::Reset {
            s.add_modifier(Modifier::UNDERLINED)
        } else {
            s
        }
    } else {
        theme::side_title()
    };
    let status_style = match g.status {
        crate::acp::ThreadGoalStatus::Active => theme::accent_bold().patch(row_bg),
        crate::acp::ThreadGoalStatus::Complete => theme::good().patch(row_bg),
        crate::acp::ThreadGoalStatus::Blocked
        | crate::acp::ThreadGoalStatus::UsageLimited
        | crate::acp::ThreadGoalStatus::BudgetLimited => theme::warn().patch(row_bg),
        crate::acp::ThreadGoalStatus::Sleeping | crate::acp::ThreadGoalStatus::Paused => {
            theme::dim().patch(row_bg)
        }
    };
    lines.push(build_section_header(
        crate::i18n::t(data.tool_labels, "目标", "Goal"),
        title_style,
        vec![Span::styled(
            crate::kernel::goal::display::status_label(g, crate::i18n::is_en(data.tool_labels)),
            status_style,
        )],
        w,
        hovered,
        hover_bg,
    ));

    let preview = linebreak::clip(&g.objective.replace('\n', " "), w.saturating_sub(2).max(4));
    lines.push(pad_hover_line(
        vec![
            Span::styled("  ", row_bg),
            Span::styled(preview, theme::text().patch(row_bg)),
        ],
        w,
        hovered,
        hover_bg,
    ));

    let elapsed_s = crate::app::goal::format_goal_elapsed_seconds(elapsed);
    let meta = match g.token_budget {
        Some(budget) => format!(
            "  {} / {} · {elapsed_s}",
            format_compact_tokens(g.tokens_used),
            format_compact_tokens(budget)
        ),
        None => format!(
            "  {} tok · {elapsed_s}",
            format_compact_tokens(g.tokens_used)
        ),
    };
    lines.push(pad_hover_line(
        vec![Span::styled(
            linebreak::clip(&meta, w),
            theme::dim().patch(row_bg),
        )],
        w,
        hovered,
        hover_bg,
    ));

    if let Some(pct) = crate::kernel::goal::display::budget_percent(g).map(f64::from) {
        let bar_w = usize::from(w.saturating_sub(8)).min(22);
        let raw_filled = ((pct / 100.0) * bar_w as f64).round() as usize;
        let filled = if g.tokens_used > 0 {
            raw_filled.max(1)
        } else {
            0
        }
        .min(bar_w);
        let empty = bar_w.saturating_sub(filled);
        let fill_style = if pct >= 90.0 {
            theme::error()
        } else if pct >= 75.0 {
            theme::warn()
        } else {
            theme::accent()
        };
        lines.push(pad_hover_line(
            vec![
                Span::styled("  ", row_bg),
                Span::styled("▰".repeat(filled), fill_style.patch(row_bg)),
                Span::styled("▱".repeat(empty), theme::faint().patch(row_bg)),
                Span::styled(format!(" {pct:.0}%"), fill_style.patch(row_bg)),
            ],
            w,
            hovered,
            hover_bg,
        ));
    }

    Some((start, lines.len()))
}
