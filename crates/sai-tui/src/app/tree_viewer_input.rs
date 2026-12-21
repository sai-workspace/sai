//! 【会话分支树】【离屏键鼠交互路由】负责 `/tree` 全屏分支视图的键盘导航、
//! 搜索输入、过滤切换、回车跳转、分叉操作以及双栏鼠标点击/滚轮/双滚动条拖拽。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::ui::HoverTarget;
use crate::ui::overlay_hits::TreeViewerAction;

use super::App;
use super::mouse::rect_contains;
use super::tree_viewer::TreeFilterMode;

impl App {
    /// 处理 `/tree` 离屏交互分支树视图独占捕获的键盘事件。
    ///
    /// 参数:
    /// - `key`: 终端原始按键事件
    pub(super) fn handle_tree_viewer_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let in_search = self.tree_viewer.as_ref().is_some_and(|v| v.search_mode);

        // 1. 搜索模式优先接管文本编辑与退出
        if in_search {
            match key.code {
                KeyCode::Esc => {
                    if let Some(v) = &mut self.tree_viewer {
                        v.search_mode = false;
                        if !v.search_query.is_empty() {
                            v.search_query.clear();
                            v.rebuild_visible_rows(None);
                            v.focus_active_leaf();
                        }
                    }
                }
                KeyCode::Enter => {
                    if let Some(v) = &mut self.tree_viewer {
                        v.search_mode = false;
                    }
                }
                KeyCode::Backspace => {
                    if let Some(v) = &mut self.tree_viewer {
                        v.search_query.pop();
                        v.rebuild_visible_rows(None);
                    }
                }
                KeyCode::Up => {
                    if let Some(v) = &mut self.tree_viewer {
                        v.move_selection(-1);
                    }
                }
                KeyCode::Down => {
                    if let Some(v) = &mut self.tree_viewer {
                        v.move_selection(1);
                    }
                }
                KeyCode::Char('u') if ctrl => {
                    if let Some(v) = &mut self.tree_viewer {
                        v.search_query.clear();
                        v.rebuild_visible_rows(None);
                    }
                }
                KeyCode::Char(c) if !ctrl => {
                    if let Some(v) = &mut self.tree_viewer {
                        v.search_query.push(c);
                        v.rebuild_visible_rows(None);
                    }
                }
                _ => {}
            }
            return;
        }

