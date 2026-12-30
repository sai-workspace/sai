//! 【本地终端】【输入模式】为每个会话保留独立的交互式 Shell，不改写对话草稿与消息队列。

mod commands;
mod keys;
mod process;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::time::{Duration, Instant};

use alacritty_terminal::grid::Scroll;
use alacritty_terminal::term::TermMode;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind};

use super::App;
use super::mouse::rect_contains;
use crate::i18n::t;
pub(crate) use process::Shell;

impl App {
    /// 【本地终端】【可用范围】无参数，返回主会话是否持有输入区，供鼠标和快捷键共同判断。
    fn shell_available(&self) -> bool {
        self.child_tabs.active.is_none() && self.permission.is_none() && self.elicitation.is_none()
    }

    /// 【本地终端】【显示状态】返回主输入区当前显示的 Shell，子标签与审批、提问抽屉优先，无参数。
    pub(super) fn visible_shell(&self) -> Option<&Shell> {
        self.shell
            .as_ref()
            .filter(|shell| shell.visible && self.shell_available())
    }

    /// 【本地终端】【刷新调度】根据上次刷新时间 last_draw 合并高频输出，收到前台终端更新后返回。
    pub(crate) async fn wait_for_shell(&self, last_draw: Instant) {
        let Some(shell) = self.visible_shell() else {
            return std::future::pending().await;
        };
        let interval = Duration::from_millis(32);
        if let Some(delay) = interval.checked_sub(last_draw.elapsed()) {
            tokio::time::sleep(delay).await;
        }
        shell.changed().await;
    }

    /// 【本地终端】【退出处理】释放已结束的前台 Shell，返回是否需要恢复对话输入框，无参数。
    pub(super) fn reap_shell(&mut self) -> bool {
        if self.shell.as_ref().is_some_and(Shell::exited) {
            let visible = self.shell.take().is_some_and(|shell| shell.visible);
            if visible {
                self.reset_input_scrollbar();
                self.selection = None;
                self.dragging = false;
                self.toast(t(self.tool_labels, "Shell 已退出", "Shell exited"), false);
            }
            return visible;
        }
        false
    }

    /// 【本地终端】【切换模式】首次进入时以会话目录创建进程，再次进入时复用原进程，无参数和返回值。
    pub(super) fn toggle_shell(&mut self) {
        if !self.shell_available() {
            return;
        }
        self.hover = crate::ui::HoverTarget::None;
        self.last_hits.shell_toggle = Default::default();
        self.reset_input_scrollbar();
        self.selection = None;
        self.dragging = false;
        self.windows_paste.reset();
        if self.reap_shell() {
            return;
        }
        if let Some(shell) = &mut self.shell {
            shell.visible = !shell.visible;
            return;
        }
        let area = self.last_hits.input_area;
        let cols = if area.width > 5 { area.width - 4 } else { 80 };
        let config = self.shell_config();
        match Shell::start(Path::new(&self.cwd), cols, 8, &config) {
            Ok(shell) => self.shell = Some(shell),
            Err(err) => {
                let msg = t(self.tool_labels, "无法启动 Shell", "Could not start shell");
                self.toast(format!("{msg}: {err}"), true);
            }
        }
    }

    /// 【本地终端】【按键分发】处理切换键和 Shell 输入 key，返回是否应终止后续聊天按键处理。
    pub(super) fn handle_shell_key(&mut self, key: KeyEvent) -> bool {
        if !self.shell_available() {
            return false;
        }
        // 1. 仅首次按下触发切换，长按产生的重复事件也不能写入输入框
        if keys::is_toggle(key) {
            if key.kind == KeyEventKind::Press {
                self.toggle_shell();
            }
            return true;
        }
        let Some(shell) = self.visible_shell() else {
            return false;
        };
        // 2. 普通屏幕支持翻页回看，备用屏幕中的程序自行处理翻页键
        let mode = shell.mode();
        match key.code {
            KeyCode::PageUp | KeyCode::PageDown
                if key.modifiers == KeyModifiers::SHIFT
                    || (key.modifiers.is_empty() && !mode.contains(TermMode::ALT_SCREEN)) =>
            {
                shell.scroll(if key.code == KeyCode::PageUp {
                    Scroll::PageUp
                } else {
                    Scroll::PageDown
                });
            }
            _ => shell.write(keys::encode(key, mode)),
        }
        self.selection = None;
        self.dragging = false;
        true
    }

    /// 【本地终端】【粘贴分发】将 text 送到可见终端，返回是否已消费粘贴事件。
    pub(super) fn paste_shell(&self, text: &str) -> bool {
        if let Some(shell) = self.visible_shell() {
            shell.write(keys::paste(text, shell.mode()));
            return true;
        }
        false
    }

    /// 【本地终端】【滚轮分发】仅消费落在当前终端内的滚轮事件 mouse，返回是否需要重绘。
    pub(super) fn scroll_shell(&self, mouse: MouseEvent) -> bool {
        let delta = match mouse.kind {
            MouseEventKind::ScrollUp => 3,
            MouseEventKind::ScrollDown => -3,
            _ => return false,
        };
        if let Some(shell) = self.visible_shell()
            && rect_contains(self.last_hits.input_area, mouse.column, mouse.row)
        {
            shell.scroll(Scroll::Delta(delta));
            return true;
        }
        false
    }
}
