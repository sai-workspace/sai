//! 【个人助手】【控制中心】可点击的标签、列表、详情与上下文操作。

use crossterm::event::KeyCode::{self, Char, Enter, Esc};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use sai_core::kernel::personal::NeedsYouKind;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::hits::{Action, PersonalHubHits};
use super::state::{PersonalHubState, PersonalPromptMode, PersonalTab};
use crate::{app::SidebarBotItem, linebreak, theme};

/// 【个人助手】【控制中心】在 frame 的 area 内绘制 state 与 live 运行状态，返回可见操作的坐标
pub(crate) fn draw(
    frame: &mut Frame,
    area: Rect,
    state: &PersonalHubState,
    live: &[SidebarBotItem],
) -> PersonalHubHits {
    let mut hits = PersonalHubHits {
        revision: state.revision,
        ..Default::default()
    };
    if area.height < 6 || area.width < 12 {
        frame.render_widget(Paragraph::new("请放大终端").style(theme::dim()), area);
        return hits;
    }
    // 1. 预留标签、操作和状态行，窄屏把列表置于详情上方
    let width = area.width - 2;
    let row = |y| Rect::new(area.x + 1, y, width, 1);
    let mut header = row(area.y);
    let compact = width < 61;
    for (idx, (tab, label, count)) in [
        (PersonalTab::Bots, "Bots", state.bots.len()),
        (PersonalTab::Inbox, "Needs You", state.inbox_items.len()),
        (PersonalTab::Schedule, "Up Next", state.up_next.len()),
    ]
    .into_iter()
    .enumerate()
    {
        let title = if width < 37 {
            ["Bot", "待办", "计划"][idx].to_string()
        } else if compact {
            label.to_string()
        } else {
            format!("{} {label} {count}", idx + 1)
        };
        let style = if state.active_tab == tab {
            theme::picked_bar().add_modifier(Modifier::UNDERLINED)
        } else {
            theme::dim()
        };
        button(
            frame,
            state,
            &mut hits,
            &mut header,
            title,
            Action::Key(Char(['1', '2', '3'][idx])),
            style,
        );
    }
    if header.width >= 16 {
        header.x = header.right() - 16;
        header.width = 16;
        button(
            frame,
            state,
            &mut hits,
            &mut header,
            "刷新 r".into(),
            Action::Key(Char('r')),
            theme::dim(),
        );
    }
    button(
        frame,
        state,
        &mut hits,
        &mut header,
        "关闭".into(),
        Action::Key(Esc),
        theme::dim(),
    );

    let body = Rect::new(area.x, area.y + 1, area.width, area.height - 3);
    let (list, detail) = if area.width >= 76 {
        let left = (area.width / 3).clamp(29, 48);
        (
            Rect::new(body.x, body.y, left, body.height),
            Rect::new(body.x + left, body.y, body.width - left, body.height),
        )
    } else {
        let top = (body.height / 3).clamp(2, 9);
        (
            Rect::new(body.x, body.y, body.width, top),
            Rect::new(body.x, body.y + top, body.width, body.height - top),
        )
    };
    hits.list = list;
    hits.detail = detail;
    draw_list(frame, list, state, live, &mut hits);
    super::detail::draw_detail(frame, detail, state, live, &mut hits);

    // 2. 编辑时仅保留提交和取消，避免透传给列表或原会话
    let mut actions = row(area.bottom() - 2);
    let mut status = row(area.bottom() - 1);
    if state.prompt != PersonalPromptMode::None {
        hits.targets.clear();
        let (label, buffer) = match &state.prompt {
            PersonalPromptMode::AnswerInbox { buffer, .. } => ("回复", buffer),
            PersonalPromptMode::CreateBotId { buffer } => ("Bot ID", buffer),
            _ => unreachable!(),
        };
        let prefix = format!("{label}  ");
        let mut used = prefix.width();
        let mut start = buffer.len();
        for (i, g) in buffer.grapheme_indices(true).rev() {
            if used + g.width() >= status.width as usize {
                break;
            }
            used += g.width();
            start = i;
        }
        frame.render_widget(
            Paragraph::new(format!("{prefix}{}", &buffer[start..])).style(theme::text()),
            status,
        );
        hits.cursor = Some((status.x + used as u16, status.y));
        button(
            frame,
            state,
            &mut hits,
            &mut actions,
            "确认".into(),
            Action::Key(Enter),
            theme::picked_bar(),
        );
        button(
            frame,
            state,
            &mut hits,
            &mut actions,
            "取消".into(),
            Action::Key(Esc),
            theme::dim(),
        );
        if let Some((msg, true)) = &state.status_message {
            frame.render_widget(
                Paragraph::new(linebreak::clip(msg, actions.width)).style(theme::error()),
                actions,
            );
        }
    } else {
        for (i, (label, key)) in actions_for(state).into_iter().enumerate() {
            let style = if i == 0 {
                theme::picked_bar()
            } else {
                theme::accent()
            };
            button(
                frame,
                state,
                &mut hits,
                &mut actions,
                label.into(),
                Action::Key(key),
                style,
            );
        }
        if let Some((msg, error)) = &state.status_message {
            frame.render_widget(
                Paragraph::new(linebreak::clip(msg, width)).style(if *error {
                    theme::error()
                } else {
                    theme::good()
                }),
                status,
            );
        } else {
            for (label, key) in [
                ("返回 Esc", Esc),
                ("切换 Tab", KeyCode::Tab),
                ("上一项", KeyCode::Up),
                ("下一项", KeyCode::Down),
                ("上页", KeyCode::PageUp),
                ("下页", KeyCode::PageDown),
                ("刷新 r", Char('r')),
            ] {
                button(
                    frame,
                    state,
                    &mut hits,
                    &mut status,
                    label.into(),
                    Action::Key(key),
                    theme::dim(),
                );
            }
        }
    }
    hits
}

