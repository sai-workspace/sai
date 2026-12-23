//! 【TUI】【上下文操作】共用按键与鼠标的导航、筛选和复制逻辑。

use super::{Action, App, Inspector, Page, t};
use crate::app::mouse::rect_contains;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

impl Inspector {
    /// 【TUI】【滚动】按有符号行数 delta 移动分类、结果或详情，抵达边界时停止，无返回值。
    fn step(&mut self, delta: isize) {
        match self.page {
            Page::Categories => {
                self.category = self.category.saturating_add_signed(delta).min(7);
                self.filter();
            }
            Page::Entries => {
                self.selected = self
                    .selected
                    .saturating_add_signed(delta)
                    .min(self.matches.len().saturating_sub(1));
            }
            Page::Detail => self.detail.scroll(delta),
        }
    }

    /// 【TUI】【搜索输入】接收键入或粘贴的 text，过滤控制符并限制查询长度，无返回值。
    pub(crate) fn push_query(&mut self, text: &str) {
        if self.searching {
            self.query.extend(
                text.chars()
                    .map(|ch| if ch.is_control() { ' ' } else { ch })
                    .take(128usize.saturating_sub(self.query.chars().count())),
            );
            self.filter();
        }
    }

    /// 【TUI】【详情正文】无参数，返回当前选中项完整原文，翻页与排版不会影响复制范围。
    pub(super) fn copy_text(&self) -> Option<&str> {
        self.current().map(|i| self.report.items[i].text.as_str())
    }

    /// 【TUI】【滚动条定位】按轨道行 row 映射到当前页的选中项或正文偏移，越界时收敛到边缘，无返回值。
    fn jump_bar(&mut self, row: u16) {
        let bar = self.layout.content_bar;
        if bar.height == 0 || bar.width == 0 {
            return;
        }
        let row = row.clamp(bar.y, bar.bottom().saturating_sub(1));
        let span = bar.height.saturating_sub(1).max(1) as usize;
        let pos = row.saturating_sub(bar.y) as usize;
        let map = |max: usize| (pos * max + span / 2) / span;
        match self.page {
            Page::Entries if !self.matches.is_empty() => {
                let max = self.matches.len().saturating_sub(1);
                self.selected = map(max).min(max);
            }
            Page::Detail => {
                self.detail.offset = map(self.detail.max_scroll());
            }
            _ => {}
        }
    }

    /// 【TUI】【操作分派】接收动作 action，返回需要外层应用执行的切换或关闭动作。
    fn apply(&mut self, action: Action) -> Option<Action> {
        self.notice = None;
        self.searching = false;
        match action {
            Action::Close | Action::Refresh | Action::Status => return Some(action),
            Action::Category(index) => {
                self.category = index;
                self.page = Page::Entries;
                self.filter();
            }
            Action::Entry(index) if index < self.matches.len() => {
                self.selected = index;
                self.detail = Default::default();
                self.raw = false;
                self.page = Page::Detail;
            }
            Action::Back => match self.page {
                Page::Detail => self.page = Page::Entries,
                Page::Entries if !self.query.is_empty() => {
                    self.query.clear();
                    self.filter();
                }
                Page::Entries => self.page = Page::Categories,
                Page::Categories => return Some(Action::Close),
            },
            Action::Search => {
                self.page = Page::Entries;
                self.searching = true;
            }
            Action::Raw => {
                self.raw = !self.raw;
                self.detail = Default::default();
            }
            Action::Copy => {
                if let Some(text) = self.copy_text() {
                    crate::clipboard::copy_text(text);
                    self.notice = Some(t(self.lang, "已复制完整原文", "Copied full text"));
                }
            }
            Action::Prev => self.step(-(self.layout.page.max(1) as isize)),
            Action::Next => self.step(self.layout.page.max(1) as isize),
            _ => {}
        }
        self.pressed = None;
        self.hover = None;
        self.dragging_bar = false;
        self.layout.targets.clear();
        None
    }

