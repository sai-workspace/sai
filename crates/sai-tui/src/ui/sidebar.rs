//! 右侧边栏：统一 2 列瑞士网格（左 0 列标题/图标槽、右轴对齐指标/耗时/时间）、
//! 紧凑身份头、活跃任务与遥测分组、发丝分隔线及会话切换区。

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::app::{
    GoalViewState, SessionLiveStatus, SidebarBotItem, SidebarSessionItem, SidebarWorkerItem,
};
use crate::background::BackgroundTask;
use crate::linebreak;
use crate::theme;
use crate::transcript::{FileChangeSummary, Transcript, short_id};
use crate::ui::HoverTarget;
use crate::ui::activity;
use crate::ui::format::format_compact_time_styled;
use crate::ui::motion;
use crate::ui::rows::ToolLabelStyle;
use crate::ui::selection::{OffscreenRows, Selection, Viewport};
use crate::ui::sidebar_changes::{SidebarChangesHits, SidebarChangesState};

/// 最近会话默认展示条数上限（活跃/运行中会话不受此上限限制，超出时底部显示 `+N more`）。
const MAX_DEFAULT_SESSIONS: usize = 6;

#[derive(Default, Debug, Clone)]
pub struct SidebarHits {
    pub area: Rect,
    pub goal_area: Rect,
    pub context_area: Rect,
    pub todo_area: Rect,
    pub todo_entry_id: Option<u64>,
    pub bg_rows: Vec<(u16, u64)>, // (screen_y, entry_id)
    pub subagent_rows: Vec<(u16, u64)>,
    pub changes: SidebarChangesHits,
    pub bot_rows: Vec<(u16, String)>,     // (screen_y, bot_id)
    pub session_rows: Vec<(u16, String)>, // (screen_y, session_id)
    /// 侧边栏最大可滚动行数（`total_lines - visible_height`）
    pub max_scroll: usize,
    pub(crate) viewport: Viewport,
    pub(crate) offscreen: OffscreenRows,
}

pub struct SidebarData<'a> {
    pub transcript: &'a Transcript,
    pub cwd: &'a str,
    pub mode_label: &'a str,
    pub code_mode_badge: Option<&'a str>,
    pub tier: Option<&'a str>,
    pub busy: bool,
    pub background_tasks: &'a [BackgroundTask],
    pub subagents: &'a [crate::subagent::Agent],
    pub started_at: Instant,
    pub sidebar_bots: &'a [SidebarBotItem],
    pub sidebar_workers: &'a [SidebarWorkerItem],
    pub sidebar_sessions: &'a [SidebarSessionItem],
    pub active_worker_header: Option<&'a (String, String, String, bool)>,
    pub tool_labels: ToolLabelStyle,
    pub hover: &'a HoverTarget,
    pub sidebar_scroll: usize,
    pub(crate) selection: Option<Selection>,
    pub changes_state: SidebarChangesState,
    pub changes_items: &'a [FileChangeSummary],
    pub current_goal: Option<&'a GoalViewState>,
}