/// 【个人助手】【操作栏】按 state 中选中项的真实类型返回按钮与快捷键
fn actions_for(state: &PersonalHubState) -> Vec<(&'static str, KeyCode)> {
    let chat = ("对话 c", Char('c'));
    match state.active_tab {
        PersonalTab::Bots => {
            let mut buttons = Vec::new();
            if let Some(bot) = state.bots.get(state.selected_bot) {
                buttons.extend([
                    chat,
                    (
                        if bot.config.enabled {
                            "停用"
                        } else {
                            "启用"
                        },
                        Char(' '),
                    ),
                    ("权限 m", Char('m')),
                ]);
            }
            buttons.push(("新建 n", Char('n')));
            buttons
        }
        PersonalTab::Inbox => {
            let Some(item) = state.inbox_items.get(state.selected_inbox) else {
                return vec![];
            };
            let mut buttons = match item.payload {
                NeedsYouKind::Question { .. } => vec![("回复 i", Char('i'))],
                NeedsYouKind::Approval { .. } | NeedsYouKind::EgressApproval { .. } => {
                    vec![("批准一次 a", Char('a')), ("拒绝 d", Char('d'))]
                }
                NeedsYouKind::Suggestion { .. } => vec![("采纳 a", Char('a'))],
                NeedsYouKind::GoalBlocked { .. } => Vec::new(),
            };
            buttons.extend([chat, ("忽略 x", Char('x'))]);
            buttons
        }
        PersonalTab::Schedule if !state.up_next.is_empty() => vec![chat],
        _ => vec![],
    }
}

