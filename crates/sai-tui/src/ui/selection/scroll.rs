//! 【划词复制】【跨屏选区】起点和松开后的终点绑定内容行，拖动中的终点跟随鼠标。

use ratatui::layout::Rect;
use ratatui::text::Line;

use super::{RowCopyMeta, TextSelection};
use crate::ui::rows::RenderRow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Region {
    Body,
    Sidebar,
    Screen,
}

/// 可滚动区域的可见矩形和首行在内容中的下标。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Viewport {
    pub area: Rect,
    pub first: usize,
}

/// 先按内容行再按屏幕列排序，长会话的行号不受终端坐标上限约束。
type Point = (usize, u16);

impl Viewport {
    /// 【划词复制】【坐标转换】将屏幕位置 (x, y) 限定到当前视口，返回内容位置。
    fn point(self, (x, y): (u16, u16)) -> Point {
        let offset = y
            .saturating_sub(self.area.y)
            .min(self.area.height.saturating_sub(1));
        let col = if y < self.area.y {
            self.area.x
        } else if y >= self.area.bottom() {
            self.area.right().saturating_sub(1)
        } else {
            x
        };
        (self.first + usize::from(offset), col)
    }

    /// 【划词复制】【可见范围】无参数，返回可见内容行的右开边界。
    fn end(self) -> usize {
        self.first + usize::from(self.area.height)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Selection {
    pub zone: Rect,
    pub region: Region,
    anchor: Point,
    pointer: (u16, u16),
    released: Option<Point>,
}

impl From<TextSelection> for Selection {
    /// 【划词复制】【屏幕选区】把静态选区 sel 转成固定在原屏幕区域的选区。
    fn from(sel: TextSelection) -> Self {
        let view = Viewport {
            area: sel.zone,
            first: 0,
        };
        let mut selection = Self::begin(Region::Screen, view, sel.anchor);
        selection.release(view, sel.head);
        selection
    }
}

impl Selection {
    /// 【划词复制】【按下】根据起始区域 region、视口 view 和鼠标位置 pointer 返回新选区。
    pub fn begin(region: Region, view: Viewport, pointer: (u16, u16)) -> Self {
        Self {
            zone: view.area,
            region,
            anchor: view.point(pointer),
            pointer,
            released: None,
        }
    }

    /// 【划词复制】【拖动】更新按住左键时的屏幕位置 pointer，返回是否发生移动。
    pub fn drag(&mut self, pointer: (u16, u16)) -> bool {
        if self.released.is_some() || self.pointer == pointer {
            return false;
        }
        self.pointer = pointer;
        true
    }

    /// 【划词复制】【按键状态】无参数，返回左键是否仍按住。
    pub fn pressed(self) -> bool {
        self.released.is_none()
    }

    /// 【划词复制】【松开】将当前视口 view 中的 pointer 固定到内容行，无返回值。
    pub fn release(&mut self, view: Viewport, pointer: (u16, u16)) {
        self.released = Some(view.point(pointer));
    }

    /// 【划词复制】【范围】按当前视口 view 解析拖动位置，返回从上到下排列的两端。
    pub(super) fn bounds(self, view: Viewport) -> (Point, Point) {
        let head = self.released.unwrap_or_else(|| view.point(self.pointer));
        (self.anchor.min(head), self.anchor.max(head))
    }

    /// 【划词复制】【高亮】根据正文 body 和侧栏 side 的实际视口返回屏幕可见部分。
    pub fn visible(self, body: Viewport, side: Viewport) -> Option<TextSelection> {
        let view = self.viewport(body, side);
        let zone = view.area;
        let ((start, left), (end, right)) = self.bounds(view);
        if zone.is_empty() || end < view.first || start >= view.end() {
            return None;
        }
        let anchor = if start < view.first {
            (zone.x, zone.y)
        } else {
            (left, zone.y + (start - view.first) as u16)
        };
        let head = if end >= view.end() {
            (zone.right() - 1, zone.bottom() - 1)
        } else {
            (right, zone.y + (end - view.first) as u16)
        };
        Some(TextSelection { anchor, head, zone })
    }

    /// 【划词复制】【选择视口】从正文 body、侧栏 side 或固定屏幕区域中返回起选区域。
    pub fn viewport(self, body: Viewport, side: Viewport) -> Viewport {
        match self.region {
            Region::Body => body,
            Region::Sidebar => side,
            Region::Screen => Viewport {
                area: self.zone,
                first: 0,
            },
        }
    }
}

/// 仅保留选中且离开视口的行，复制时才将其渲染成终端单元格。
#[derive(Default, Clone, Debug)]
pub(crate) struct OffscreenRows {
    first: usize,
    rows: Vec<(Line<'static>, RowCopyMeta)>,
}

impl OffscreenRows {
    /// 【划词复制】【正文缓存】从 rows 移出 sel 在视口 view 之外的行，返回行及其软折行信息。
    pub fn body(sel: Option<Selection>, view: Viewport, rows: &mut [RenderRow]) -> Self {
        Self::collect(sel, Region::Body, view, rows, |row| {
            (
                Line::from(std::mem::take(&mut row.spans)),
                std::mem::take(&mut row.copy_meta),
            )
        })
    }

    /// 【划词复制】【侧栏缓存】从 lines 移出 sel 在视口 view 之外的行，返回纯文本行。
    pub fn sidebar(sel: Option<Selection>, view: Viewport, lines: &mut [Line<'static>]) -> Self {
        Self::collect(sel, Region::Sidebar, view, lines, |line| {
            (std::mem::take(line), RowCopyMeta::default())
        })
    }

    /// 【划词复制】【保留屏外行】按 sel、区域 region 和视口 view 从 rows 中取出选中行，take 只移动行数据，不克隆全文。
    fn collect<T>(
        sel: Option<Selection>,
        region: Region,
        view: Viewport,
        rows: &mut [T],
        take: impl FnMut(&mut T) -> (Line<'static>, RowCopyMeta),
    ) -> Self {
        let Some(sel) = sel.filter(|s| s.region == region) else {
            return Self::default();
        };
        let ((start, _), (end, _)) = sel.bounds(view);
        let first = start.min(rows.len());
        let past = (end + 1).min(rows.len());
        // 【划词复制】【压缩存储】中间可见段已有屏幕快照，仅移动上下两段的行数据
        let visible = view.first..view.end();
        let rows = rows[first..past]
            .iter_mut()
            .enumerate()
            .filter(|(i, _)| !visible.contains(&(first + i)))
            .map(|(_, row)| row)
            .map(take)
            .collect();
        Self { first, rows }
    }

    /// 【划词复制】【查找屏外行】按内容行 row 和视口 view 返回缓存的显示行及复制元信息。
    pub(super) fn get(&self, row: usize, view: Viewport) -> Option<&(Line<'static>, RowCopyMeta)> {
        let visible = row
            .min(view.end())
            .saturating_sub(self.first.max(view.first));
        self.rows.get(row.checked_sub(self.first + visible)?)
    }
}
