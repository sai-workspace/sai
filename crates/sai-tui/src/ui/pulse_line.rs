//! 流光状态行、Toast 反馈、后台/子代理活跃标记、「回到底部」按钮与迷你滚动条渲染模块。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::background::BackgroundTask;
use crate::linebreak;
use crate::theme;

use super::{HoverTarget, ViewState, activity};
use crate::transcript::TokenSpeedState;

#[cfg(test)]
mod tests;

/// 【终端】【生成提示】在剩余宽度 width 内优先保留后台提示 background，空间充足时附加速度 speed，返回右对齐行。
fn busy_hints(width: u16, speed: Option<Span<'static>>, background: &'static str) -> Line<'static> {
    let mut spans = Vec::new();
    if !background.is_empty() {
        spans.push(Span::styled(background, theme::faint()));
    }
    let separator = if background.is_empty() { 0 } else { 3 };
    if let Some(rate) = speed
        && rate.width() + background.width() + separator + 16 <= usize::from(width)
    {
        if separator != 0 {
            spans.push(Span::styled(" · ", theme::faint()));
        }
        spans.push(rate);
    }
    Line::from(spans).right_aligned()
}

/// 【终端】【速度状态】根据实时或最近有效测速生成不同视觉状态的速度片段。
fn speed_span(transcript: &crate::transcript::Transcript) -> Option<Span<'static>> {
    transcript.token_speed_state().map(|state| match state {
        TokenSpeedState::Current(speed) => Span::styled(format!("≈{speed}"), theme::accent()),
        TokenSpeedState::Last(speed) => Span::styled(speed, theme::dim()),
    })
}

fn format_toast_line(msg: &str, is_err: bool, max_w: u16) -> Line<'static> {
    let prefix = if is_err { "✕ " } else { "✓ " };
    let style = if is_err {
        theme::error()
    } else {
        theme::good()
    };
    let text = format!("{prefix}{msg}");
    Line::styled(linebreak::clip(&text, max_w), style)
}

fn build_bottom_button_span(
    lang: crate::i18n::UiLang,
    hovered: bool,
    include_key: bool,
) -> (String, Style) {
    let transparent = theme::palette().surface == Color::Reset;
    let label = crate::i18n::ui_copy::jump_bottom_label(lang, transparent, include_key).to_string();
    let style = if hovered {
        theme::picked_bar()
    } else if transparent {
        theme::accent_bold().add_modifier(Modifier::UNDERLINED)
    } else {
        theme::accent_bold().bg(theme::palette().surface)
    };
    (label, style)
}

