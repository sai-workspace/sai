//! 【终端】【目标面板】展示状态、用量、轮次与目标操作，按可用高度调整表单布局。

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::goal::{GoalModalMode, GoalModalState, GoalViewState, format_goal_elapsed_seconds};
use crate::kernel::context_budget::format_context_tokens;
use crate::kernel::goal::display;
use crate::linebreak;
use crate::theme;

use super::HoverTarget;
use super::overlay_hits::{GoalModalHits, OverlayFooterAction, build_right_hint_line};

/// 渲染 `/goal` 模态浮层，返回精准鼠标热区与可选硬件光标位置。
pub fn draw(
    frame: &mut Frame,
    area: Rect,
    modal: &GoalModalState,
    current_goal: Option<&GoalViewState>,
    started: Option<Instant>,
    hover: &HoverTarget,
    lang: crate::i18n::UiLang,
) -> (GoalModalHits, Option<(u16, u16)>) {
    use crate::i18n::{is_en, t};
    let max_w = area.width.max(1);
    let max_h = area.height.max(1);
    let w = area
        .width
        .saturating_sub(4)
        .clamp(40.min(max_w), 78.min(max_w));
    let desired_h: u16 = match &modal.mode {
        GoalModalMode::Manage { actions, .. } => (actions.len() as u16 + 10).clamp(11, 18),
        GoalModalMode::EditForm { .. } => 12,
        GoalModalMode::ResumePrompt { .. } | GoalModalMode::Replace { .. } => 8,
    };
    let h = desired_h
        .min(area.height.saturating_sub(2).max(1))
        .max(8.min(max_h))
        .min(max_h);

    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let popup = Rect::new(x, y, w, h);

    let mut hits = GoalModalHits {
        popup,
        ..GoalModalHits::default()
    };

    let p = theme::palette();
    frame.render_widget(super::ClearOverlay, popup);

    let title = match &modal.mode {
        GoalModalMode::Manage { .. } => t(lang, " 长程目标 (/goal) ", " Autonomous Goal (/goal) "),
        GoalModalMode::EditForm { is_new: true, .. } => {
            t(lang, " 新建长程目标 (/goal) ", " New Goal (/goal) ")
        }
        GoalModalMode::EditForm { is_new: false, .. } => t(
            lang,
            " 编辑长程目标 (/goal edit) ",
            " Edit Goal (/goal edit) ",
        ),
        GoalModalMode::ResumePrompt { .. } => t(lang, " 恢复目标？ ", " Resume goal? "),
        GoalModalMode::Replace { .. } => {
            t(lang, " 替换未完成的目标？ ", " Replace unfinished goal? ")
        }
    };
    let bottom_y = popup.bottom().saturating_sub(1);
    let (hint_line, footer_actions) = match &modal.mode {
        GoalModalMode::EditForm { .. } => build_right_hint_line(
            popup,
            bottom_y,
            &[
                (t(lang, "Tab 切换字段 · ", "Tab Switch Field · "), None),
                (
                    t(lang, "Enter 提交", "Enter Submit"),
                    Some(OverlayFooterAction::Confirm),
                ),
                (" · ", None),
                (
                    t(lang, "Esc 取消", "Esc Cancel"),
                    Some(OverlayFooterAction::Close),
                ),
            ],
            hover,
        ),
        _ => build_right_hint_line(
            popup,
            bottom_y,
            &[
                (t(lang, "↑↓/点击 选择 · ", "↑↓/Click Select · "), None),
                (
                    t(lang, "Enter 确认", "Enter Confirm"),
                    Some(OverlayFooterAction::Confirm),
                ),
                (" · ", None),
                (
                    t(lang, "Esc 关闭", "Esc Close"),
                    Some(OverlayFooterAction::Close),
                ),
            ],
            hover,
        ),
    };
    hits.footer_actions = footer_actions;

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(Line::styled(title, theme::accent_bold()))
        .title_bottom(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.height < 4 || inner.width < 12 {
        return (hits, None);
    }

    let mut cursor_pos = None;
    match &modal.mode {
        GoalModalMode::Manage { selected, actions } => {
            let mut y_cur = inner.y;
            if let Some(gv) = current_goal {
                let g = &gv.goal;
                let elapsed = gv.live_time_used_seconds(Instant::now(), started);
                let status_line = Line::from(vec![
                    Span::styled(t(lang, " 状态：", " Status: "), theme::dim()),
                    Span::styled(display::status_label(g, is_en(lang)), theme::accent_bold()),
                    Span::styled(t(lang, "  ·  已耗时：", "  ·  Elapsed: "), theme::dim()),
                    Span::styled(format_goal_elapsed_seconds(elapsed), theme::text()),
                ]);
                frame.render_widget(
                    Paragraph::new(status_line),
                    Rect::new(inner.x, y_cur, inner.width, 1),
                );
                y_cur += 1;

                let budget_text = match g.token_budget {
                    Some(b) => {
                        let used = format_context_tokens(g.tokens_used);
                        let cap = format_context_tokens(b);
                        let rem = format_context_tokens(b.saturating_sub(g.tokens_used));
                        if is_en(lang) {
                            format!("{used} / {cap} ({rem} left)")
                        } else {
                            format!("{used} / {cap}（剩余 {rem}）")
                        }
                    }
                    None => {
                        let used = format_context_tokens(g.tokens_used);
                        if is_en(lang) {
                            format!("{used} (unlimited)")
                        } else {
                            format!("{used}（无上限）")
                        }
                    }
                };
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(t(lang, " 用量：", " Usage: "), theme::dim()),
                        Span::styled(budget_text, theme::text()),
                    ])),
                    Rect::new(inner.x, y_cur, inner.width, 1),
                );
                y_cur += 1;

                let obj_preview = linebreak::clip(
                    &g.objective.replace('\n', " "),
                    inner.width.saturating_sub(11),
                );
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(t(lang, " 目标：", " Goal: "), theme::dim()),
                        Span::styled(obj_preview, theme::text()),
                    ])),
                    Rect::new(inner.x, y_cur, inner.width, 1),
                );
                y_cur += 1;
                if inner.height >= 7 {
                    let c = g.continuation;
                    let rounds = match c.max_turns {
                        Some(max) => format!(
                            "{} / {max} · {} {}",
                            c.run_turns,
                            t(lang, "累计", "total"),
                            c.round
                        ),
                        None => format!("{} · {}", c.round, t(lang, "不限轮次", "unlimited")),
                    };
                    let line = format!("{}{}", t(lang, " 自动轮次：", " Auto turns: "), rounds);
                    frame.render_widget(
                        Paragraph::new(Line::styled(line, theme::text())),
                        Rect::new(inner.x, y_cur, inner.width, 1),
                    );
                    y_cur += 1;
                    let mut hint = display::hint(g, is_en(lang)).to_owned();
                    if let Some(reason) = &g.wake_reason {
                        hint = crate::sanitize::sanitize_inline(reason);
                    }
                    frame.render_widget(
                        Paragraph::new(Line::styled(format!(" {hint}"), theme::dim())),
                        Rect::new(inner.x, y_cur, inner.width, 1),
                    );
                    y_cur += 1;
                }
            }
            if y_cur + 1 < inner.bottom() {
                frame.render_widget(
                    Paragraph::new(Line::styled(
                        "─".repeat(usize::from(inner.width)),
                        theme::faint(),
                    )),
                    Rect::new(inner.x, y_cur, inner.width, 1),
                );
                y_cur += 1;
            }
            let avail_rows = usize::from(inner.bottom().saturating_sub(y_cur));
            let sel_idx = (*selected).min(actions.len().saturating_sub(1));
            let start = if avail_rows > 0 && sel_idx >= avail_rows {
                sel_idx + 1 - avail_rows
            } else {
                0
            };
            for (idx, act) in actions.iter().enumerate().skip(start).take(avail_rows) {
                let row = Rect::new(inner.x, y_cur, inner.width, 1);
                hits.items.push((row, idx));
                let is_sel = idx == *selected;
                let line = render_select_row(act.label_styled(lang), inner.width, is_sel);
                frame.render_widget(Paragraph::new(line), row);
                y_cur += 1;
            }
        }
        GoalModalMode::ResumePrompt { selected } | GoalModalMode::Replace { selected, .. } => {
            let replace = matches!(modal.mode, GoalModalMode::Replace { .. });
            let goal = current_goal.map(|gv| &gv.goal);
            let old = goal.map_or("", |g| g.objective.as_str());
            let prompt = match &modal.mode {
                GoalModalMode::Replace { draft, .. } => {
                    format!("{}{}", t(lang, "新目标：", "New: "), draft.objective)
                }
                _ => goal
                    .map(|g| {
                        format!(
                            "{} · {}",
                            display::status_label(g, is_en(lang)),
                            display::hint(g, is_en(lang))
                        )
                    })
                    .unwrap_or_default(),
            };
            let choices = if replace {
                [
                    t(lang, "替换并重新计量", "Replace and reset usage"),
                    t(lang, "保留原目标", "Keep current goal"),
                ]
            } else {
                [
                    t(lang, "恢复目标", "Resume goal"),
                    t(lang, "暂不恢复", "Not now"),
                ]
            };
            for (idx, label) in [old, &prompt].iter().enumerate() {
                let row = Rect::new(inner.x, inner.y + idx as u16, inner.width, 1);
                let value = linebreak::clip(&crate::sanitize::sanitize_inline(label), inner.width);
                frame.render_widget(
                    Paragraph::new(Line::styled(
                        value,
                        if idx == 0 {
                            theme::text()
                        } else {
                            theme::dim()
                        },
                    )),
                    row,
                );
            }
            for (idx, label) in choices.iter().enumerate() {
                let row = Rect::new(inner.x, inner.y + 2 + idx as u16, inner.width, 1);
                hits.items.push((row, idx));
                frame.render_widget(
                    Paragraph::new(render_select_row(label, inner.width, idx == *selected)),
                    row,
                );
            }
        }
        GoalModalMode::EditForm {
            focused,
            fields,
            error,
            ..
        } => {
            // 1. 【终端】【紧凑表单】矮终端折叠为单行字段，始终保留三个可点击区域与错误行
            let labels = [
                t(lang, "目标内容", "Objective"),
                t(lang, "Token 预算", "Token budget"),
                t(lang, "连续轮次上限", "Automatic turns"),
            ];
            let prompts = [
                t(lang, "输入具体验收条件", "Enter a verifiable objective"),
                t(
                    lang,
                    "不限 · 例如 500k 或 2m",
                    "Unlimited · e.g. 500k or 2m",
                ),
                t(lang, "不限 · 仅计算自动回合", "Unlimited · auto turns only"),
            ];
            let step = if inner.height >= 7 { 2 } else { 1 };
            for (i, field) in fields.iter().enumerate() {
                let y = inner.y + step * i as u16;
                hits.items
                    .push((Rect::new(inner.x, y, inner.width, step), i));
                let style = if *focused == i {
                    theme::accent_bold()
                } else {
                    theme::dim()
                };
                let prefix = if step == 2 {
                    frame.render_widget(
                        Paragraph::new(Line::styled(labels[i], style)),
                        Rect::new(inner.x, y, inner.width, 1),
                    );
                    "  ".to_owned()
                } else {
                    format!("{} ", linebreak::clip(labels[i], inner.width / 2))
                };
                let space = inner.width.saturating_sub(prefix.width() as u16 + 1);
                let value = if field.is_empty() {
                    linebreak::clip(prompts[i], space)
                } else {
                    tail_clip(
                        &crate::sanitize::sanitize_inline(&field.replace('\n', " / ")),
                        space,
                    )
                };
                let row = Rect::new(inner.x, y + step - 1, inner.width, 1);
                if *focused == i {
                    let w = if field.is_empty() { 0 } else { value.width() };
                    cursor_pos = Some((
                        (inner.x + (prefix.width() + w) as u16).min(inner.right() - 1),
                        row.y,
                    ));
                }
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(prefix, style),
                        Span::styled(
                            value,
                            if field.is_empty() {
                                theme::faint()
                            } else {
                                theme::text()
                            },
                        ),
                    ])),
                    row,
                );
            }
            // 2. 【终端】【操作提示】编辑不改变暂停状态，避免暗示保存即恢复
            let msg = error.as_deref().unwrap_or_else(|| {
                t(
                    lang,
                    "留空不设上限 · 暂停或受阻的目标需单独恢复",
                    "Blank means unlimited · resume paused goals separately",
                )
            });
            let style = if error.is_some() {
                theme::error()
            } else {
                theme::dim()
            };
            frame.render_widget(
                Paragraph::new(Line::styled(linebreak::clip(msg, inner.width), style)),
                Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
            );
        }
    }

    (hits, cursor_pos)
}

