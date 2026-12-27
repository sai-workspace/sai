//! 【终端界面】【滚动条】绘制和鼠标定位共用同一帧的轨道、滑块和文档范围。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::theme;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Scrollbar {
    pub area: Rect,
    pub max_scroll: usize,
    first: usize,
    thumb: Rect,
}

impl Scrollbar {
    /// 【终端界面】【测量滚动条】按轨道 area、总行数 total、可见行数 visible 和首行 first 返回布局，未溢出时返回空值。
    pub(super) fn new(area: Rect, total: usize, visible: usize, first: usize) -> Option<Self> {
        if area.is_empty() || total <= visible {
            return None;
        }
        let max_scroll = total - visible;
        let first = first.min(max_scroll);
        let height = usize::from(area.height);
        let size = (visible * height / total).clamp(1, height);
        let top = first * (height - size) / max_scroll;
        let thumb = Rect::new(area.x, area.y + top as u16, area.width, size as u16);
        Some(Self {
            area,
            max_scroll,
            first,
            thumb,
        })
    }

    /// 【终端界面】【抓取滑块】根据按下行 row 返回鼠标在滑块内的偏移，点击轨道时将滑块中心移到该行。
    pub(crate) fn grab_offset(self, row: u16) -> u16 {
        if (self.thumb.y..self.thumb.bottom()).contains(&row) {
            row - self.thumb.y
        } else {
            self.thumb.height / 2
        }
    }

    /// 【终端界面】【定位滚动条】根据屏幕行 row 和抓取偏移 grab 返回文档首行，拖出轨道时定位到首尾。
    pub(crate) fn first_at(self, row: u16, grab: u16) -> usize {
        if row < self.area.y {
            return 0;
        }
        if row >= self.area.bottom() {
            return self.max_scroll;
        }
        let travel = self.area.height - self.thumb.height;
        let top = (row - self.area.y).saturating_sub(grab).min(travel);
        // 1. 多行内容可能映射到同一格，单击滑块时保留原有精确位置
        if top == self.thumb.y - self.area.y {
            return self.first;
        }
        // 2. 绘制向下取整，反算时向上取整，保证重绘后滑块仍位于目标格
        (usize::from(top) * self.max_scroll).div_ceil(usize::from(travel))
    }

    /// 【终端界面】【绘制滚动条】将当前布局绘制到 frame，highlighted 表示强调，muted 表示失焦，无返回值。
    pub(super) fn draw(self, frame: &mut Frame, highlighted: bool, muted: bool) {
        let (thumb_style, track_style) = if muted {
            let dimmed = theme::faint().add_modifier(Modifier::DIM);
            (dimmed, dimmed)
        } else if highlighted {
            (theme::accent_bold(), theme::faint())
        } else {
            (theme::dim(), theme::faint())
        };
        let lines: Vec<Line<'static>> = (self.area.y..self.area.bottom())
            .map(|row| {
                if (self.thumb.y..self.thumb.bottom()).contains(&row) {
                    Line::styled("┃", thumb_style)
                } else {
                    Line::styled("│", track_style)
                }
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), self.area);
    }
}
