//! 【侧边栏】【子会话交互】独立处理 Worker 文本编辑与子标签导航。

use super::App;
use super::child_tabs::ChildKind;
use super::mouse::rect_contains;
use crate::ui::child_tabs::TabAction;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

impl App {
    /// 【侧边栏】【滚动子会话】按有符号行数 delta 更新前台子标签，抵达末尾时继续跟随
    fn scroll_child(&mut self, delta: isize) {
        let end = self
            .last_hits
            .total_body_rows
            .saturating_sub(self.last_hits.visible_body_rows);
        if let Some(tab) = self.child_tabs.current_mut() {
            tab.scroll = tab.scroll.saturating_add_signed(delta).min(end);
            tab.follow = tab.scroll == end;
        }
    }

    /// 【侧边栏】【子会话按键】处理 key，返回是否需要拦截主编辑器输入
    pub(super) fn handle_child_key(&mut self, key: KeyEvent) -> bool {
        let Some(tab) = self.child_tabs.current() else {
            return false;
        };
        let editable = tab.kind == ChildKind::Interactive;
        let page = self.last_hits.visible_body_rows.max(1) as isize;
        match key.code {
            KeyCode::Esc => self.select_child_tab(None),
            KeyCode::Char('q') if !editable => self.select_child_tab(None),
            KeyCode::Char('w') if key.modifiers == KeyModifiers::CONTROL => {
                if let Some(i) = self.child_tabs.active {
                    self.close_child(i);
                }
            }
            KeyCode::Char(n @ '1'..='9') if key.modifiers == KeyModifiers::ALT => {
                self.switch_to_worker_by_hotkey(n as usize - '0' as usize);
            }
            KeyCode::Up if !editable || tab.editor.is_empty() => self.scroll_child(-1),
            KeyCode::Down if !editable || tab.editor.is_empty() => self.scroll_child(1),
            KeyCode::PageUp => self.scroll_child(-page),
            KeyCode::PageDown => self.scroll_child(page),
            _ if editable => return false,
            KeyCode::Home => self.scroll_child(isize::MIN),
            KeyCode::End => self.scroll_child(isize::MAX),
            _ => {}
        }
        true
    }

