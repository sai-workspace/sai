//! 【个人助手】【详情】档案使用会话富文本，审批参数按字面显示。

use super::hits::{Action, PersonalHubHits};
use super::state::{PersonalHubState, PersonalTab};
use crate::{app::SidebarBotItem, linebreak, theme};
use ratatui::{Frame, layout::Rect, text::Line, widgets::Paragraph};
use sai_core::kernel::personal::NeedsYouKind;
use unicode_segmentation::UnicodeSegmentation;
/// 【个人助手】【详情】按 state 选择和 live 状态返回标题、正文及可点击的提问选项
fn content(
    state: &PersonalHubState,
    live: &[SidebarBotItem],
) -> Option<(String, String, Vec<String>)> {
    match state.active_tab {
        PersonalTab::Bots => {
            let bot = state.bots.get(state.selected_bot)?;
            let cfg = &bot.config;
            let runtime = live.iter().find(|b| b.bot_id == cfg.id);
            let status = match runtime {
                Some(b) if b.online => format!("在线 · {} 个 Worker", b.active_workers),
                _ => "离线".into(),
            };
            let workspace = cfg
                .workspaces
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("、");
            let memory = if cfg.memory_upkeep.enabled {
                format!("每日 {:02}:00 UTC", cfg.memory_upkeep.hour_utc)
            } else {
                "关闭".into()
            };
            let scan = if cfg.look_around.enabled {
                format!("每 {} 小时", cfg.look_around.interval_hours)
            } else {
                "关闭".into()
            };
            let body = format!(
                "{}  ·  {}  ·  {status}\n{}\n\n模型      {} / {}\n权限      {}\n工作区    {}\n巡检      {scan}\n记忆维护  {memory}\n自动任务  {} 项",
                cfg.id,
                if cfg.enabled {
                    "已启用"
                } else {
                    "已停用"
                },
                cfg.description,
                cfg.backend,
                cfg.model.as_deref().unwrap_or("默认"),
                super::state::mode_label(cfg.permission_mode),
                if workspace.is_empty() {
                    "跟随启动目录".to_string()
                } else {
                    workspace
                },
                cfg.automations.len(),
            );
            Some((cfg.name.clone(), body, vec![]))
        }
        PersonalTab::Inbox => {
            let item = state.inbox_items.get(state.selected_inbox)?;
            let mut options = vec![];
            let kind = match &item.payload {
                NeedsYouKind::Approval {
                    tool_name,
                    target_summary,
                    irreversible,
                } => {
                    let risk = irreversible
                        .as_ref()
                        .map_or_else(String::new, |kind| format!(" · 不可逆操作 {kind:?}"));
                    format!("审批 · {tool_name}{risk}\n{target_summary}")
                }
                NeedsYouKind::EgressApproval { domain, url } => {
                    format!("网络访问 · {domain}\n{url}")
                }
                NeedsYouKind::Question { options: choices } => {
                    options = choices.iter().map(|o| o.label.clone()).collect();
                    "提问".into()
                }
                NeedsYouKind::Suggestion { suggested_prompt } => {
                    format!("建议\n{}", suggested_prompt.as_deref().unwrap_or_default())
                }
                NeedsYouKind::GoalBlocked { reason, .. } => format!("任务受阻 · {reason}"),
            };
            let detail = if kind.lines().any(|line| line == item.detail) {
                ""
            } else {
                &item.detail
            };
            Some((
                item.title.clone(),
                format!(
                    "{} · {}\n\n{kind}\n{detail}\n\n{}",
                    item.bot_name,
                    item.created_at
                        .with_timezone(&chrono::Local)
                        .format("%m-%d %H:%M"),
                    item.id
                ),
                options,
            ))
        }
        PersonalTab::Schedule => {
            let task = state.up_next.get(state.selected_schedule)?;
            Some((
                task.title.clone(),
                format!(
                    "{} · {}\n\n下次执行  {}\n状态      {}\n任务 ID   {}",
                    task.bot_name,
                    task.bot_id,
                    task.next_fire_at
                        .with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M %Z"),
                    if task.catch_up_due {
                        "等待补执行"
                    } else {
                        "按计划执行"
                    },
                    task.automation_id
                ),
                vec![],
            ))
        }
    }
}

/// 【个人助手】【正文滚动】在 frame 的 area 内绘制 state 与 live 对应的详情，记录 hits 滚动范围和选项
pub(super) fn draw_detail(
    frame: &mut Frame,
    area: Rect,
    state: &PersonalHubState,
    live: &[SidebarBotItem],
    hits: &mut PersonalHubHits,
) {
    let Some((title, body, options)) = content(state, live) else {
        return;
    };
    let mut inner = area.inner(ratatui::layout::Margin {
        horizontal: 1,
        vertical: 0,
    });
    if inner.is_empty() {
        return;
    }
    let w = inner.width as usize;
    let mut lines = Vec::new();
    for text in body.split('\n') {
        let clean = crate::sanitize::sanitize_inline(text);
        let cells = clean.graphemes(true).collect::<Vec<_>>();
        for range in linebreak::lines(&cells, w) {
            lines.push((Line::from(cells[range].concat()), None));
        }
    }
    // 1. 【个人助手】【档案排版】正文和普通会话使用同一套 Markdown 样式和折行规则
    if state.active_tab == PersonalTab::Bots
        && let Some(bot) = state.bots.get(state.selected_bot)
    {
        for (label, text) in [("角色设定", &bot.soul), ("记忆", &bot.memory)] {
            if text.trim().is_empty() {
                continue;
            }
            lines.push((Line::default(), None));
            lines.push((Line::styled(label, theme::accent_bold()), None));
            lines.extend(
                crate::markdown::render_rich(text.trim(), inner.width)
                    .lines
                    .iter()
                    .map(|line| (Line::from(line.to_spans()), None)),
            );
        }
    }
    // 2. 选项与正文共用滚动坐标
    for (i, option) in options.into_iter().enumerate() {
        lines.push((
            linebreak::clip(&format!("  {}. {option}", i + 1), inner.width).into(),
            Some(Action::Answer(i)),
        ));
    }
    let height = inner.height.saturating_sub(1) as usize;
    hits.max_scroll = lines.len().saturating_sub(height);
    let start = state.detail_scroll.min(hits.max_scroll);
    let progress = if hits.max_scroll > 0 {
        format!("  {}/{}", start + 1, hits.max_scroll + 1)
    } else {
        String::new()
    };
    let heading = format!(
        "{}{}",
        linebreak::clip(&title, inner.width.saturating_sub(progress.len() as u16)),
        progress
    );
    frame.render_widget(
        Paragraph::new(heading).style(theme::accent_bold()),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    inner.height = 1;
    for (text, action) in lines.into_iter().skip(start).take(height) {
        inner.y += 1;
        let style = if let Some(action) = action {
            hits.targets.push((inner, action));
            if state.hover == Some(action) {
                theme::picked_bar()
            } else {
                theme::accent()
            }
        } else {
            theme::text()
        };
        frame.render_widget(Paragraph::new(text).style(style), inner);
    }
}
