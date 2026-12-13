//! 【个人助手】【鼠标交互】复用按键操作，避免点击列表时产生审批决议。

use crossterm::event::{KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use sai_core::kernel::personal::{InboxResolutionKind, NeedsYouKind};

use super::hits::Action;
use super::input::{PersonalHubOutcome, handle_personal_hub_key};
use super::state::{PersonalHubState, PersonalPromptMode, PersonalTab};
use crate::app::App;

impl App {
    /// 【个人助手】【打开控制中心】按 tab 打开页面，优先定位前台 Bot
    pub(crate) fn show_personal_tab(&mut self, tab: PersonalTab) {
        #[cfg(test)]
        let mut state = self
            .personal_live
            .test_scheduler
            .clone()
            .map(|scheduler| PersonalHubState::open_with_scheduler(scheduler, tab))
            .unwrap_or_else(|| PersonalHubState::open_default(tab));
        #[cfg(not(test))]
        let mut state = PersonalHubState::open_default(tab);
        if let Some(id) = self.current_bot_id() {
            state.selected_bot = state
                .bots
                .iter()
                .position(|b| b.config.id == id)
                .unwrap_or(0);
            state.selected_inbox = state
                .inbox_items
                .iter()
                .position(|i| i.bot_id == id)
                .unwrap_or(0);
        }
        self.selection = None;
        self.hover = crate::ui::HoverTarget::None;
        self.personal_live.pending_inbox_count = state.inbox_items.len();
        self.personal_hub = Some(state);
    }

    /// 【个人助手】【统一导航】依据键盘或鼠标结果 outcome 更新计数和前台会话
    pub(crate) fn apply_personal_outcome(&mut self, outcome: PersonalHubOutcome) {
        if let Some(state) = &self.personal_hub {
            self.personal_live.pending_inbox_count = state.inbox_items.len();
        }
        if outcome != PersonalHubOutcome::KeepOpen {
            self.personal_hub = None;
            self.last_hits.personal_hub = Default::default();
        }
        if let PersonalHubOutcome::StartChat(id) = outcome {
            self.select_child_tab(None);
            if self.current_bot_id().as_deref() != Some(&id) {
                self.enter_daemon_bot_session(&id);
            }
        }
    }
}

/// 【个人助手】【事件分发】处理 app 收到的 mouse，返回是否需要重绘
pub(crate) fn handle(app: &mut App, mouse: MouseEvent) -> bool {
    let Some(state) = app.personal_hub.as_mut() else {
        return false;
    };
    let hits = &app.last_hits.personal_hub;
    if state.revision != hits.revision {
        return true;
    }
    let pos = (mouse.column, mouse.row);
    let target = hits.at(pos.0, pos.1);
    match mouse.kind {
        MouseEventKind::Moved => {
            let changed = state.hover != target;
            state.hover = target;
            return changed;
        }
        MouseEventKind::Down(MouseButton::Left) => state.pressed = target,
        MouseEventKind::Drag(MouseButton::Left) if state.pressed == target => return false,
        MouseEventKind::Up(MouseButton::Left) => {
            // 1. 刷新、拖出或切换焦点后取消点击，禁止误批另一张卡片
            let Some(action) = state.pressed.take().filter(|a| Some(*a) == target) else {
                return false;
            };
            let outcome = apply(state, action);
            app.apply_personal_outcome(outcome);
        }
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            if state.prompt == PersonalPromptMode::None =>
        {
            // 2. 列表滚轮移动选择，正文滚轮仅滚动详情
            state.pressed = None;
            let down = mouse.kind == MouseEventKind::ScrollDown;
            if hits.list.contains(pos.into()) {
                let key = if down {
                    crossterm::event::KeyCode::Down
                } else {
                    crossterm::event::KeyCode::Up
                };
                handle_personal_hub_key(state, KeyEvent::new(key, KeyModifiers::NONE));
            } else if hits.detail.contains(pos.into()) {
                state.detail_scroll = if down {
                    (state.detail_scroll + 3).min(hits.max_scroll)
                } else {
                    state.detail_scroll.saturating_sub(3)
                };
            }
        }
        _ => {
            state.pressed = None;
            return false;
        }
    }
    true
}

/// 【个人助手】【点击响应】按 action 变更 state，返回外层导航结果
fn apply(state: &mut PersonalHubState, action: Action) -> PersonalHubOutcome {
    match action {
        Action::Key(key) => {
            return handle_personal_hub_key(state, KeyEvent::new(key, KeyModifiers::NONE));
        }
        Action::Select(index) => {
            match state.active_tab {
                PersonalTab::Bots => state.selected_bot = index,
                PersonalTab::Inbox => state.selected_inbox = index,
                PersonalTab::Schedule => state.selected_schedule = index,
            }
            state.detail_scroll = 0;
            state.status_message = None;
        }
        Action::Answer(index) => {
            if let Some(item) = state.inbox_items.get(state.selected_inbox)
                && let NeedsYouKind::Question { options } = &item.payload
                && let Some(option) = options.get(index)
            {
                state.resolve_selected_inbox(InboxResolutionKind::Answer {
                    option_id: Some(option.id.clone()),
                    text: option.label.clone(),
                });
            }
        }
    }
    PersonalHubOutcome::KeepOpen
}
