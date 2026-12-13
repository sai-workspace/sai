//! 【Personal Agent】【TUI 控制中心按键分发】处理全屏三标签面板的键盘导航、
//! 快捷操作（启用/停用、权限切换、记忆回滚、审批裁决、新建 Bot 与自由文本回复）。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use sai_core::kernel::personal::{InboxResolutionKind, NeedsYouKind};

use super::state::{PersonalHubState, PersonalPromptMode, PersonalTab};

/// 控制中心处理按键后的外层动作请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersonalHubOutcome {
    /// 保持面板开启
    KeepOpen,
    /// 关闭面板回到对话主界面
    Close,
    /// 关闭面板并立即与指定 `bot_id` 进入专属对话
    StartChat(String),
}

/// 处理 Personal Agent 控制中心的单个按键事件。
///
/// 参数:
/// - `state`: 控制中心可变状态
/// - `key`: 键盘事件
///
/// 返回:
/// - 外层需执行的 [`PersonalHubOutcome`] 动作
pub fn handle_personal_hub_key(state: &mut PersonalHubState, key: KeyEvent) -> PersonalHubOutcome {
    state.pressed = None;
    state.hover = None;
    // 1. 若处于内联输入模式（新建 Bot / 回复提问），优先消费文本编辑键
    if !matches!(state.prompt, PersonalPromptMode::None) {
        handle_prompt_mode_key(state, key);
        return PersonalHubOutcome::KeepOpen;
    }

    // 2. 全局关闭、切页与刷新快捷键
    match (key.code, key.modifiers) {
        (KeyCode::Esc, _) | (KeyCode::Char('q'), KeyModifiers::NONE) => {
            return PersonalHubOutcome::Close;
        }
        (KeyCode::Char('c'), KeyModifiers::NONE) => {
            let id = match state.active_tab {
                PersonalTab::Bots => state.bots.get(state.selected_bot).map(|b| &b.config.id),
                PersonalTab::Inbox => state
                    .inbox_items
                    .get(state.selected_inbox)
                    .map(|i| &i.bot_id),
                PersonalTab::Schedule => state
                    .up_next
                    .get(state.selected_schedule)
                    .map(|t| &t.bot_id),
            };
            if let Some(id) = id {
                return PersonalHubOutcome::StartChat(id.clone());
            }
        }
        (KeyCode::Tab, KeyModifiers::NONE) | (KeyCode::Right, _) => {
            state.active_tab = state.active_tab.next();
            state.detail_scroll = 0;
            return PersonalHubOutcome::KeepOpen;
        }
        (KeyCode::BackTab, _) | (KeyCode::Left, _) => {
            state.active_tab = state.active_tab.prev();
            state.detail_scroll = 0;
            return PersonalHubOutcome::KeepOpen;
        }
        (KeyCode::Char('1'), KeyModifiers::NONE) => {
            state.active_tab = PersonalTab::Bots;
            state.detail_scroll = 0;
            return PersonalHubOutcome::KeepOpen;
        }
        (KeyCode::Char('2'), KeyModifiers::NONE) => {
            state.active_tab = PersonalTab::Inbox;
            state.detail_scroll = 0;
            return PersonalHubOutcome::KeepOpen;
        }
        (KeyCode::Char('3'), KeyModifiers::NONE) => {
            state.active_tab = PersonalTab::Schedule;
            state.detail_scroll = 0;
            return PersonalHubOutcome::KeepOpen;
        }
        (KeyCode::Char('r'), KeyModifiers::NONE) => {
            state.set_status("已刷新", false);
            state.refresh();
            return PersonalHubOutcome::KeepOpen;
        }
        (KeyCode::Up | KeyCode::Char('k'), KeyModifiers::NONE) => {
            move_selection(state, -1);
            return PersonalHubOutcome::KeepOpen;
        }
        (KeyCode::Down | KeyCode::Char('j'), KeyModifiers::NONE) => {
            move_selection(state, 1);
            return PersonalHubOutcome::KeepOpen;
        }
        (KeyCode::PageDown, _) => {
            state.detail_scroll = state.detail_scroll.saturating_add(6);
            return PersonalHubOutcome::KeepOpen;
        }
        (KeyCode::PageUp, _) => {
            state.detail_scroll = state.detail_scroll.saturating_sub(6);
            return PersonalHubOutcome::KeepOpen;
        }
        _ => {}
    }

    // 3. 分标签页专属操作
    match state.active_tab {
        PersonalTab::Bots => match key.code {
            KeyCode::Enter if key.modifiers.is_empty() => {
                if let Some(bot) = state.bots.get(state.selected_bot) {
                    return PersonalHubOutcome::StartChat(bot.config.id.clone());
                }
            }
            KeyCode::Char(' ') => state.toggle_selected_bot_enabled(),
            KeyCode::Char('m') => state.cycle_selected_bot_mode(),
            KeyCode::Char('u') => state.undo_selected_bot_memory(),
            KeyCode::Char('n') => {
                state.prompt = PersonalPromptMode::CreateBotId {
                    buffer: String::new(),
                };
            }
            _ => {}
        },
        PersonalTab::Inbox => {
            let Some(item) = state.inbox_items.get(state.selected_inbox) else {
                return PersonalHubOutcome::KeepOpen;
            };
            use NeedsYouKind::*;
            let resolution = match (key.code, &item.payload) {
                (KeyCode::Enter | KeyCode::Char('i'), Question { .. }) => {
                    state.prompt = PersonalPromptMode::AnswerInbox {
                        item_id: item.id.clone(),
                        buffer: String::new(),
                    };
                    return PersonalHubOutcome::KeepOpen;
                }
                (KeyCode::Enter | KeyCode::Char('a'), Suggestion { .. }) => {
                    InboxResolutionKind::AcceptSuggestion
                }
                (KeyCode::Enter | KeyCode::Char('a'), Approval { .. } | EgressApproval { .. }) => {
                    InboxResolutionKind::ApproveOnce
                }
                (KeyCode::Char('d'), Approval { .. } | EgressApproval { .. }) => {
                    InboxResolutionKind::Deny { reason: None }
                }
                (KeyCode::Char('x'), _) => InboxResolutionKind::Dismiss,
                _ => return PersonalHubOutcome::KeepOpen,
            };
            state.resolve_selected_inbox(resolution);
        }
        PersonalTab::Schedule => {}
    }
    PersonalHubOutcome::KeepOpen
}

