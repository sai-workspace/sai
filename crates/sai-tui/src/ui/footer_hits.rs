//! 底部状态栏可交互芯片类型与命中热区定义（打通首页配置行与对话态底栏交互一致性）。

use ratatui::layout::Rect;

/// 底部状态栏左侧可点击配置芯片枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FooterChip {
    Model,
    Effort,
    Mode,
    QueueMode,
    Queue,
    Goal,
    PersonalInbox,
    PersonalBots,
}

/// 底部单行状态栏全部鼠标命中热区快照。
#[derive(Debug, Clone, Default)]
pub struct FooterHits {
    pub usage_cell: Rect,
    pub model: Rect,
    pub effort: Rect,
    pub mode: Rect,
    pub queue_mode: Rect,
    pub queue: Rect,
    pub goal: Rect,
    pub personal_inbox: Rect,
    pub personal_bots: Rect,
}

impl FooterHits {
    /// 根据屏幕坐标命中左侧可点击芯片（不含右侧 `usage_cell`）。
    ///
    /// 参数:
    /// - `col`: 鼠标列坐标
    /// - `row`: 鼠标行坐标
    ///
    /// 返回:
    /// - 命中时返回对应 `FooterChip`，否则返回 `None`
    pub fn hit_chip(&self, col: u16, row: u16) -> Option<FooterChip> {
        let contains = |r: Rect| {
            r.width > 0
                && r.height > 0
                && col >= r.x
                && col < r.right()
                && row >= r.y
                && row < r.bottom()
        };
        if contains(self.model) {
            Some(FooterChip::Model)
        } else if contains(self.effort) {
            Some(FooterChip::Effort)
        } else if contains(self.mode) {
            Some(FooterChip::Mode)
        } else if contains(self.queue_mode) {
            Some(FooterChip::QueueMode)
        } else if contains(self.queue) {
            Some(FooterChip::Queue)
        } else if contains(self.goal) {
            Some(FooterChip::Goal)
        } else if contains(self.personal_bots) {
            Some(FooterChip::PersonalBots)
        } else if contains(self.personal_inbox) {
            Some(FooterChip::PersonalInbox)
        } else {
            None
        }
    }
}