pub fn draw(frame: &mut Frame, area: Rect, data: &SidebarData<'_>) -> SidebarHits {
    let mut hits = SidebarHits {
        area,
        ..SidebarHits::default()
    };
    if area.width < 12 || area.height < 4 {
        return hits;
    }

    // 左侧柔和竖线分隔符（上下各缩进 1 行，与内容顶底对齐，呈现悬浮面板质感）
    let sep_h = area.height.saturating_sub(2);
    if sep_h > 0 {
        let sep_lines: Vec<Line<'static>> = (0..sep_h)
            .map(|_| Line::styled("│", theme::faint()))
            .collect();
        frame.render_widget(
            Paragraph::new(sep_lines),
            Rect::new(area.x, area.y + 1, 1, sep_h),
        );
    }

    let inner = Rect::new(
        area.x + 2,
        area.y + 1,
        area.width.saturating_sub(3),
        area.height.saturating_sub(2),
    );
    let w = inner.width;
    let hover_bg = theme::palette().row_focus_bg;
    let transparent_hover = hover_bg == Color::Reset;
    let bg_cell = motion::background_indicator(motion::elapsed_ms(data.started_at.elapsed()));
    let bg_sym_padded = if bg_cell.glyph == "•" {
        "• "
    } else {
        "∙ "
    };
    let divider_line = Line::styled("─".repeat(usize::from(w)), theme::faint());

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut bg_marks: Vec<(usize, u64)> = Vec::new();
    let mut subagent_marks: Vec<(usize, u64)> = Vec::new();
    let mut bot_marks: Vec<(usize, String)> = Vec::new();
    let mut session_marks: Vec<(usize, String)> = Vec::new();

    // 1. 紧凑身份头（3 行）：主标题粗体 + 右对齐 #ID / 路径 / 模式与账号档位，消除与 Sessions 首行重复
    let collapsed_cwd = crate::paths::collapse_home_dir(data.cwd.trim());
    let short_cwd = crate::ui::format::shorten_path_left(&collapsed_cwd, w.max(4));
    if let Some((w_name, w_acp, parent_short, closed)) = data.active_worker_header {
        lines.push(build_section_header(
            &format!("Worker · {w_name}"),
            theme::accent_bold(),
            Vec::new(),
            w,
            false,
            hover_bg,
        ));
        let w_meta = data
            .tool_labels
            .sidebar_worker_meta(w_acp, parent_short, *closed)
            .trim_start()
            .to_string();
        lines.push(Line::styled(linebreak::clip(&w_meta, w), theme::dim()));
        lines.push(Line::styled(short_cwd, theme::faint()));
    } else {
        let project_name = std::path::Path::new(data.cwd.trim())
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                data.transcript
                    .title
                    .as_deref()
                    .filter(|t| !t.trim().is_empty())
            })
            .unwrap_or_else(|| data.tool_labels.sidebar_untitled_session());
        let id_spans = data
            .transcript
            .session_id
            .as_deref()
            .map(|sid| vec![Span::styled(format!("#{}", short_id(sid)), theme::faint())])
            .unwrap_or_default();
        lines.push(build_section_header(
            project_name,
            theme::text().add_modifier(Modifier::BOLD),
            id_spans,
            w,
            false,
            hover_bg,
        ));
        lines.push(Line::styled(short_cwd, theme::dim()));
        let mut meta = match data.tier {
            Some(tier) if !tier.trim().is_empty() => format!("{} · {tier}", data.mode_label),
            _ => data.mode_label.to_string(),
        };
        if let Some(badge) = data.code_mode_badge {
            meta.push_str(&format!(" · {badge}"));
        }
        lines.push(Line::styled(linebreak::clip(&meta, w), theme::faint()));
    }
    lines.push(divider_line.clone());

    // 2. 当前会话活跃区：Subagents / Background / Todos（全部对齐 0 列符号槽 + 2 列文字）
    if !data.subagents.is_empty() {
        lines.push(Line::default());
        let active_sub = data
            .subagents
            .iter()
            .filter(|a| !a.phase.finished())
            .count();
        let right_spans = if active_sub > 0 {
            vec![
                Span::styled(
                    data.tool_labels.sidebar_badge_running(active_sub),
                    theme::accent(),
                ),
                Span::styled(format!(" · {}", data.subagents.len()), theme::faint()),
            ]
        } else {
            vec![Span::styled(data.subagents.len().to_string(), theme::dim())]
        };
        lines.push(build_section_header(
            data.tool_labels.sidebar_subagents_title(),
            theme::side_title(),
            right_spans,
            w,
            false,
            hover_bg,
        ));
        let mut recent: Vec<_> = data.subagents.iter().rev().collect();
        recent.sort_by_key(|agent| agent.phase.finished());
        let content_room = usize::from(w.saturating_sub(2));
        for agent in recent.iter().take(3) {
            subagent_marks.push((lines.len(), agent.entry_id));
            let hovered = *data.hover == HoverTarget::SidebarSubagent(agent.entry_id);
            let row_bg = if hovered {
                Style::new().bg(hover_bg)
            } else {
                Style::new()
            };
            let (sym, sym_style) = match agent.phase {
                crate::subagent::Phase::Failed => ("✕ ", theme::error().patch(row_bg)),
                crate::subagent::Phase::Completed => ("✓ ", theme::good().patch(row_bg)),
                crate::subagent::Phase::Stopped => ("○ ", theme::faint().patch(row_bg)),
                crate::subagent::Phase::Launched => ("◌ ", theme::dim().patch(row_bg)),
                crate::subagent::Phase::Launching | crate::subagent::Phase::Running => {
                    (bg_sym_padded, bg_cell.style.patch(row_bg))
                }
            };
            let text_style = if hovered {
                let s = theme::text().add_modifier(Modifier::BOLD).patch(row_bg);
                if transparent_hover {
                    s.add_modifier(Modifier::UNDERLINED)
                } else {
                    s
                }
            } else if matches!(
                agent.phase,
                crate::subagent::Phase::Launching | crate::subagent::Phase::Running
            ) {
                theme::text().patch(row_bg)
            } else if agent.phase == crate::subagent::Phase::Stopped {
                theme::faint().patch(row_bg)
            } else {
                theme::dim().patch(row_bg)
            };
            let elapsed_str = agent.elapsed_label();
            let elapsed_w = elapsed_str.width();
            // 侧边栏去掉与前置图标重复的「Completed · 」前缀，直接展示完整角色名
            let role_name = agent.role_label();
            let spans = if !elapsed_str.is_empty() && content_room > elapsed_w + 5 {
                let title_room = (content_room - elapsed_w - 1) as u16;
                let clipped = linebreak::clip(role_name, title_room);
                let pad = content_room
                    .saturating_sub(clipped.width() + elapsed_w)
                    .max(1);
                vec![
                    Span::styled(sym, sym_style),
                    Span::styled(clipped, text_style),
                    Span::styled(" ".repeat(pad), row_bg),
                    Span::styled(elapsed_str, theme::faint().patch(row_bg)),
                ]
            } else {
                vec![
                    Span::styled(sym, sym_style),
                    Span::styled(linebreak::clip(role_name, w.saturating_sub(2)), text_style),
                ]
            };
            lines.push(pad_hover_line(spans, w, hovered, hover_bg));
        }
        if data.subagents.len() > 3 {
            lines.push(Line::styled(
                data.tool_labels
                    .sidebar_more_count(data.subagents.len() - 3),
                theme::faint(),
            ));
        }
    }

    if !data.background_tasks.is_empty() {
        lines.push(Line::default());
        lines.push(build_section_header(
            data.tool_labels.background_tasks_label(),
            theme::side_title(),
            vec![Span::styled(
                data.background_tasks.len().to_string(),
                theme::accent(),
            )],
            w,
            false,
            hover_bg,
        ));
        let content_room = usize::from(w.saturating_sub(2));
        for task in data.background_tasks.iter().take(3) {
            let row_idx = lines.len();
            bg_marks.push((row_idx, task.entry_id));
            let is_hover =
                matches!(data.hover, HoverTarget::SidebarBackground(id) if *id == task.entry_id);
            let row_bg = if is_hover {
                Style::new().bg(hover_bg)
            } else {
                Style::new()
            };
            let lead = bg_cell.padded_span(row_bg);
            let text_style = if is_hover {
                let s = theme::text().add_modifier(Modifier::BOLD).patch(row_bg);
                if transparent_hover {
                    s.add_modifier(Modifier::UNDERLINED)
                } else {
                    s
                }
            } else {
                theme::text()
            };
            let elapsed_str = activity::format_elapsed(task.elapsed());
            let elapsed_w = elapsed_str.width();
            let elapsed_style = if is_hover {
                theme::dim().patch(row_bg)
            } else {
                theme::faint()
            };
            let spans = if content_room > elapsed_w + 5 {
                let title_room = (content_room - elapsed_w - 1) as u16;
                let clipped = linebreak::clip(&task.label, title_room);
                let pad = content_room
                    .saturating_sub(clipped.width() + elapsed_w)
                    .max(1);
                vec![
                    lead,
                    Span::styled(clipped, text_style),
                    Span::styled(" ".repeat(pad), row_bg),
                    Span::styled(elapsed_str, elapsed_style),
                ]
            } else {
                vec![
                    lead,
                    Span::styled(
                        linebreak::clip(&task.label, w.saturating_sub(2)),
                        text_style,
                    ),
                ]
            };
            lines.push(pad_hover_line(spans, w, is_hover, hover_bg));
        }
        if data.background_tasks.len() > 3 {
            lines.push(Line::styled(
                data.tool_labels
                    .background_more_label(data.background_tasks.len() - 3),
                theme::faint(),
            ));
        }
    }

    // 2.6 待办 Todos（始终保持多行排版）
    let todo_rows = super::sidebar_telemetry::append_todos_section(&mut lines, data, w, hover_bg);

    // 2.7 当前长程目标 Goal 状态卡（可点击打开管理面板）
    let goal_rows = super::sidebar_telemetry::append_goal_section(&mut lines, data, w, hover_bg);

    // 3. 当前会话遥测与改动成组（Context + Usage + Changes）
    let context_rows =
        super::sidebar_telemetry::append_context_section(&mut lines, data, w, hover_bg);
    super::sidebar_telemetry::append_usage_section(&mut lines, data, w);
    let changes_marks =
        super::sidebar_changes::append_changes_section(&mut lines, data, w, inner.height, hover_bg);

    // 4. 跨会话切换区（发丝线隔开当前会话与切换面板：Bots + Workers + Sessions）
    let has_switch_sections = !data.sidebar_bots.is_empty()
        || !data.sidebar_workers.is_empty()
        || !data.sidebar_sessions.is_empty();
    if has_switch_sections && lines.len() > 4 {
        // 矮视口且展示了改动单行摘要时紧贴分隔线，确保首屏可直达最近会话
        if inner.height >= 26 || changes_marks.header_row.is_none() {
            lines.push(Line::default());
        }
        lines.push(divider_line);
    }

    super::sidebar_bots::append_bots_section(
        &mut lines,
        &mut bot_marks,
        data.sidebar_bots,
        w,
        bg_cell,
        data.tool_labels,
        data.hover,
        hover_bg,
    );

    super::sidebar_workers::append_workers_section(
        &mut lines,
        &mut session_marks,
        data.sidebar_workers,
        w,
        bg_cell,
        data.tool_labels,
        data.hover,
        hover_bg,
    );

    if !data.sidebar_sessions.is_empty() {
        lines.push(Line::default());
        let waiting_cnt = data
            .sidebar_sessions
            .iter()
            .filter(|s| s.status == SessionLiveStatus::WaitingInput)
            .count();
        let running_cnt = data
            .sidebar_sessions
            .iter()
            .filter(|s| s.status == SessionLiveStatus::Running)
            .count();
        let active_cnt = data
            .sidebar_sessions
            .iter()
            .filter(|s| s.status != SessionLiveStatus::Inactive)
            .count();
        let mut right_badges = Vec::new();
        if waiting_cnt > 0 {
            right_badges.push(Span::styled(
                match data.tool_labels {
                    ToolLabelStyle::Zh => format!("{waiting_cnt}待输入"),
                    ToolLabelStyle::Semantic => format!("{waiting_cnt} wait"),
                },
                theme::warn().add_modifier(Modifier::BOLD),
            ));
        }
        if running_cnt > 0 {
            if !right_badges.is_empty() {
                right_badges.push(Span::styled(" · ", theme::faint()));
            }
            right_badges.push(Span::styled(
                match data.tool_labels {
                    ToolLabelStyle::Zh => format!("{running_cnt}运行"),
                    ToolLabelStyle::Semantic => format!("{running_cnt} run"),
                },
                theme::accent(),
            ));
        } else if waiting_cnt == 0 && active_cnt > 1 {
            right_badges.push(Span::styled(
                match data.tool_labels {
                    ToolLabelStyle::Zh => format!("{active_cnt}并行"),
                    ToolLabelStyle::Semantic => format!("{active_cnt} live"),
                },
                theme::dim(),
            ));
        }
        lines.push(build_section_header(
            data.tool_labels.sidebar_sessions_title(),
            theme::side_title(),
            right_badges,
            w,
            false,
            hover_bg,
        ));

        // 统一 2 列图标槽（0 列状态圆点，2 列起标题，右侧齐平多语言紧凑时间），默认收束至 6 条（活跃会话全保留）
        let show_limit = active_cnt.max(MAX_DEFAULT_SESSIONS);
        let content_room = usize::from(w.saturating_sub(2));
        for s in data.sidebar_sessions.iter().take(show_limit) {
            let row_idx = lines.len();
            session_marks.push((row_idx, s.session_id.clone()));
            let is_cur = s.is_current;
            let is_hover =
                matches!(data.hover, HoverTarget::SidebarSession(sid) if sid == &s.session_id);
            let row_bg = if is_hover {
                Style::new().bg(hover_bg)
            } else {
                Style::new()
            };
            let (status_sym, status_sym_style, right_tag, right_style) = match s.status {
                SessionLiveStatus::WaitingInput => (
                    "◈ ",
                    theme::warn().add_modifier(Modifier::BOLD).patch(row_bg),
                    match data.tool_labels {
                        ToolLabelStyle::Zh => "待输入".to_string(),
                        ToolLabelStyle::Semantic => "Wait".to_string(),
                    },
                    theme::warn().add_modifier(Modifier::BOLD).patch(row_bg),
                ),
                SessionLiveStatus::Running => (
                    bg_sym_padded,
                    if is_cur {
                        bg_cell.style.add_modifier(Modifier::BOLD).patch(row_bg)
                    } else {
                        bg_cell.style.patch(row_bg)
                    },
                    match data.tool_labels {
                        ToolLabelStyle::Zh => "运行中".to_string(),
                        ToolLabelStyle::Semantic => "Run".to_string(),
                    },
                    theme::accent().patch(row_bg),
                ),
                SessionLiveStatus::ActiveIdle { unread_done: true } => (
                    "◉ ",
                    theme::good().add_modifier(Modifier::BOLD).patch(row_bg),
                    data.tool_labels.sidebar_status_tag("done", None),
                    theme::good().patch(row_bg),
                ),
                SessionLiveStatus::ActiveIdle { unread_done: false } => {
                    let t = format_compact_time_styled(&s.updated_at, data.tool_labels);
                    let tag = if t.is_empty() {
                        data.tool_labels.sidebar_status_tag("idle", None)
                    } else {
                        t
                    };
                    let dot_style = if is_cur {
                        theme::accent_bold().patch(row_bg)
                    } else {
                        theme::good().patch(row_bg)
                    };
                    (
                        "● ",
                        dot_style,
                        tag,
                        if is_hover || is_cur {
                            theme::dim().patch(row_bg)
                        } else {
                            theme::faint().patch(row_bg)
                        },
                    )
                }
                SessionLiveStatus::Inactive => {
                    let t = format_compact_time_styled(&s.updated_at, data.tool_labels);
                    let tag = if t.is_empty() {
                        data.tool_labels.sidebar_status_tag("inactive", None)
                    } else {
                        t
                    };
                    (
                        if is_hover { "› " } else { "○ " },
                        if is_hover {
                            theme::accent().patch(row_bg)
                        } else {
                            theme::faint().patch(row_bg)
                        },
                        tag,
                        if is_hover {
                            theme::dim().patch(row_bg)
                        } else {
                            theme::faint().patch(row_bg)
                        },
                    )
                }
            };
            let title_style = if is_hover {
                let s = theme::text().add_modifier(Modifier::BOLD).patch(row_bg);
                if transparent_hover {
                    s.add_modifier(Modifier::UNDERLINED)
                } else {
                    s
                }
            } else if is_cur {
                theme::text().add_modifier(Modifier::BOLD).patch(row_bg)
            } else {
                match s.status {
                    SessionLiveStatus::WaitingInput => theme::warn().patch(row_bg),
                    SessionLiveStatus::Running
                    | SessionLiveStatus::ActiveIdle { unread_done: true } => {
                        theme::text().patch(row_bg)
                    }
                    SessionLiveStatus::ActiveIdle { unread_done: false } => {
                        theme::dim().patch(row_bg)
                    }
                    SessionLiveStatus::Inactive => theme::faint().patch(row_bg),
                }
            };
            let label = if s.title.trim().is_empty() {
                format!("#{}", short_id(&s.session_id))
            } else {
                s.title.clone()
            };
            let tag_w = right_tag.width();
            let spans = if !right_tag.is_empty() && content_room > tag_w + 4 {
                let title_room = (content_room - tag_w - 1) as u16;
                let clipped = linebreak::clip(&label, title_room);
                let pad = content_room.saturating_sub(clipped.width() + tag_w).max(1);
                vec![
                    Span::styled(status_sym, status_sym_style),
                    Span::styled(clipped, title_style),
                    Span::styled(" ".repeat(pad), row_bg),
                    Span::styled(right_tag, right_style),
                ]
            } else {
                vec![
                    Span::styled(status_sym, status_sym_style),
                    Span::styled(linebreak::clip(&label, w.saturating_sub(2)), title_style),
                ]
            };
            lines.push(pad_hover_line(spans, w, is_hover, hover_bg));
        }
        if data.sidebar_sessions.len() > show_limit {
            lines.push(Line::styled(
                data.tool_labels
                    .sidebar_more_count(data.sidebar_sessions.len() - show_limit),
                theme::faint(),
            ));
        }
    }

    let max_h = usize::from(inner.height);
    let total_lines = lines.len();
    let overflow = total_lines > max_h && max_h >= 2;
    let body_h = if overflow { max_h - 1 } else { max_h };
    let max_scroll = total_lines.saturating_sub(body_h);
    let scroll = data.sidebar_scroll.min(max_scroll);
    hits.max_scroll = max_scroll;
    // 【划词复制】【侧栏视口】排除分隔线与底部滚动提示
    hits.viewport = Viewport {
        area: Rect {
            height: body_h as u16,
            ..inner
        },
        first: scroll,
    };
    hits.offscreen = OffscreenRows::sidebar(data.selection, hits.viewport, &mut lines);

    let visible_end = scroll + body_h;
    hits.subagent_rows.extend(
        subagent_marks
            .into_iter()
            .filter(|(row, _)| *row >= scroll && *row < visible_end)
            .map(|(row, entry)| (inner.y + (row - scroll) as u16, entry)),
    );
    if let Some((start, end)) = todo_rows {
        let vis_start = start.max(scroll);
        let vis_end = end.min(visible_end);
        if vis_start < vis_end {
            hits.todo_area = Rect::new(
                inner.x,
                inner.y + (vis_start - scroll) as u16,
                inner.width,
                (vis_end - vis_start) as u16,
            );
            hits.todo_entry_id = data.transcript.latest_plan_entry_id;
        }
    }
    if let Some((start, end)) = goal_rows {
        let vis_start = start.max(scroll);
        let vis_end = end.min(visible_end);
        if vis_start < vis_end {
            hits.goal_area = Rect::new(
                inner.x,
                inner.y + (vis_start - scroll) as u16,
                inner.width,
                (vis_end - vis_start) as u16,
            );
        }
    }
    if let Some((start, end)) = context_rows {
        let vis_start = start.max(scroll);
        let vis_end = end.min(visible_end);
        if vis_start < vis_end {
            hits.context_area = Rect::new(
                inner.x,
                inner.y + (vis_start - scroll) as u16,
                inner.width,
                (vis_end - vis_start) as u16,
            );
        }
    }
    for (row_idx, eid) in bg_marks {
        if row_idx >= scroll && row_idx < visible_end {
            hits.bg_rows
                .push((inner.y + (row_idx - scroll) as u16, eid));
        }
    }
    hits.changes = changes_marks.project_to_hits(scroll, visible_end, inner.y);
    for (row_idx, bid) in bot_marks {
        if row_idx >= scroll && row_idx < visible_end {
            hits.bot_rows
                .push((inner.y + (row_idx - scroll) as u16, bid));
        }
    }
    for (row_idx, sid) in session_marks {
        if row_idx >= scroll && row_idx < visible_end {
            hits.session_rows
                .push((inner.y + (row_idx - scroll) as u16, sid));
        }
    }

    let mut shown: Vec<Line<'static>> = lines.into_iter().skip(scroll).take(body_h).collect();
    if overflow {
        let below = max_scroll.saturating_sub(scroll);
        let hint = data.tool_labels.sidebar_scroll_hint(scroll, below);
        if !hint.is_empty() {
            shown.push(Line::styled(linebreak::clip(&hint, w), theme::faint()));
        }
    }
    frame.render_widget(Paragraph::new(shown), inner);
    hits
}