/// 绘制输入框上方的单行实时状态条（连接态、生成流光、Toast 反馈、后台/子代理状态与「回到底部」按钮）。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `area`: 状态行矩形区域
/// - `view`: 视图只读状态快照
/// - `scrolled_up`: 当前是否已向上滚动脱离底部跟随
///
/// 返回:
/// - 「回到底部」按钮的点击热区（未展示时为默认空 `Rect`）
pub(super) fn draw_pulse_line(
    frame: &mut Frame,
    mut area: Rect,
    view: &ViewState<'_>,
    scrolled_up: bool,
) -> Rect {
    let lang = view.tool_labels;
    if let Some(conn_label) = view.connection_label {
        let anim_frame = activity::frame_at(view.started_at.elapsed());
        if let Some((msg, true)) = view.toast {
            let max_toast_w = (area.width / 2).max(12).min(area.width);
            let toast_line = format_toast_line(msg, true, max_toast_w).right_aligned();
            let rw = u16::try_from(toast_line.width())
                .unwrap_or(0)
                .min(area.width);
            let left_w = area.width.saturating_sub(rw.saturating_add(1));
            if left_w > 0 {
                frame.render_widget(
                    Paragraph::new(activity::render_status_line_clipped(
                        conn_label,
                        "",
                        anim_frame,
                        Some(left_w),
                    )),
                    Rect::new(area.x, area.y, left_w, 1),
                );
            }
            if rw > 0 {
                frame.render_widget(
                    Paragraph::new(toast_line),
                    Rect::new(area.right().saturating_sub(rw), area.y, rw, 1),
                );
            }
        } else {
            frame.render_widget(
                Paragraph::new(activity::render_status_line_clipped(
                    conn_label,
                    "",
                    anim_frame,
                    Some(area.width),
                )),
                area,
            );
        }
        return Rect::default();
    }

    // 1. 【终端】【回到底部】在模式入口左侧分配独立热区，极窄窗口不绘制残缺的按钮
    let mut btn_hit = Rect::default();
    if scrolled_up {
        let (mut label, style) = build_bottom_button_span(
            lang,
            matches!(view.hover, HoverTarget::BottomButton),
            !view.busy && view.shell.is_none() && area.width >= 44,
        );
        if label.width() > usize::from(area.width) {
            label = crate::i18n::t(lang, "回到底部", "Bottom").into();
        }
        let width = label.width() as u16;
        if width <= area.width {
            btn_hit = Rect::new(area.right() - width, area.y, width, 1);
            frame.render_widget(Line::styled(label, style), btn_hit);
            area.width = area.width.saturating_sub(width + 1);
        }
    }
    if area.is_empty() {
        return btn_hit;
    }

    let active_agents = view
        .subagents
        .iter()
        .filter(|agent| {
            matches!(
                agent.phase,
                crate::subagent::Phase::Launching | crate::subagent::Phase::Running
            )
        })
        .count();

    if view.busy {
        let mut detail = view
            .transcript
            .turn_started
            .map(|s| activity::format_elapsed(s.elapsed()))
            .unwrap_or_default();
        if !view.background_tasks.is_empty() {
            if !detail.is_empty() {
                detail.push_str(" · ");
            }
            detail.push_str(&format!(
                "{} {}",
                view.tool_labels.background_short_label(),
                view.background_tasks.len()
            ));
        }
        if active_agents > 0 {
            if !detail.is_empty() {
                detail.push_str(" · ");
            }
            detail.push_str(&format!(
                "{} {active_agents}",
                view.tool_labels.subagent_label()
            ));
        }
        let anim_frame = activity::frame_at(view.started_at.elapsed());
        let label = activity::infer_work_status_styled(view.transcript, view.tool_labels);

        // 2. 【终端】【生成状态】临时提示替代测速和后台快捷键，不覆盖模式入口与回底按钮
        let right_line = if let Some((msg, is_err)) = view.toast {
            let max_toast_w = (area.width / 2).max(12).min(area.width);
            format_toast_line(msg, is_err, max_toast_w).right_aligned()
        } else {
            let background = if !scrolled_up && view.show_background_shortcut && area.width >= 56 {
                crate::i18n::t(lang, "Alt+B 转后台", "Alt+B Background")
            } else {
                ""
            };
            busy_hints(area.width, speed_span(view.transcript), background)
        };
        let right_w = right_line.width().min(usize::from(area.width)) as u16;

        let left_w = area.width.saturating_sub(right_w.saturating_add(1));
        if left_w > 0 {
            let status_line =
                activity::render_status_line_clipped(label, &detail, anim_frame, Some(left_w));
            frame.render_widget(
                Paragraph::new(status_line),
                Rect::new(area.x, area.y, left_w, 1),
            );
        }
        if right_w > 0 {
            frame.render_widget(
                Paragraph::new(right_line),
                Rect::new(area.right().saturating_sub(right_w), area.y, right_w, 1),
            );
        }
        return btn_hit;
    }

    let left_w = area.width;
    if left_w > 0 {
        let left_area = Rect::new(area.x, area.y, left_w, 1);
        if let Some((msg, is_err)) = view.toast {
            frame.render_widget(
                Paragraph::new(format_toast_line(msg, is_err, left_w)),
                left_area,
            );
        } else if !view.background_tasks.is_empty() {
            let line = render_background_badge_line(
                view.background_tasks,
                view.started_at.elapsed(),
                view.tool_labels,
                left_w,
            );
            frame.render_widget(Paragraph::new(line), left_area);
        } else if active_agents > 0 {
            let bg_cell = super::motion::background_indicator(super::motion::elapsed_ms(
                view.started_at.elapsed(),
            ));
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    bg_cell.padded_span(Style::default()),
                    Span::styled(
                        format!("{} {active_agents}", view.tool_labels.subagent_label()),
                        theme::accent(),
                    ),
                ])),
                left_area,
            );
        }
    }
    btn_hit
}