    /// 【TUI】【键盘导航】接收按键 key，返回需应用层执行的动作，输入搜索时隔离所有快捷键。
    fn key(&mut self, key: KeyEvent) -> Option<Action> {
        self.notice = None;
        self.hover = None;
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Some(Action::Close);
        }
        if self.searching {
            match key.code {
                KeyCode::Esc => {
                    self.searching = false;
                    self.query.clear();
                    self.filter();
                }
                KeyCode::Enter => self.searching = false,
                KeyCode::Up => self.step(-1),
                KeyCode::Down => self.step(1),
                KeyCode::Backspace => {
                    self.query.pop();
                    self.filter();
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.query.clear();
                    self.filter();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.push_query(&c.to_string())
                }
                _ => {}
            }
            return None;
        }
        let action = match key.code {
            KeyCode::Esc | KeyCode::Left | KeyCode::Backspace => Action::Back,
            KeyCode::Char('q') => Action::Close,
            KeyCode::Char('s') if self.owner.child.is_none() => Action::Status,
            KeyCode::Char('r') => Action::Refresh,
            KeyCode::Char('/') => Action::Search,
            KeyCode::Char('v') if self.page == Page::Detail => Action::Raw,
            KeyCode::Char('c') if self.page != Page::Categories => Action::Copy,
            KeyCode::Char(c @ '0'..='7') => Action::Category(c as usize - '0' as usize),
            KeyCode::Tab | KeyCode::BackTab => {
                self.page = if self.page == Page::Categories {
                    Page::Entries
                } else {
                    Page::Categories
                };
                return None;
            }
            KeyCode::Enter | KeyCode::Right => match self.page {
                Page::Categories => Action::Category(self.category),
                Page::Entries => Action::Entry(self.selected),
                Page::Detail => Action::Next,
            },
            KeyCode::PageDown | KeyCode::Char(' ') => Action::Next,
            KeyCode::PageUp => Action::Prev,
            code => {
                self.step(match code {
                    KeyCode::Up | KeyCode::Char('k') => -1,
                    KeyCode::Down | KeyCode::Char('j') => 1,
                    KeyCode::Home => isize::MIN,
                    KeyCode::End => isize::MAX,
                    _ => return None,
                });
                return None;
            }
        };
        self.apply(action)
    }

    /// 【TUI】【鼠标导航】根据事件 event 返回上层动作；按下和松开须命中同一控件。
    fn mouse(&mut self, event: MouseEvent) -> Option<Action> {
        let at = |r| rect_contains(r, event.column, event.row);
        // 1. 【TUI】【滚动条拖拽】拖拽期间持续按行定位，不要求指针仍停留在轨道内
        if matches!(event.kind, MouseEventKind::Drag(MouseButton::Left)) && self.dragging_bar {
            self.hover = None;
            self.jump_bar(event.row);
            return None;
        }
        let bar_hit = self.layout.content_bar.height > 0 && at(self.layout.content_bar);
        let target = self
            .layout
            .targets
            .iter()
            .rev()
            .find(|(r, _)| at(*r))
            .map(|(_, a)| *a);
        self.hover = target;
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) if bar_hit => {
                self.dragging_bar = true;
                self.pressed = None;
                self.jump_bar(event.row);
            }
            MouseEventKind::Down(MouseButton::Left) => self.pressed = target,
            MouseEventKind::Up(MouseButton::Left) => {
                if self.dragging_bar {
                    self.dragging_bar = false;
                    self.jump_bar(event.row);
                    return None;
                }
                if let Some(selected) = self.pressed.take()
                    && target == Some(selected)
                {
                    return self.apply(selected);
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                self.pressed = None;
                self.hover = None;
                if at(self.layout.categories) {
                    self.page = Page::Categories;
                } else if at(self.layout.content) && self.page != Page::Detail {
                    self.page = Page::Entries;
                } else if !at(self.layout.content) {
                    return None;
                }
                let n = if self.page == Page::Detail { 3 } else { 1 };
                self.step(if event.kind == MouseEventKind::ScrollDown {
                    n
                } else {
                    -n
                });
            }
            _ => {}
        }
        None
    }
}

impl App {
    /// 【TUI】【页面切换】接收阅读器的外部动作 action，刷新保留分类与筛选条件，无返回值。
    fn handle_inspector_action(&mut self, action: Option<Action>) {
        match action {
            Some(Action::Close) => self.context_inspector = None,
            Some(Action::Status) => {
                self.context_inspector = None;
                self.open_status_picker();
            }
            Some(Action::Refresh) => {
                let old = self.context_inspector.take().unwrap();
                self.open_context_inspector();
                let new = self.context_inspector.as_mut().unwrap();
                new.category = old.category;
                new.query = old.query;
                new.filter();
                new.page = if old.page == Page::Categories {
                    Page::Categories
                } else {
                    Page::Entries
                };
                new.notice = Some(t(new.lang, "已刷新", "Refreshed"));
            }
            _ => {}
        }
    }

    /// 【TUI】【键盘入口】把 key 交给当前检查页，无返回值。
    pub(in crate::app) fn context_key(&mut self, key: KeyEvent) {
        let action = self.context_inspector.as_mut().and_then(|v| v.key(key));
        self.handle_inspector_action(action);
    }

    /// 【TUI】【鼠标入口】把 event 交给当前检查页，无返回值。
    pub(in crate::app) fn context_mouse(&mut self, event: MouseEvent) {
        let action = self.context_inspector.as_mut().and_then(|v| v.mouse(event));
        self.handle_inspector_action(action);
    }
}
