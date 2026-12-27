//! 【用量统计】【页面交互】单独管理本机用量的异步读取、图表选择、滚动和命中区域。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use sai_core::usage_stats::{Period, Report, UsageLoader};

use super::{App, mouse::rect_contains};
use crate::ui::HoverTarget;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Back,
    Refresh,
    Quota,
    Details,
    Period(Period),
    Bucket(usize),
    Scroll(isize),
}

#[derive(Debug, Default)]
pub(crate) struct StatsState {
    pub loader: UsageLoader,
    pub period: Period,
    pub selected: Option<usize>,
    pub details: bool,
    pub hover: Option<Action>,
    pub hits: Vec<(Rect, Action)>,
    pub scroll: usize,
    pub max_scroll: usize,
    pub visible: usize,
    pub reveal_chart: bool,
    pub reveal_details: bool,
}

impl StatsState {
    /// 【用量统计】【当前结果】无参数，返回当前时间范围的报表，首次加载完成前为空。
    pub fn report(&self) -> Option<&Report> {
        self.loader.snapshot.as_ref().map(|s| s.report(self.period))
    }

    /// 【用量统计】【接收结果】无参数，返回是否需要重绘。仅在换用新快照后清除旧时段的选择。
    pub(super) fn poll(&mut self) -> bool {
        if !self.loader.poll() {
            return false;
        }
        if !self.loader.failed {
            self.selected = None;
            self.hover = None;
        }
        true
    }

    /// 【用量统计】【浏览柱图】按方向 delta 选择相邻时段，并在下次绘制时显示对应读数，无返回值。
    fn step_bucket(&mut self, delta: isize) {
        let Some(report) = self.report().filter(|r| r.totals.calls > 0) else {
            return;
        };
        let last = report.series.len().saturating_sub(1);
        self.selected = Some(self.selected.map_or_else(
            || if delta < 0 { last } else { 0 },
            |idx| idx.saturating_add_signed(delta).min(last),
        ));
        self.reveal_chart = true;
    }
}

impl App {
    /// 【用量统计】【进入页面】无参数，保留对话位置、草稿和终端，只读取本机内置会话，无返回值。
    pub(super) fn open_usage_stats(&mut self) {
        self.usage_modal = None;
        self.hover = HoverTarget::None;
        self.dragging = false;
        self.dragging_scrollbar = false;
        self.dragging_sidebar = false;
        self.usage_page = Some(Box::default());
        self.refresh_stats();
    }

    /// 【用量统计】【刷新历史】按启动配置定位本地目录，后台任务由终端定时器接收，无参数和返回值。
    fn refresh_stats(&mut self) {
        let root = self
            .primary_host
            .builtin_launch
            .sessions_dir
            .clone()
            .unwrap_or_else(crate::paths::kernel_sessions_dir);
        if let Some(stats) = &mut self.usage_page {
            stats.loader.refresh(root, || {});
        }
    }

    /// 【用量统计】【加载状态】无参数，返回本地查询是否需要短间隔唤醒。
    pub(super) fn stats_loading(&self) -> bool {
        self.usage_page.as_ref().is_some_and(|s| s.loader.loading())
    }

    /// 【用量统计】【键盘操作】把按键 key 交给当前页面，未绑定的按键也不传入对话，无返回值。
    pub(super) fn handle_stats_key(&mut self, key: KeyEvent) {
        let Some(stats) = &mut self.usage_page else {
            return;
        };
        stats.hover = None;
        let step = stats.visible.saturating_sub(1).max(1) as isize;
        let action = match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'Q') => Action::Back,
            KeyCode::Left | KeyCode::BackTab => Action::Period(stats.period.step(-1)),
            KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => {
                Action::Period(stats.period.step(-1))
            }
            KeyCode::Right | KeyCode::Tab => Action::Period(stats.period.step(1)),
            KeyCode::Char(c @ '1'..='4') => {
                Action::Period(Period::OPTIONS[(c as u8 - b'1') as usize])
            }
            KeyCode::Char('[' | ']') => {
                stats.step_bucket(if key.code == KeyCode::Char('[') {
                    -1
                } else {
                    1
                });
                return;
            }
            KeyCode::Char('r' | 'R') => Action::Refresh,
            KeyCode::Char('s' | 'S') => Action::Quota,
            KeyCode::Char('d' | 'D') => Action::Details,
            KeyCode::Up | KeyCode::Char('k') => Action::Scroll(-1),
            KeyCode::Down | KeyCode::Char('j') => Action::Scroll(1),
            KeyCode::PageUp => Action::Scroll(-step),
            KeyCode::PageDown => Action::Scroll(step),
            KeyCode::Home => Action::Scroll(isize::MIN),
            KeyCode::End => Action::Scroll(isize::MAX),
            _ => return,
        };
        self.apply_stats_action(action);
    }

    /// 【用量统计】【鼠标操作】在最近一次绘制的页面内处理 mouse，返回是否需要重绘。
    pub(super) fn handle_stats_mouse(&mut self, mouse: MouseEvent) -> bool {
        let Some(stats) = &mut self.usage_page else {
            return false;
        };
        let hit = stats
            .hits
            .iter()
            .find(|(r, _)| rect_contains(*r, mouse.column, mouse.row))
            .map(|(_, a)| *a);
        let action = match mouse.kind {
            MouseEventKind::ScrollUp => Action::Scroll(-3),
            MouseEventKind::ScrollDown => Action::Scroll(3),
            MouseEventKind::Moved => {
                let changed = stats.hover != hit;
                stats.hover = hit;
                return changed;
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(action) = hit else { return false };
                action
            }
            _ => return false,
        };
        self.apply_stats_action(action);
        true
    }

    /// 【用量统计】【页面操作】执行键盘或鼠标传入的 action，离开页面时释放扫描接收端，无返回值。
    fn apply_stats_action(&mut self, action: Action) {
        let Some(stats) = &mut self.usage_page else {
            return;
        };
        stats.hover = None;
        match action {
            Action::Back => self.usage_page = None,
            Action::Quota => self.open_usage_modal(false),
            Action::Refresh => self.refresh_stats(),
            Action::Period(period) => {
                stats.period = period;
                stats.selected = None;
                stats.scroll = 0;
                stats.reveal_details = false;
            }
            Action::Bucket(idx) => {
                stats.selected = (stats.selected != Some(idx)).then_some(idx);
                stats.reveal_chart = stats.selected.is_some();
            }
            Action::Details => {
                stats.details = !stats.details;
                stats.reveal_details = stats.details;
            }
            Action::Scroll(delta) => {
                stats.scroll = stats
                    .scroll
                    .saturating_add_signed(delta)
                    .min(stats.max_scroll)
            }
        }
    }
}