/// 构造空闲态状态行左侧的紧凑后台任务运行标记（采用 Ember 250ms 量化慢呼吸，如 `• 后台任务 1 · sleep 6 · 12s`）。
fn render_background_badge_line(
    tasks: &[BackgroundTask],
    app_elapsed: std::time::Duration,
    tool_labels: crate::ui::rows::ToolLabelStyle,
    max_w: u16,
) -> Line<'static> {
    let bg_cell = super::motion::background_indicator(super::motion::elapsed_ms(app_elapsed));
    let count = tasks.len();
    let head_text = format!("{} {count}", tool_labels.background_tasks_label());
    let head_w = 2 + head_text.width();
    let Some(first) = tasks.first() else {
        let rest_budget = max_w.saturating_sub(2);
        return Line::from(vec![
            bg_cell.padded_span(Style::default()),
            Span::styled(linebreak::clip(&head_text, rest_budget), theme::accent()),
        ]);
    };
    let elapsed = activity::format_elapsed(first.elapsed());
    let suffix = if count > 1 {
        format!(
            "{}{elapsed}",
            crate::i18n::t(tool_labels, " 等 · ", " etc. · ")
        )
    } else {
        format!(" · {elapsed}")
    };
    let suffix_w = suffix.width();
    let room = usize::from(max_w);

    if room > head_w + suffix_w + 6 {
        let summary_room = (room - head_w - suffix_w - 3) as u16;
        let summary = linebreak::clip(&first.label, summary_room);
        return Line::from(vec![
            bg_cell.padded_span(Style::default()),
            Span::styled(head_text, theme::accent()),
            Span::styled(" · ", theme::faint()),
            Span::styled(summary, theme::dim()),
            Span::styled(suffix, theme::faint()),
        ]);
    }
    let compact_rest = format!("{head_text} · {elapsed}");
    Line::from(vec![
        bg_cell.padded_span(Style::default()),
        Span::styled(
            linebreak::clip(&compact_rest, max_w.saturating_sub(2)),
            theme::accent(),
        ),
    ])
}

/// 绘制单列极简竖向滚动条（`┃` 滑块 + `│` 轨道）。
pub(super) fn draw_scrollbar(
    frame: &mut Frame,
    area: Rect,
    total: usize,
    visible: usize,
    scroll: usize,
) {
    draw_scrollbar_styled(frame, area, total, visible, scroll, false);
}

/// 绘制单列极简竖向滚动条，支持在鼠标悬停或拖拽时以主题强调色高亮滑块。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `area`: 滚动条所在单列矩形
/// - `total`: 文档总行数
/// - `visible`: 当前视口可见行数
/// - `scroll`: 当前垂直滚动偏移
/// - `highlighted`: 是否处于鼠标悬停或拖拽激活态
pub(super) fn draw_scrollbar_styled(
    frame: &mut Frame,
    area: Rect,
    total: usize,
    visible: usize,
    scroll: usize,
    highlighted: bool,
) {
    if let Some(bar) = super::scrollbar::Scrollbar::new(area, total, visible, scroll) {
        bar.draw(frame, highlighted, false);
    }
}
