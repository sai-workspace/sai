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

/// 【终端】【停止提示】在 width 内将估算速度 speed 放在 esc 左侧，优先保留后台快捷键 background 和回底按钮 bottom，返回右对齐行及宽度。
fn stop_line(
    width: u16,
    speed: Option<Span<'static>>,
    background: &'static str,
    esc: &'static str,
    bottom: Option<Span<'static>>,
) -> (Line<'static>, u16) {
    let mut spans = Vec::new();
    let reserved = background.width() + esc.width() + bottom.as_ref().map_or(0, Span::width);
    if !background.is_empty() {
        spans.push(Span::styled(background, theme::faint()));
    }
    if let Some(rate) = speed
        && rate.width() + reserved + 16 <= usize::from(width)
    {
        spans.push(rate);
        if !esc.is_empty() || bottom.is_some() {
            spans.push(Span::styled(" · ", theme::faint()));
        }
    }
    spans.push(Span::styled(esc, theme::faint()));
    spans.extend(bottom);
    let line = Line::from(spans).right_aligned();
    let used = line.width().min(usize::from(width)) as u16;
    (line, used)
}

/// 【终端】【速度布局】验证宽屏展示速度，窄屏优先保留停止与回底入口，无参数和返回值。
#[test]
fn speed_fits_before_stop_without_moving_bottom_button() {
    let build = |width| {
        stop_line(
            width,
            Some(Span::styled("≈23.4 tok/s", theme::accent())),
            "",
            "Esc Stop · ",
            Some(Span::raw("Bottom")),
        )
    };
    let (wide, used) = build(80);
    assert_eq!(wide.to_string(), "≈23.4 tok/s · Esc Stop · Bottom");
    assert_eq!(wide.width(), usize::from(used));
    assert_eq!(build(32).0.to_string(), "Esc Stop · Bottom");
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
    area: Rect,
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

        let btn_hovered = matches!(view.hover, HoverTarget::BottomButton);
        let (right_line, right_w, btn_hit) = if scrolled_up {
            let (btn, btn_style) = build_bottom_button_span(lang, btn_hovered, false);
            let btn_w = u16::try_from(btn.width()).unwrap_or(0).min(area.width);
            let hit = Rect::new(area.right().saturating_sub(btn_w), area.y, btn_w, 1);
            // 生成+上滚期间若触发 Toast，优先并排展示在按钮左侧；窄屏下优先保证按钮完整与热区对齐
            if let Some((msg, is_err)) = view.toast {
                let toast_avail = area.width.saturating_sub(btn_w.saturating_add(3));
                if toast_avail >= 8 {
                    let prefix = if is_err { "✕ " } else { "✓ " };
                    let style = if is_err {
                        theme::error()
                    } else {
                        theme::good()
                    };
                    let budget = (area.width / 2)
                        .saturating_sub(btn_w + 3)
                        .min(toast_avail)
                        .max(8);
                    let clipped = linebreak::clip(&format!("{prefix}{msg}"), budget);
                    let rw = u16::try_from(clipped.width() + 3 + btn.width())
                        .unwrap_or(0)
                        .min(area.width);
                    let line = Line::from(vec![
                        Span::styled(clipped, style),
                        Span::styled(" · ", theme::faint()),
                        Span::styled(btn, btn_style),
                    ])
                    .right_aligned();
                    (line, rw, hit)
                } else {
                    (Line::styled(btn, btn_style).right_aligned(), btn_w, hit)
                }
            } else {
                let esc = if view.shell.is_some() {
                    ""
                } else {
                    crate::i18n::t(lang, "Esc 中断 · ", "Esc Stop · ")
                };
                let combined_w = u16::try_from(esc.width() + btn.width()).unwrap_or(u16::MAX);
                if combined_w <= area.width {
                    let (line, rw) = stop_line(
                        area.width,
                        speed_span(view.transcript),
                        "",
                        esc,
                        Some(Span::styled(btn, btn_style)),
                    );
                    (line, rw, hit)
                } else {
                    (Line::styled(btn, btn_style).right_aligned(), btn_w, hit)
                }
            }
        } else if let Some((msg, is_err)) = view.toast {
            let max_toast_w = (area.width / 2).max(12).min(area.width);
            let line = format_toast_line(msg, is_err, max_toast_w).right_aligned();
            let rw = u16::try_from(line.width()).unwrap_or(0).min(area.width);
            (line, rw, Rect::default())
        } else {
            let background = if view.show_background_shortcut && area.width >= 56 {
                crate::i18n::t(lang, "Alt+B 转后台 · ", "Alt+B Background · ")
            } else {
                ""
            };
            let esc = if view.shell.is_some() {
                ""
            } else {
                crate::i18n::t(lang, "Esc 中断", "Esc Stop")
            };
            let (line, rw) = stop_line(
                area.width,
                speed_span(view.transcript),
                background,
                esc,
                None,
            );
            (line, rw, Rect::default())
        };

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

    let mut btn_hit = Rect::default();
    let mut right_reserved = 0u16;
    if scrolled_up {
        let (label, style) = build_bottom_button_span(
            lang,
            matches!(view.hover, HoverTarget::BottomButton),
            view.shell.is_none() && area.width >= 44,
        );
        let btn_w = u16::try_from(label.width()).unwrap_or(0).min(area.width);
        let hint = Line::styled(label, style).right_aligned();
        frame.render_widget(Paragraph::new(hint), area);
        btn_hit = Rect::new(area.right().saturating_sub(btn_w), area.y, btn_w, 1);
        right_reserved = btn_w.saturating_add(1);
    }

    let left_w = area.width.saturating_sub(right_reserved);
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
    draw_scrollbar_inner(frame, area, total, visible, scroll, false, false);
}

/// 【终端界面】【失焦滚动条】在失焦态绘制降暗的极简竖向滚动条。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `area`: 滚动条所在单列矩形
/// - `total`: 文档总行数
/// - `visible`: 当前视口可见行数
/// - `scroll`: 当前垂直滚动偏移
pub(super) fn draw_scrollbar_muted(
    frame: &mut Frame,
    area: Rect,
    total: usize,
    visible: usize,
    scroll: usize,
) {
    draw_scrollbar_inner(frame, area, total, visible, scroll, false, true);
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
    draw_scrollbar_inner(frame, area, total, visible, scroll, highlighted, false);
}

fn draw_scrollbar_inner(
    frame: &mut Frame,
    area: Rect,
    total: usize,
    visible: usize,
    scroll: usize,
    highlighted: bool,
    muted: bool,
) {
    let h = usize::from(area.height);
    if h == 0 || total <= visible {
        return;
    }
    let thumb_h = ((visible * h) / total).clamp(1, h);
    let max_scroll = total - visible;
    let thumb_top = (scroll * (h - thumb_h))
        .checked_div(max_scroll)
        .unwrap_or(0);
    let (thumb_style, track_style) = if muted {
        let dimmed = theme::faint().add_modifier(Modifier::DIM);
        (dimmed, dimmed)
    } else if highlighted {
        (theme::accent_bold(), theme::faint())
    } else {
        (theme::dim(), theme::faint())
    };
    let lines: Vec<Line<'static>> = (0..h)
        .map(|row| {
            if row >= thumb_top && row < thumb_top + thumb_h {
                Line::styled("┃", thumb_style)
            } else {
                Line::styled("│", track_style)
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}