fn render_select_row(label: &str, width: u16, selected: bool) -> Line<'static> {
    let p = theme::palette();
    let marker = if selected { " ▸ " } else { "   " };
    let clipped = linebreak::clip(label, width.saturating_sub(4));
    let pad = " ".repeat(usize::from(width).saturating_sub(marker.width() + clipped.width()));
    if selected {
        let bg = p.row_focus_bg;
        let transparent = bg == ratatui::style::Color::Reset;
        let mut text_style = Style::new().fg(p.text).bg(bg).add_modifier(Modifier::BOLD);
        if transparent {
            text_style = text_style.add_modifier(Modifier::UNDERLINED);
        }
        Line::from(vec![
            Span::styled(
                marker,
                Style::new()
                    .fg(p.accent)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("{clipped}{pad}"), text_style),
        ])
    } else {
        Line::from(vec![
            Span::styled(marker, theme::faint()),
            Span::styled(format!("{clipped}{pad}"), theme::dim()),
        ])
    }
}

fn tail_clip(text: &str, max_w: u16) -> String {
    let limit = usize::from(max_w);
    if text.width() <= limit || limit <= 2 {
        return text.to_string();
    }
    let mut kept = Vec::new();
    let mut used = 1usize; // leading '…'
    for ch in text.chars().rev() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > limit {
            break;
        }
        kept.push(ch);
        used += w;
    }
    kept.reverse();
    let mut out = String::from("…");
    out.extend(kept);
    out
}