/// 构造统一的侧边栏双列标题/摘要行（左侧标题，右侧元信息严格右对齐至 `width`）。
///
/// 参数:
/// - `left_text`: 左侧主标题或摘要文案
/// - `left_style`: 左侧文字样式
/// - `right_spans`: 右侧元信息片段集合（为空时仅展示左侧）
/// - `width`: 侧边栏内容净宽
/// - `hovered`: 是否处于悬停态
/// - `hover_bg`: 悬停底色
///
/// 返回:
/// - 左右双列对齐的 `Line`
pub(super) fn build_section_header(
    left_text: &str,
    left_style: Style,
    right_spans: Vec<Span<'static>>,
    width: u16,
    hovered: bool,
    hover_bg: Color,
) -> Line<'static> {
    let total_w = usize::from(width);
    let row_bg = if hovered {
        Style::new().bg(hover_bg)
    } else {
        Style::new()
    };
    let right_w: usize = right_spans.iter().map(|s| s.content.width()).sum();
    if right_w == 0 || total_w <= right_w + 4 {
        return pad_hover_line(
            vec![Span::styled(linebreak::clip(left_text, width), left_style)],
            width,
            hovered,
            hover_bg,
        );
    }
    let left_room = total_w.saturating_sub(right_w + 1).max(3) as u16;
    let clipped = linebreak::clip(left_text, left_room);
    let pad = total_w.saturating_sub(clipped.width() + right_w).max(1);
    let mut spans = vec![
        Span::styled(clipped, left_style),
        Span::styled(" ".repeat(pad), row_bg),
    ];
    spans.extend(right_spans);
    pad_hover_line(spans, width, hovered, hover_bg)
}

/// 悬停高亮行时补齐右侧底色到侧边栏净宽，使高亮条左右齐整。
pub(super) fn pad_hover_line(
    mut spans: Vec<Span<'static>>,
    width: u16,
    hovered: bool,
    bg: Color,
) -> Line<'static> {
    if hovered && bg != Color::Reset {
        let used: usize = spans.iter().map(|s| s.content.width()).sum();
        let pad = usize::from(width).saturating_sub(used);
        if pad > 0 {
            spans.push(Span::styled(" ".repeat(pad), Style::new().bg(bg)));
        }
    }
    Line::from(spans)
}
