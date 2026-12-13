//! 【个人助手】【点击区域】用渲染时的坐标记录可见操作。

use crossterm::event::KeyCode;
use ratatui::layout::Rect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Key(KeyCode),
    Select(usize),
    Answer(usize),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PersonalHubHits {
    pub targets: Vec<(Rect, Action)>,
    pub list: Rect,
    pub detail: Rect,
    pub max_scroll: usize,
    pub cursor: Option<(u16, u16)>,
    pub revision: u64,
}

impl PersonalHubHits {
    /// 【个人助手】【点击区域】返回终端坐标 x、y 对应的可见动作
    pub fn at(&self, x: u16, y: u16) -> Option<Action> {
        self.targets
            .iter()
            .find(|(rect, _)| rect.contains((x, y).into()))
            .map(|t| t.1)
    }
}
