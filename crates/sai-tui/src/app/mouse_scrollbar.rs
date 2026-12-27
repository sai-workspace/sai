//! 【终端交互】【滚动条】分别处理输入区与聊天正文的鼠标定位，独立维护两处的浏览位置。

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

use super::App;
use super::mouse::rect_contains;
use crate::ui::HoverTarget;

impl App {
    /// 【输入框】【切换视图】无参数，清除旧输入区的抓取偏移和滚动条热区，无返回值。
    pub(super) fn reset_input_scrollbar(&mut self) {
        self.input_scroll_grab = None;
        self.last_hits.input_scrollbar = None;
    }

    /// 【输入框】【滚动分发】处理输入区 mouse 事件，返回是否消费，未命中时保留正文滚动和文本选择行为。
    pub(super) fn handle_input_scrollbar(&mut self, mouse: MouseEvent) -> bool {
        use MouseButton::Left;
        use MouseEventKind::{Down, Drag, ScrollDown, ScrollUp, Up};

        if matches!(mouse.kind, Down(Left)) {
            self.input_scroll_grab = None;
        }
        let Some(bar) = self.last_hits.input_scrollbar else {
            self.input_scroll_grab = None;
            return false;
        };
        let (column, row) = (mouse.column, mouse.row);
        let text = self.last_hits.input_text_area;
        let on_bar = rect_contains(bar.area, column, row);
        let grab = match mouse.kind {
            // 1. 【输入框】【按下轨道】只接管实际绘制的单列滚动条，不进入选区或正文拖动
            Down(Left) if on_bar => {
                self.selection = None;
                self.dragging = false;
                self.dragging_scrollbar = false;
                self.dragging_sidebar = false;
                self.hover = HoverTarget::None;
                let offset = bar.grab_offset(row);
                self.input_scroll_grab = Some(offset);
                offset
            }
            // 2. 【输入框】【拖动滑块】离开输入区后仍由原滑块接收拖动和松开事件
            Drag(Left) | Up(Left) => {
                let Some(offset) = self.input_scroll_grab else {
                    return false;
                };
                if matches!(mouse.kind, Up(Left)) {
                    self.input_scroll_grab = None;
                }
                offset
            }
            // 3. 【输入框】【草稿滚轮】终端滚轮由 Shell 处理，草稿按本次事件之前的实际位置累加
            ScrollUp | ScrollDown if on_bar || rect_contains(text, column, row) => {
                let delta = if mouse.kind == ScrollUp { -3 } else { 3 };
                self.hover = HoverTarget::None;
                let editor = self
                    .child_tabs
                    .current_mut()
                    .map_or(&mut self.editor, |tab| &mut tab.editor);
                editor.scroll_viewport(text.width, text.height, |first| {
                    first.saturating_add_signed(delta)
                });
                return true;
            }
            _ => return false,
        };
        let first = bar.first_at(row, grab);
        if let Some(shell) = self.visible_shell() {
            shell.scroll_to(first, bar.max_scroll);
        } else {
            let editor = self
                .child_tabs
                .current_mut()
                .map_or(&mut self.editor, |tab| &mut tab.editor);
            editor.scroll_viewport(text.width, text.height, |_| first);
        }
        true
    }

    /// 【对话正文】【回到底部】无参数，跳转到最新一行并恢复自动跟随，无返回值。
    pub(super) fn jump_to_bottom(&mut self) {
        let max_scroll = self
            .last_hits
            .total_body_rows
            .saturating_sub(self.last_hits.visible_body_rows);
        self.scroll = max_scroll;
        self.auto_follow = true;
    }

    /// 【对话正文】【滚动定位】将屏幕行 row 换算为正文首行，到达底部时恢复跟随，无返回值。
    pub(super) fn scroll_to_scrollbar_row(&mut self, row: u16) {
        let bar = self.last_hits.scrollbar;
        if bar.height == 0 {
            return;
        }
        let max_scroll = self
            .last_hits
            .total_body_rows
            .saturating_sub(self.last_hits.visible_body_rows);
        if max_scroll == 0 {
            self.scroll = 0;
            self.auto_follow = true;
            return;
        }
        let clamped = row.clamp(bar.y, bar.bottom().saturating_sub(1));
        let rel = clamped.saturating_sub(bar.y) as f64;
        let span = bar.height.saturating_sub(1).max(1) as f64;
        let target = ((rel / span) * max_scroll as f64).round() as usize;
        self.scroll = target.min(max_scroll);
        self.auto_follow = self.scroll >= max_scroll;
    }

    /// 【对话正文】【向上滚动】向上移动 lines 行，暂停自动跟随，无返回值。
    pub(super) fn scroll_up(&mut self, lines: usize) {
        self.auto_follow = false;
        self.scroll = self.scroll.saturating_sub(lines);
    }

    /// 【对话正文】【向下滚动】向下移动 lines 行，到达底部时恢复跟随，无返回值。
    pub(super) fn scroll_down(&mut self, lines: usize) {
        let max_scroll = self
            .last_hits
            .total_body_rows
            .saturating_sub(self.last_hits.visible_body_rows);
        self.scroll = (self.scroll + lines).min(max_scroll);
        if self.scroll >= max_scroll {
            self.auto_follow = true;
        }
    }
}