/// 【个人助手】【列表导航】按 delta 移动 state 的当前选择并重置详情滚动
fn move_selection(state: &mut PersonalHubState, delta: isize) {
    let (idx, len) = match state.active_tab {
        PersonalTab::Bots => (&mut state.selected_bot, state.bots.len()),
        PersonalTab::Inbox => (&mut state.selected_inbox, state.inbox_items.len()),
        PersonalTab::Schedule => (&mut state.selected_schedule, state.up_next.len()),
    };
    if len == 0 {
        *idx = 0;
        return;
    }
    let next = (*idx as isize + delta).clamp(0, len.saturating_sub(1) as isize) as usize;
    if next != *idx {
        *idx = next;
        state.detail_scroll = 0;
    }
}

/// 【个人助手】【编辑输入】将 key 应用于 state 的新建或回复输入框
fn handle_prompt_mode_key(state: &mut PersonalHubState, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => {
            state.prompt = PersonalPromptMode::None;
        }
        KeyCode::Backspace => match &mut state.prompt {
            PersonalPromptMode::CreateBotId { buffer }
            | PersonalPromptMode::AnswerInbox { buffer, .. } => {
                buffer.pop();
            }
            PersonalPromptMode::None => {}
        },
        KeyCode::Enter => {
            let mode = std::mem::replace(&mut state.prompt, PersonalPromptMode::None);
            match mode {
                PersonalPromptMode::CreateBotId { buffer } => {
                    state.create_bot_by_id(&buffer);
                }
                PersonalPromptMode::AnswerInbox { item_id, buffer } => {
                    let trimmed = buffer.trim().to_owned();
                    if trimmed.is_empty() {
                        state.prompt = PersonalPromptMode::AnswerInbox { item_id, buffer };
                        state.set_status("回复内容不能为空", true);
                        return;
                    }
                    match state.scheduler.inbox.resolve(
                        &item_id,
                        InboxResolutionKind::Answer {
                            option_id: None,
                            text: trimmed,
                        },
                        "tui",
                    ) {
                        Ok(done) => {
                            state.refresh();
                            state.set_status(format!("已回复: {}", done.title), false);
                        }
                        Err(err) => {
                            state.prompt = PersonalPromptMode::AnswerInbox { item_id, buffer };
                            state.set_status(format!("提交回复失败: {err}"), true);
                        }
                    }
                }
                PersonalPromptMode::None => {}
            }
        }
        KeyCode::Char(ch)
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT) =>
        {
            match &mut state.prompt {
                PersonalPromptMode::CreateBotId { buffer }
                | PersonalPromptMode::AnswerInbox { buffer, .. } => buffer.push(ch),
                PersonalPromptMode::None => {}
            }
        }
        _ => {}
    }
}