        // 2. 常规浏览模式快捷键：上下选择、Enter 跳转分支、f 分叉、1/2/3/Tab 过滤、/ 搜索
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.tree_viewer = None;
            }
            KeyCode::Char('c') if ctrl => {
                self.tree_viewer = None;
            }
            KeyCode::Up if shift => {
                if let Some(v) = &mut self.tree_viewer {
                    v.scroll_preview_by(-3);
                }
            }
            KeyCode::Down if shift => {
                if let Some(v) = &mut self.tree_viewer {
                    v.scroll_preview_by(3);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(v) = &mut self.tree_viewer {
                    v.move_selection(-1);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(v) = &mut self.tree_viewer {
                    v.move_selection(1);
                }
            }
            KeyCode::Char('K') => {
                if let Some(v) = &mut self.tree_viewer {
                    v.scroll_preview_by(-4);
                }
            }
            KeyCode::Char('J') => {
                if let Some(v) = &mut self.tree_viewer {
                    v.scroll_preview_by(4);
                }
            }
            KeyCode::PageUp => {
                if let Some(v) = &mut self.tree_viewer {
                    let step = v.list_visible_rows.saturating_sub(2).max(1) as isize;
                    v.move_selection(-step);
                }
            }
            KeyCode::PageDown => {
                if let Some(v) = &mut self.tree_viewer {
                    let step = v.list_visible_rows.saturating_sub(2).max(1) as isize;
                    v.move_selection(step);
                }
            }
            KeyCode::Home | KeyCode::Char('g') => {
                if let Some(v) = &mut self.tree_viewer {
                    v.select_index(0);
                }
            }
            KeyCode::End | KeyCode::Char('G') => {
                if let Some(v) = &mut self.tree_viewer {
                    let last = v.visible_rows.len().saturating_sub(1);
                    v.select_index(last);
                }
            }
            KeyCode::Tab => {
                if let Some(v) = &mut self.tree_viewer {
                    let next = v.filter.next();
                    v.set_filter(next);
                }
            }
            KeyCode::BackTab => {
                if let Some(v) = &mut self.tree_viewer {
                    let prev = v.filter.prev();
                    v.set_filter(prev);
                }
            }
            KeyCode::Char('1') => {
                if let Some(v) = &mut self.tree_viewer {
                    v.set_filter(TreeFilterMode::Dialogue);
                }
            }
            KeyCode::Char('2') => {
                if let Some(v) = &mut self.tree_viewer {
                    v.set_filter(TreeFilterMode::UsersOnly);
                }
            }
            KeyCode::Char('3') => {
                if let Some(v) = &mut self.tree_viewer {
                    v.set_filter(TreeFilterMode::All);
                }
            }
            KeyCode::Char('a') => {
                if let Some(v) = &mut self.tree_viewer {
                    v.focus_active_leaf();
                }
            }
            KeyCode::Char('/') => {
                if let Some(v) = &mut self.tree_viewer {
                    v.search_mode = true;
                }
            }
            KeyCode::Char('r') => {
                self.refresh_session_tree_viewer();
            }
            KeyCode::Char('f') => {
                self.fork_from_selected_tree_node();
            }
            KeyCode::Enter => {
                let toggled = self
                    .tree_viewer
                    .as_mut()
                    .is_some_and(|v| v.toggle_selected_tool_group());
                if !toggled {
                    self.jump_to_selected_tree_node();
                }
            }
            KeyCode::Char('t') => {
                if let Some(v) = &mut self.tree_viewer {
                    v.toggle_all_tool_groups();
                }
            }
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(v) = &mut self.tree_viewer {
                    v.toggle_selected_tool_group();
                }
            }
            _ => {}
        }
    }

    /// 处理 `/tree` 离屏交互分支树视图独占捕获的鼠标事件（点击节点、动作按钮与双滚动条拖拽）。
    ///
    /// 参数:
    /// - `mouse`: 终端鼠标事件
    ///
    /// 返回:
    /// - 是否需要立即触发界面重绘
    pub(super) fn handle_tree_viewer_mouse(&mut self, mouse: MouseEvent) -> bool {
        let col = mouse.column;
        let row = mouse.row;
        let tv = self.last_hits.overlay.tree_viewer.clone();

        // 1. 优先处理双滚动条拖拽释放与连续拖动
        if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
            && let Some(v) = &mut self.tree_viewer
            && (v.dragging_list_scrollbar || v.dragging_preview_scrollbar)
        {
            v.dragging_list_scrollbar = false;
            v.dragging_preview_scrollbar = false;
            return true;
        }
        if matches!(mouse.kind, MouseEventKind::Drag(MouseButton::Left)) {
            if let Some(v) = &mut self.tree_viewer {
                if v.dragging_list_scrollbar {
                    v.scroll_list_to_bar_row(tv.list_scrollbar, row);
                    return true;
                }
                if v.dragging_preview_scrollbar {
                    v.scroll_preview_to_bar_row(tv.preview_scrollbar, row);
                    return true;
                }
            }
            return false;
        }

        // 2. 滚轮事件按指针所在栏分别驱动左侧树列表或右侧 Markdown 详情预览
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                if let Some(v) = &mut self.tree_viewer {
                    if rect_contains(tv.preview_area, col, row) {
                        v.scroll_preview_by(-3);
                    } else {
                        v.move_selection(-2);
                    }
                    return true;
                }
                return false;
            }
            MouseEventKind::ScrollDown => {
                if let Some(v) = &mut self.tree_viewer {
                    if rect_contains(tv.preview_area, col, row) {
                        v.scroll_preview_by(3);
                    } else {
                        v.move_selection(2);
                    }
                    return true;
                }
                return false;
            }
            MouseEventKind::Moved => {
                let next_hover = tv
                    .actions
                    .iter()
                    .find(|(rect, _)| rect_contains(*rect, col, row))
                    .map(|(_, act)| HoverTarget::TreeAction(*act))
                    .unwrap_or(HoverTarget::None);
                if next_hover != self.hover {
                    self.hover = next_hover;
                    return true;
                }
                return false;
            }
            MouseEventKind::Down(MouseButton::Left) => {}
            _ => return false,
        }

        // 3. 左键点击滚动条进入拖拽定位态
        if rect_contains(tv.list_scrollbar, col, row)
            && let Some(v) = &mut self.tree_viewer
        {
            v.dragging_list_scrollbar = true;
            v.scroll_list_to_bar_row(tv.list_scrollbar, row);
            return true;
        }
        if rect_contains(tv.preview_scrollbar, col, row)
            && let Some(v) = &mut self.tree_viewer
        {
            v.dragging_preview_scrollbar = true;
            v.scroll_preview_to_bar_row(tv.preview_scrollbar, row);
            return true;
        }

        // 4. 左键点击顶栏/工具栏/详情栏可交互按钮
        if let Some((_, act)) = tv
            .actions
            .iter()
            .find(|(rect, _)| rect_contains(*rect, col, row))
        {
            match *act {
                TreeViewerAction::Close => {
                    self.tree_viewer = None;
                }
                TreeViewerAction::SelectFilter(mode) => {
                    if let Some(v) = &mut self.tree_viewer {
                        v.set_filter(mode);
                    }
                }
                TreeViewerAction::ToggleSearch => {
                    if let Some(v) = &mut self.tree_viewer {
                        v.search_mode = !v.search_mode;
                    }
                }
                TreeViewerAction::Refresh => {
                    self.refresh_session_tree_viewer();
                }
                TreeViewerAction::FocusActive => {
                    if let Some(v) = &mut self.tree_viewer {
                        v.focus_active_leaf();
                    }
                }
                TreeViewerAction::JumpBranch => {
                    self.jump_to_selected_tree_node();
                }
                TreeViewerAction::ForkBranch => {
                    self.fork_from_selected_tree_node();
                }
                TreeViewerAction::ToggleSelectedToolGroup => {
                    if let Some(v) = &mut self.tree_viewer {
                        v.toggle_selected_tool_group();
                    }
                }
                TreeViewerAction::ToggleAllTools => {
                    if let Some(v) = &mut self.tree_viewer {
                        v.toggle_all_tool_groups();
                    }
                }
            }
            return true;
        }

        // 5. 左键点击左侧树节点行：首次点击聚焦预览，再次点击同一高亮节点直接跳转分支
        if let Some((_, visible_idx)) = tv
            .items
            .iter()
            .find(|(rect, _)| rect_contains(*rect, col, row))
        {
            let already_selected = self
                .tree_viewer
                .as_ref()
                .is_some_and(|v| v.selected_idx == *visible_idx);
            let item_group_id = self
                .tree_viewer
                .as_ref()
                .and_then(|v| v.visible_rows.get(*visible_idx))
                .and_then(|row| row.tool_group.as_ref().map(|g| g.group_id.clone()));
            if already_selected {
                if let Some(group_id) = item_group_id {
                    if let Some(v) = &mut self.tree_viewer {
                        v.toggle_tool_group(&group_id);
                    }
                } else {
                    self.jump_to_selected_tree_node();
                }
            } else if let Some(v) = &mut self.tree_viewer {
                v.select_index(*visible_idx);
            }
            return true;
        }
        false
    }
}