/// 【个人助手】【绘制按钮】将 label 按 style 放入 frame 的剩余行 area，登记 action 至 hits，并应用 state 悬停色
fn button(
    frame: &mut Frame,
    state: &PersonalHubState,
    hits: &mut PersonalHubHits,
    area: &mut Rect,
    label: String,
    action: Action,
    style: Style,
) {
    let width = (label.width() + 2) as u16;
    if width > area.width {
        return;
    }
    let rect = Rect::new(area.x, area.y, width, 1);
    let style = if state.hover == Some(action) {
        theme::picked_bar().add_modifier(Modifier::UNDERLINED)
    } else {
        style
    };
    let shown = if matches!(action, Action::Key(Char('1' | '2' | '3'))) {
        format!(" {label} ")
    } else {
        format!("[{label}]")
    };
    frame.render_widget(Paragraph::new(shown).style(style), rect);
    hits.targets.push((rect, action));
    let step = (width + 1).min(area.width);
    area.x += step;
    area.width -= step;
}

/// 【个人助手】【列表】按 state 当前选择绘制可见行与 live 在线信息，在 frame 的 area 内登记 hits
fn draw_list(
    frame: &mut Frame,
    area: Rect,
    state: &PersonalHubState,
    live: &[SidebarBotItem],
    hits: &mut PersonalHubHits,
) {
    let (selected, len, empty) = match state.active_tab {
        PersonalTab::Bots => (state.selected_bot, state.bots.len(), "按 n 创建第一个 Bot"),
        PersonalTab::Inbox => (
            state.selected_inbox,
            state.inbox_items.len(),
            "没有待处理请求",
        ),
        PersonalTab::Schedule => (state.selected_schedule, state.up_next.len(), "暂无计划"),
    };
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(theme::faint())
        .title(Line::styled(
            format!(" {} / {len} ", (selected + 1).min(len)),
            theme::dim(),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if len == 0 {
        frame.render_widget(
            Paragraph::new(format!(" {empty}")).style(theme::dim()),
            inner,
        );
        return;
    }
    let height = inner.height as usize;
    let step = if height >= 8 { 2 } else { 1 };
    let size = height / step;
    let first = selected
        .saturating_sub(size / 2)
        .min(len.saturating_sub(size));
    for i in first..(first + size).min(len) {
        let (title, sub) = match state.active_tab {
            PersonalTab::Bots => {
                let cfg = &state.bots[i].config;
                let online = live
                    .iter()
                    .find(|b| b.bot_id == cfg.id)
                    .is_some_and(|b| b.online);
                let status = if online {
                    "在线"
                } else if cfg.enabled {
                    "已启用"
                } else {
                    "已停用"
                };
                (
                    cfg.name.clone(),
                    format!(
                        "{status} · {}",
                        cfg.model.as_deref().unwrap_or(&cfg.backend)
                    ),
                )
            }
            PersonalTab::Inbox => {
                let item = &state.inbox_items[i];
                (
                    item.title.clone(),
                    format!(
                        "{} · {}",
                        item.bot_name,
                        item.created_at
                            .with_timezone(&chrono::Local)
                            .format("%H:%M")
                    ),
                )
            }
            PersonalTab::Schedule => {
                let task = &state.up_next[i];
                (
                    task.title.clone(),
                    format!(
                        "{} · {}",
                        task.bot_name,
                        task.next_fire_at
                            .with_timezone(&chrono::Local)
                            .format("%m-%d %H:%M")
                    ),
                )
            }
        };
        let rect = Rect::new(
            inner.x,
            inner.y + ((i - first) * step) as u16,
            inner.width,
            step as u16,
        );
        let action = Action::Select(i);
        let bg = theme::palette().row_focus_bg;
        let style = if i == selected {
            theme::accent_bold().bg(bg)
        } else if state.hover == Some(action) {
            theme::text().bg(bg)
        } else {
            theme::text()
        };
        let prefix = if i == selected { "› " } else { "  " };
        let line = |text: &str| linebreak::clip(text, inner.width.saturating_sub(3));
        let lines = vec![
            Line::styled(format!("{prefix}{}", line(&title)), style),
            Line::styled(format!("  {}", line(&sub)), theme::dim()),
        ];
        frame.render_widget(Paragraph::new(lines).style(style), rect);
        hits.targets.push((rect, action));
    }
}
