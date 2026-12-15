//! 【终端】【消息速览】处理独立显示偏好与右侧刻度的鼠标交互。

use super::{App, mouse::rect_contains};
use crate::{i18n::t, ui::HoverTarget};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

impl App {
    /// 【终端】【设置速览】按 arg 开关右侧轮次刻度，空参数切换状态，保存本项偏好。
    pub(super) fn set_message_overview(&mut self, arg: &str) {
        let enabled = match arg.trim().to_ascii_lowercase().as_str() {
            "" | "toggle" => !self.show_message_overview,
            "on" => true,
            "off" => false,
            _ => {
                self.toast(
                    t(
                        self.tool_labels,
                        "用法 /overview [on|off]",
                        "Usage /overview [on|off]",
                    ),
                    true,
                );
                return;
            }
        };
        self.show_message_overview = enabled;
        self.hover = HoverTarget::None;
        self.save_display_pref(|prefs| prefs.show_message_overview = enabled);
        self.toast(
            if enabled {
                t(
                    self.tool_labels,
                    "已开启消息速览，悬停预览，点击跳转",
                    "Overview on · Hover to preview, click to jump",
                )
            } else {
                t(self.tool_labels, "已关闭消息速览", "Overview off")
            },
            false,
        );
    }

    /// 【终端】【跳转消息】按当前帧的消息编号 entry 定位主会话或当前子标签，保留其他标签的阅读位置。
    pub(super) fn jump_to_message(&mut self, entry: u64) {
        let Some(&target) = self.last_hits.entry_starts.get(&entry) else {
            return;
        };
        if let Some(tab) = self.child_tabs.current_mut() {
            tab.follow = false;
            tab.scroll = target;
        } else {
            self.auto_follow = false;
            self.scroll = target;
        }
        self.hover = HoverTarget::None;
        self.selection = None;
    }

    /// 【终端】【速览交互】处理刻度区域的 mouse 事件，返回重绘标记，未命中则交给正文。
    pub(super) fn handle_overview_mouse(&mut self, mouse: MouseEvent) -> Option<bool> {
        let hits = &self.last_hits.overview;
        let row = mouse.row;
        if !self.show_message_overview
            || self.dragging
            || self.dragging_scrollbar
            || !rect_contains(hits.area, mouse.column, row)
        {
            return None;
        }
        let mut first = match self.hover {
            HoverTarget::Overview { first, .. } => first,
            _ => hits.first,
        };
        // 1. 仅移动速览窗口，正文和原有侧栏保持原位
        match mouse.kind {
            MouseEventKind::ScrollUp => first = first.saturating_sub(1),
            MouseEventKind::ScrollDown => {
                first = (first + 1).min(hits.total.saturating_sub(hits.ticks.len()))
            }
            MouseEventKind::Up(MouseButton::Left) => {
                // 2. 与顶部消息列表共用定位逻辑，忽略刻度间的空行
                if let Some(tick) = hits.ticks.iter().find(|tick| tick.row == row) {
                    self.jump_to_message(tick.entry);
                }
                return Some(true);
            }
            MouseEventKind::Moved | MouseEventKind::Down(MouseButton::Left) => {}
            _ => return None,
        }
        let next = HoverTarget::Overview { row, first };
        let changed = self.hover != next;
        self.hover = next;
        Some(changed)
    }
}
