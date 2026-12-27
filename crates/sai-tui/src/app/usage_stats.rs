//! 【用量统计】【终端交互】复用额度面板的滚动、焦点和遮罩，独立管理本地历史查询。

use crossterm::event::KeyCode;
use sai_core::usage_stats::{Period, Report, UsageLoader};

use super::{App, UsageModalState};
use crate::ui::OverlayFooterAction as Action;

#[derive(Debug, Default)]
pub struct StatsState {
    pub loader: UsageLoader,
    pub period: Period,
    pub selected: Option<usize>,
}

impl StatsState {
    /// 【用量统计】【当前结果】无参数，返回当前时间范围的报表，首次加载完成前为空。
    pub fn report(&self) -> Option<&Report> {
        self.loader.snapshot.as_ref().map(|s| s.report(self.period))
    }

    /// 【用量统计】【浏览柱图】按方向 delta 选择相邻时段，无返回值。
    fn step_bucket(&mut self, delta: isize) {
        let Some(report) = self.report() else {
            return;
        };
        let last = report.series.len().saturating_sub(1);
        self.selected = Some(self.selected.map_or_else(
            || if delta < 0 { last } else { 0 },
            |idx| idx.saturating_add_signed(delta).min(last),
        ));
    }
}

impl App {
    /// 【用量统计】【打开面板】无参数，直接读取内置会话，不触发外部账号查询，无返回值。
    pub(super) fn open_usage_stats(&mut self) {
        self.usage_modal = Some(UsageModalState {
            stats: Some(Box::default()),
            ..Default::default()
        });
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
        if let Some(stats) = self.usage_modal.as_mut().and_then(|m| m.stats.as_mut()) {
            stats.selected = None;
            stats.loader.refresh(root, || {});
        }
    }

    /// 【用量统计】【加载状态】无参数，返回本地查询是否需要短间隔唤醒。
    pub(super) fn stats_loading(&self) -> bool {
        self.usage_modal
            .as_ref()
            .and_then(|m| m.stats.as_ref())
            .is_some_and(|s| s.loader.loading())
    }

    /// 【用量统计】【区分视图】无参数，返回当前是否展示账号额度。
    pub(super) fn showing_quota(&self) -> bool {
        self.usage_modal.as_ref().is_some_and(|m| m.stats.is_none())
    }

    /// 【用量统计】【键盘操作】把 code 映射到与鼠标一致的动作，返回是否已处理，保留共用翻页和退出键。
    pub(super) fn handle_stats_key(&mut self, code: KeyCode) -> bool {
        if matches!(code, KeyCode::Char('s' | 'S')) {
            return self.handle_stats_action(Action::UsageSwitch);
        }
        let Some(stats) = self.usage_modal.as_mut().and_then(|m| m.stats.as_mut()) else {
            return false;
        };
        let period = match code {
            KeyCode::Left | KeyCode::BackTab => stats.period.step(-1),
            KeyCode::Right | KeyCode::Tab => stats.period.step(1),
            KeyCode::Char(c @ '1'..='4') => Period::OPTIONS[(c as u8 - b'1') as usize],
            KeyCode::Char('[' | ']') => {
                stats.step_bucket(if code == KeyCode::Char('[') { -1 } else { 1 });
                return true;
            }
            KeyCode::Char('r' | 'R') => return self.handle_stats_action(Action::Refresh),
            KeyCode::Char('c' | 'C') => return true,
            _ => return false,
        };
        self.handle_stats_action(Action::UsagePeriod(period))
    }

    /// 【用量统计】【面板操作】处理 action 并返回是否消费，切换时间范围后滚动回顶部。
    pub(super) fn handle_stats_action(&mut self, action: Action) -> bool {
        if action == Action::UsageSwitch {
            if self.showing_quota() {
                self.open_usage_stats();
            } else {
                self.open_usage_modal(false);
            }
            return true;
        }
        let Some(modal) = self.usage_modal.as_mut() else {
            return false;
        };
        let Some(stats) = modal.stats.as_mut() else {
            return false;
        };
        match action {
            Action::UsagePeriod(period) => {
                stats.period = period;
                stats.selected = None;
                modal.scroll = 0;
            }
            Action::UsageBucket(idx) => {
                stats.selected = (stats.selected != Some(idx)).then_some(idx)
            }
            Action::Refresh => self.refresh_stats(),
            _ => return false,
        }
        true
    }
}
