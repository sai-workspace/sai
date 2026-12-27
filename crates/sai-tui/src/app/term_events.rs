//! 【终端事件】【统一输入与窗口焦点分发】
//! 集中处理终端原始事件（按键、粘贴、鼠标、尺寸变更与窗口焦点切换），
//! 保证启动探针回放与主事件循环行为完全一致，并在终端失焦时同步驱动输入框降暗与隐藏光标。

use crossterm::event::{Event, KeyCode, KeyEventKind, MouseEventKind};

use crate::ui::HoverTarget;

use super::App;

impl App {
    /// 【终端事件】【更新窗口焦点】同步宿主终端窗口/窗格的聚焦状态，失焦时清理悬停高亮。
    ///
    /// 参数:
    /// - `focused`: 终端当前是否持有输入焦点
    ///
    /// 返回:
    /// - 焦点状态或悬停状态发生变化（需要触发重绘）时返回 `true`
    pub fn set_terminal_focused(&mut self, focused: bool) -> bool {
        let mut changed = self.terminal_focused != focused;
        self.terminal_focused = focused;
        if !focused {
            self.input_scroll_grab = None;
        }
        if !focused && self.hover != HoverTarget::None {
            self.hover = HoverTarget::None;
            changed = true;
        }
        changed
    }

    /// 【划词复制】【批量输入】判断处理 next 前是否需要绘制新视口，防止同一批次的滚轮和松开共用旧快照。
    pub fn needs_selection_frame(&self, next: &Event) -> bool {
        use crate::ui::selection::Region;
        use crossterm::event::MouseButton;

        if !self.dragging
            || !matches!(next, Event::Mouse(m) if m.kind == MouseEventKind::Up(MouseButton::Left))
        {
            return false;
        }
        match self.selection.map(|s| s.region) {
            Some(Region::Body) => {
                self.child_tabs
                    .current()
                    .map_or(self.scroll, |tab| tab.scroll)
                    != self.last_hits.body_scroll
            }
            Some(Region::Sidebar) => self.sidebar_scroll != self.last_hits.sidebar.viewport.first,
            _ => false,
        }
    }

    /// 【终端事件】【分发原始事件】处理单条 `crossterm::event::Event` 并返回是否需要重绘。
    ///
    /// 参数:
    /// - `ev`: 终端读取线程或启动探针回放产出的事件
    /// - `has_more_queued_keys`: 同批次后续是否仍有待处理按键（供无括号粘贴检测使用）
    ///
    /// 返回:
    /// - 界面状态变化需要重绘时返回 `true`，无需重绘返回 `false`
    pub fn handle_terminal_event(&mut self, ev: &Event, has_more_queued_keys: bool) -> bool {
        match ev {
            Event::FocusLost => self.set_terminal_focused(false),
            Event::FocusGained => self.set_terminal_focused(true),
            Event::Key(key) => {
                // 1. 忽略 Release 与裸修饰键事件，避免 Kitty 键盘增强协议下每次按键触发双倍重绘
                if key.kind == KeyEventKind::Release || matches!(key.code, KeyCode::Modifier(_)) {
                    return false;
                }
                // 2. 收到有效按键说明终端已重新持有键盘焦点，兜底纠正缺失 FocusGained 的终端环境
                self.set_terminal_focused(true);
                self.handle_key_queued(*key, has_more_queued_keys);
                true
            }
            Event::Paste(text) => {
                // 3. 粘贴内容仅会送达聚焦终端，同步恢复焦点状态
                self.set_terminal_focused(true);
                self.handle_paste(text.clone());
                true
            }
            Event::Mouse(mouse) => {
                // 4. 仅左/右/中键按下可视为重新激活窗口；非聚焦态的悬停移动与滚轮不得误恢复焦点
                let focus_changed = if matches!(mouse.kind, MouseEventKind::Down(_)) {
                    self.set_terminal_focused(true)
                } else {
                    false
                };
                self.handle_mouse(*mouse) || focus_changed
            }
            Event::Resize(_, _) => true,
        }
    }
}
