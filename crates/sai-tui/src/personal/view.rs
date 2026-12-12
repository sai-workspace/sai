//! 【Personal Agent】【TUI 全屏控制中心视图渲染】采用简洁紧凑的左右双栏布局渲染
//! `Bots`、`Needs You` 与 `Up Next` 三标签视图，零 Emoji，兼容任意终端主题配色。

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use sai_core::kernel::personal::{format_needs_you_card, short_inbox_id};

use crate::theme;

use super::state::{PersonalHubState, PersonalPromptMode, PersonalTab};

/// 绘制 Personal Agent 全屏控制中心。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `area`: 可用整屏区域
/// - `state`: 控制中心只读快照
pub fn draw(frame: &mut Frame, area: Rect, state: &PersonalHubState) {
    let p = theme::palette();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(6),
            Constraint::Length(2),
        ])
        .split(area);

    // 1. 顶部标签栏：展示 Bots / Needs You (带待处理角标) / Up Next
    draw_header(frame, chunks[0], state);

    // 2. 主体左右双栏：左侧列表，右侧详情
    let body = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
        .split(chunks[1]);
    draw_list_pane(frame, body[0], state);
    draw_detail_pane(frame, body[1], state);

    // 3. 底部快捷键提示条或内联输入框
    let footer_line = match &state.prompt {
        PersonalPromptMode::CreateBotId { buffer } => Line::from(vec![
            Span::styled(
                " 新建 Bot ID: ",
                Style::new().fg(p.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(buffer.clone(), Style::new().fg(p.text)),
            Span::styled("  (Enter 确认 · Esc 取消)", Style::new().fg(p.dim)),
        ]),
        PersonalPromptMode::AnswerInbox { buffer, .. } => Line::from(vec![
            Span::styled(
                " 回复内容: ",
                Style::new().fg(p.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(buffer.clone(), Style::new().fg(p.text)),
            Span::styled("  (Enter 提交 · Esc 取消)", Style::new().fg(p.dim)),
        ]),
        PersonalPromptMode::None => {
            if let Some((msg, is_err)) = &state.status_message {
                let color = if *is_err { p.error } else { p.good };
                Line::from(Span::styled(format!(" {msg}"), Style::new().fg(color)))
            } else {
                let hints = match state.active_tab {
                    PersonalTab::Bots => {
                        " Ctrl+C 退出 · q 返回 · Enter/c 对话 · Space 启停 · n 新建 · m 权限 · u 回滚记忆 · Tab 切页"
                    }
                    PersonalTab::Inbox => {
                        " Tab 切页 · ↑↓ 选择 · a 批准/采纳 · d 拒绝 · i 文本回复 · x 忽略 · r 刷新 · q 退出"
                    }
                    PersonalTab::Schedule => {
                        " Tab 切页 · ↑↓ 选择 · PgUp/PgDn 滚动详情 · r 刷新 · q 退出"
                    }
                };
                Line::from(Span::styled(hints, Style::new().fg(p.dim)))
            }
        }
    };
    frame.render_widget(Paragraph::new(footer_line), chunks[2]);
}

fn draw_header(frame: &mut Frame, area: Rect, state: &PersonalHubState) {
    let p = theme::palette();
    let tabs = [
        (PersonalTab::Bots, format!(" 1. Bots ({}) ", state.bots.len())),
        (
            PersonalTab::Inbox,
            format!(" 2. Needs You ({}) ", state.inbox_items.len()),
        ),
        (
            PersonalTab::Schedule,
            format!(" 3. Up Next ({}) ", state.up_next.len()),
        ),
    ];
    let mut spans = vec![Span::styled(
        " Personal Agent ",
        Style::new().fg(p.accent).add_modifier(Modifier::BOLD),
    )];
    for (tab, label) in tabs {
        spans.push(Span::raw(" "));
        let style = if tab == state.active_tab {
            Style::new()
                .fg(p.on_accent)
                .bg(p.accent)
                .add_modifier(Modifier::BOLD)
        } else if tab == PersonalTab::Inbox && !state.inbox_items.is_empty() {
            Style::new().fg(p.warn).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(p.dim)
        };
        spans.push(Span::styled(label, style));
    }
    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::new().fg(p.faint));
    frame.render_widget(Paragraph::new(Line::from(spans)).block(block), area);
}

fn draw_list_pane(frame: &mut Frame, area: Rect, state: &PersonalHubState) {
    let p = theme::palette();
    let title = match state.active_tab {
        PersonalTab::Bots => " Bots ",
        PersonalTab::Inbox => " Needs You ",
        PersonalTab::Schedule => " Up Next ",
    };
    let mut lines: Vec<Line<'_>> = Vec::new();
    match state.active_tab {
        PersonalTab::Bots => {
            if state.bots.is_empty() {
                lines.push(Line::from(Span::styled(
                    " 暂无 Bot，按 n 新建或使用 `sai bot import` 导入。",
                    Style::new().fg(p.dim),
                )));
            }
            for (i, bot) in state.bots.iter().enumerate() {
                let marker = if bot.config.enabled { "[ON] " } else { "[OFF]" };
                let style = row_style(i == state.selected_bot);
                lines.push(Line::from(Span::styled(
                    format!(" {marker} {} ({})", bot.config.name, bot.config.id),
                    style,
                )));
            }
        }
        PersonalTab::Inbox => {
            if state.inbox_items.is_empty() {
                lines.push(Line::from(Span::styled(
                    " 收件箱已清空，无待人工处理条目。",
                    Style::new().fg(p.dim),
                )));
            }
            for (i, item) in state.inbox_items.iter().enumerate() {
                let style = row_style(i == state.selected_inbox);
                lines.push(Line::from(Span::styled(
                    format!(
                        " #{} [{}] {}",
                        short_inbox_id(&item.id),
                        item.bot_name,
                        item.title
                    ),
                    style,
                )));
            }
        }
        PersonalTab::Schedule => {
            if state.up_next.is_empty() {
                lines.push(Line::from(Span::styled(
                    " 暂无待触发自动化或巡检任务。",
                    Style::new().fg(p.dim),
                )));
            }
            for (i, item) in state.up_next.iter().enumerate() {
                let due = if item.catch_up_due { " [补跑]" } else { "" };
                let style = row_style(i == state.selected_schedule);
                lines.push(Line::from(Span::styled(
                    format!(
                        " {} · {} @ {}{}",
                        item.bot_name,
                        item.title,
                        item.next_fire_at.format("%m-%d %H:%M"),
                        due
                    ),
                    style,
                )));
            }
        }
    }
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::new().fg(p.faint));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_detail_pane(frame: &mut Frame, area: Rect, state: &PersonalHubState) {
    let p = theme::palette();
    let text = match state.active_tab {
        PersonalTab::Bots => match state.bots.get(state.selected_bot) {
            Some(bot) => {
                let backups = state
                    .scheduler
                    .bots
                    .list_memory_backups(&bot.config.id)
                    .map(|v| v.len())
                    .unwrap_or(0);
                format!(
                    "ID: {}\n名称: {}\n状态: {} | 权限模式: {:?}\n目录: {}\nLook around: {} (每 {} 小时, 硬只读)\nMemory upkeep: {} (每日 {:02}:00 UTC, 无工具可回滚, 备份 {} 份)\nEgress 域名白名单: {} 项\n自动化任务: {} 项\n\n--- SOUL.md ---\n{}\n\n--- MEMORY.md ---\n{}",
                    bot.config.id,
                    bot.config.name,
                    if bot.config.enabled { "启用" } else { "停用" },
                    bot.config.permission_mode,
                    bot.dir.display(),
                    if bot.config.look_around.enabled { "启用" } else { "停用" },
                    bot.config.look_around.interval_hours,
                    if bot.config.memory_upkeep.enabled { "启用" } else { "停用" },
                    bot.config.memory_upkeep.hour_utc,
                    backups,
                    bot.config.egress.allow_domains.len(),
                    bot.config.automations.len(),
                    if bot.soul.trim().is_empty() { "(空)" } else { bot.soul.trim() },
                    if bot.memory.trim().is_empty() { "(空)" } else { bot.memory.trim() },
                )
            }
            None => "未选中 Bot。".into(),
        },
        PersonalTab::Inbox => match state.inbox_items.get(state.selected_inbox) {
            Some(item) => format!(
                "{}\n\n完整 ID: {}\nBot ID: {}\n创建时间: {}",
                format_needs_you_card(item),
                item.id,
                item.bot_id,
                item.created_at.format("%Y-%m-%d %H:%M:%S UTC"),
            ),
            None => "当前无选中的 Needs You 条目。".into(),
        },
        PersonalTab::Schedule => match state.up_next.get(state.selected_schedule) {
            Some(item) => format!(
                "Bot: {} ({})\n任务: {} ({})\n类型: {:?}\n下一次触发: {}\n唤醒补跑状态: {}",
                item.bot_name,
                item.bot_id,
                item.title,
                item.automation_id,
                item.kind,
                item.next_fire_at.format("%Y-%m-%d %H:%M:%S UTC"),
                if item.catch_up_due {
                    "已过期，将在就绪后自动补跑"
                } else {
                    "按计划等待触发"
                }
            ),
            None => "当前无选中的计划条目。".into(),
        },
    };
    let block = Block::default()
        .title(" 详情 ")
        .borders(Borders::ALL)
        .border_style(Style::new().fg(p.faint));
    let para = Paragraph::new(text)
        .style(Style::new().fg(p.text))
        .wrap(Wrap { trim: false })
        .scroll((state.detail_scroll.min(u16::MAX as usize) as u16, 0))
        .block(block);
    frame.render_widget(para, area);
}

fn row_style(selected: bool) -> Style {
    let p = theme::palette();
    if selected {
        Style::new()
            .fg(p.accent)
            .bg(p.row_focus_bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(p.text)
    }
}