    /// 【侧边栏】【编辑指令】将按键 key 应用到前台 Worker 草稿，回车只提交给当前 Worker
    pub(super) fn edit_child_message(&mut self, key: KeyEvent) {
        let Some(tab) = self.child_tabs.current_mut() else {
            return;
        };
        if tab.kind != ChildKind::Interactive {
            return;
        }
        let width = self.last_hits.input_text_width.max(1);
        match (key.code, key.modifiers) {
            (KeyCode::Enter, KeyModifiers::NONE) => self.submit_child_message(),
            (KeyCode::Enter, _) | (KeyCode::Char('j'), KeyModifiers::CONTROL) => {
                tab.editor.insert_char('\n')
            }
            (KeyCode::Char('v'), KeyModifiers::CONTROL) => {
                if let crate::clipboard::ClipboardContent::Text(text) =
                    crate::clipboard::read_clipboard(false)
                {
                    tab.editor.insert_pasted_text(&text);
                }
            }
            (KeyCode::Char('a'), KeyModifiers::CONTROL) => tab.editor.move_to_start(),
            (KeyCode::Char('e'), KeyModifiers::CONTROL) => tab.editor.move_to_end(),
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => tab.editor.delete_to_start(),
            (KeyCode::Char('k'), KeyModifiers::CONTROL) => tab.editor.delete_to_end(),
            (KeyCode::Backspace, _) => {
                tab.editor.backspace();
            }
            (KeyCode::Delete, _) => {
                tab.editor.delete();
            }
            (KeyCode::Left, _) => tab.editor.move_left(),
            (KeyCode::Right, _) => tab.editor.move_right(),
            (KeyCode::Home, _) => tab.editor.move_home(),
            (KeyCode::End, _) => tab.editor.move_end(),
            (KeyCode::Up, _) => {
                tab.editor.move_up(width);
            }
            (KeyCode::Down, _) => {
                if !tab.editor.move_down(width) {
                    tab.editor.history_next();
                }
            }
            (KeyCode::Char(c), m) if !m.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                tab.editor.insert_char(c)
            }
            _ => {}
        }
    }

    /// 【侧边栏】【关闭子标签】移除 index 指向的标签，保留其他标签的滚动状态
    fn close_child(&mut self, index: usize) {
        if index >= self.child_tabs.tabs.len() {
            return;
        }
        if self.child_tabs.active == Some(index) {
            self.select_child_tab(None);
        } else if let Some(i) = self.child_tabs.active.as_mut()
            && *i > index
        {
            *i -= 1;
        }
        self.child_tabs.tabs.remove(index);
    }

    /// 【侧边栏】【鼠标路由】处理 mouse，返回刷新标记，未消费时交给原有鼠标处理器
    pub(super) fn handle_child_mouse(&mut self, mouse: MouseEvent) -> Option<bool> {
        let (col, row) = (mouse.column, mouse.row);
        if let Some(&(_, action)) = self
            .last_hits
            .child_tab_hits
            .iter()
            .find(|(r, _)| rect_contains(*r, col, row))
        {
            if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                match action {
                    TabAction::Select(index) => self.select_child_tab(index),
                    TabAction::Close(index) => self.close_child(index),
                }
            }
            return Some(true);
        }
        self.child_tabs.active?;
        if self.last_hits.footer.hit_chip(col, row).is_some() {
            return None;
        }
        if rect_contains(self.last_hits.sidebar.area, col, row) {
            if matches!(
                mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            ) && self.last_hits.sidebar.max_scroll == 0
            {
                return Some(false);
            }
            return None;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => self.scroll_child(-3),
            MouseEventKind::ScrollDown => self.scroll_child(3),
            MouseEventKind::Down(MouseButton::Left)
                if rect_contains(self.last_hits.scrollbar, col, row) =>
            {
                self.dragging_scrollbar = true;
                self.scroll_child_bar(row);
            }
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
                if self.dragging_scrollbar =>
            {
                self.scroll_child_bar(row);
                self.dragging_scrollbar = matches!(mouse.kind, MouseEventKind::Drag(_));
            }
            MouseEventKind::Up(MouseButton::Left) if !self.dragging => {
                self.selection = None;
                self.toggle_child_row(row);
            }
            MouseEventKind::Down(MouseButton::Right) => return Some(false),
            _ => return None,
        }
        Some(true)
    }

    /// 【侧边栏】【拖动子会话滚动条】将屏幕行 row 映射为正文滚动位置
    fn scroll_child_bar(&mut self, row: u16) {
        let bar = self.last_hits.scrollbar;
        let end = self
            .last_hits
            .total_body_rows
            .saturating_sub(self.last_hits.visible_body_rows);
        let offset = usize::from(row.saturating_sub(bar.y));
        let span = usize::from(bar.height.saturating_sub(1).max(1));
        if let Some(tab) = self.child_tabs.current_mut() {
            tab.scroll = (end * offset.min(span)) / span;
            tab.follow = tab.scroll == end;
        }
    }

    /// 【侧边栏】【子会话折叠】只调整子标签内 row 对应条目的折叠状态
    fn toggle_child_row(&mut self, row: u16) {
        let Some(tab) = self.child_tabs.current_mut() else {
            return;
        };
        let tr = std::sync::Arc::make_mut(&mut tab.transcript);
        if let Some(&id) = self.last_hits.turn_fold_rows.get(&row) {
            tr.toggle_turn_fold(id);
        } else if let Some(&id) = self.last_hits.read_group_rows.get(&row) {
            tr.toggle_read_group(id);
        } else if let Some((_, id, true, _)) =
            self.last_hits.body_rows.iter().find(|(y, ..)| *y == row)
        {
            tr.toggle_entry(*id);
        }
    }
}
