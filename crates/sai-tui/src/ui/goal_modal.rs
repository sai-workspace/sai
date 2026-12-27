//! 【TUI】【`/goal` 模态弹窗渲染】绘制目标状态管理面板、新建/编辑双字段表单与暂停恢复确认弹窗。

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::goal::{GoalModalMode, GoalModalState, GoalViewState, format_goal_elapsed_seconds};
use crate::kernel::context_budget::format_context_tokens;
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
    busy: bool,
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
        GoalModalMode::ResumePrompt { .. } => 10,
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
        GoalModalMode::ResumePrompt { .. } => {
            t(lang, " 恢复已暂停目标？ ", " Resume Paused Goal? ")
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
                let elapsed = gv.live_time_used_seconds(Instant::now(), busy);
                let status_line = Line::from(vec![
                    Span::styled(t(lang, " 状态：", " Status: "), theme::dim()),
                    Span::styled(g.status.display_label().to_string(), theme::accent_bold()),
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
            }
            if y_cur < inner.bottom() {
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
        GoalModalMode::ResumePrompt {
            selected,
            objective,
        } => {
            let preview =
                linebreak::clip(&objective.replace('\n', " "), inner.width.saturating_sub(9));
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(t(lang, " 目标：", " Goal: "), theme::dim()),
                    Span::styled(preview, theme::text()),
                ])),
                Rect::new(inner.x, inner.y, inner.width, 1),
            );
            frame.render_widget(
                Paragraph::new(Line::styled(
                    "─".repeat(usize::from(inner.width)),
                    theme::faint(),
                )),
                Rect::new(inner.x, inner.y + 1, inner.width, 1),
            );
            let choices = [
                t(
                    lang,
                    "恢复目标 · 标记为 active 并在空闲时自动推进",
                    "Resume goal · mark active and auto-continue on idle",
                ),
                t(
                    lang,
                    "保持暂停 · 稍后手动执行 /goal resume",
                    "Keep paused · run /goal resume manually later",
                ),
            ];
            for (idx, label) in choices.iter().enumerate() {
                let row_y = inner.y + 2 + idx as u16;
                if row_y >= inner.bottom() {
                    break;
                }
                let row = Rect::new(inner.x, row_y, inner.width, 1);
                hits.items.push((row, idx));
                let line = render_select_row(label, inner.width, idx == *selected);
                frame.render_widget(Paragraph::new(line), row);
            }
        }
        GoalModalMode::EditForm {
            focused,
            objective,
            budget,
            error,
            ..
        } => {
            // 字段 0：目标正文
            let f0_hdr = Rect::new(inner.x, inner.y, inner.width, 1);
            let f0_val = Rect::new(inner.x, inner.y + 1, inner.width, 1);
            hits.items
                .push((Rect::new(inner.x, inner.y, inner.width, 2), 0));
            frame.render_widget(
                Paragraph::new(Line::styled(
                    if *focused == 0 {
                        t(
                            lang,
                            " ▸ 目标内容（必填，超长将自动落盘引用）",
                            " ▸ Objective (required; long text auto-saved to file)",
                        )
                    } else {
                        t(lang, "   目标内容", "   Objective")
                    },
                    if *focused == 0 {
                        theme::accent_bold()
                    } else {
                        theme::dim()
                    },
                )),
                f0_hdr,
            );
            let obj_single = objective.replace('\n', " ↵ ");
            let obj_shown = if obj_single.is_empty() {
                t(
                    lang,
                    "输入具体可验证的最终目标…",
                    "Enter a concrete, verifiable final goal…",
                )
                .to_string()
            } else {
                tail_clip(&obj_single, inner.width.saturating_sub(5))
            };
            let obj_style = if obj_single.is_empty() {
                theme::faint()
            } else {
                theme::text()
            };
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        if *focused == 0 { " ❯ " } else { "   " },
                        if *focused == 0 {
                            theme::accent()
                        } else {
                            theme::faint()
                        },
                    ),
                    Span::styled(obj_shown.clone(), obj_style),
                ])),
                f0_val,
            );
            if *focused == 0 {
                let text_w = if obj_single.is_empty() {
                    0
                } else {
                    obj_shown.width()
                };
                let cx = inner
                    .x
                    .saturating_add(3)
                    .saturating_add(u16::try_from(text_w).unwrap_or(0))
                    .min(inner.right().saturating_sub(1));
                cursor_pos = Some((cx, f0_val.y));
            }

            // 字段 1：可选 Token 预算
            let mut last_field_y = f0_val.y;
            let f1_y = inner.y + 3;
            if f1_y + 1 < inner.bottom() {
                let f1_hdr = Rect::new(inner.x, f1_y, inner.width, 1);
                let f1_val = Rect::new(inner.x, f1_y + 1, inner.width, 1);
                last_field_y = f1_val.y;
                hits.items
                    .push((Rect::new(inner.x, f1_y, inner.width, 2), 1));
                frame.render_widget(
                    Paragraph::new(Line::styled(
                        if *focused == 1 {
                            t(
                                lang,
                                " ▸ Token 预算（可选，如 500k / 2m，留空表示不限）",
                                " ▸ Token Budget (optional, e.g. 500k / 2m; empty = unlimited)",
                            )
                        } else {
                            t(lang, "   Token 预算（可选）", "   Token Budget (optional)")
                        },
                        if *focused == 1 {
                            theme::accent_bold()
                        } else {
                            theme::dim()
                        },
                    )),
                    f1_hdr,
                );
                let bud_shown = if budget.is_empty() {
                    t(lang, "不限（留空）", "Unlimited (leave empty)").to_string()
                } else {
                    tail_clip(budget, inner.width.saturating_sub(5))
                };
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            if *focused == 1 { " ❯ " } else { "   " },
                            if *focused == 1 {
                                theme::accent()
                            } else {
                                theme::faint()
                            },
                        ),
                        Span::styled(
                            bud_shown.clone(),
                            if budget.is_empty() {
                                theme::faint()
                            } else {
                                theme::text()
                            },
                        ),
                    ])),
                    f1_val,
                );
                if *focused == 1 {
                    let bw = if budget.is_empty() {
                        0
                    } else {
                        bud_shown.width()
                    };
                    let cx = inner
                        .x
                        .saturating_add(3)
                        .saturating_add(u16::try_from(bw).unwrap_or(0))
                        .min(inner.right().saturating_sub(1));
                    cursor_pos = Some((cx, f1_val.y));
                }
            }

            // 底部校验错误或引导提示（矮终端下确保不覆写最后一个输入字段）
            let status_y = inner.bottom().saturating_sub(1);
            if status_y > last_field_y {
                let (msg, style) = if let Some(err) = error {
                    (format!(" ✕ {err}"), theme::error())
                } else {
                    (
                        t(
                            lang,
                            " 提示：开启后将在每轮空闲自动推进，需逐项验证后才标记完成",
                            " Tip: auto-continues on idle until every requirement is verified",
                        )
                        .into(),
                        theme::faint(),
                    )
                };
                frame.render_widget(
                    Paragraph::new(Line::styled(
                        linebreak::clip(&msg, inner.width.saturating_sub(1)),
                        style,
                    )),
                    Rect::new(inner.x, status_y, inner.width, 1),
                );
            }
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
