//! 终端划词选区、扁平单块屏幕文本快照与所见即所得选区复制提取。
//! 相比逐格克隆 `Vec<Vec<(u16, String)>>`（每帧数千次堆分配），本模块将整屏可见格压平到
//! 单一连续 `String` 与扁平索引切片中，在任意时刻零竞态支持划词提取的同时消除高频堆分配。

use std::collections::HashMap;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::ui::rows::RowCopyMeta;

mod scroll;
pub(crate) use scroll::{OffscreenRows, Region, Selection, Viewport};

#[derive(Debug, Clone, Copy)]
pub struct TextSelection {
    pub anchor: (u16, u16),
    pub head: (u16, u16),
    /// 限制选区的列边界（避免在正文区拖选时误框入右侧边栏或滚动条）
    pub zone: Rect,
}

impl TextSelection {
    /// 返回规范化后的 `(start, end)`，按 `(row, col)` 从小到大排序。
    ///
    /// 返回:
    /// - 排序后的起止坐标元组 `((start_col, start_row), (end_col, end_row))`
    pub fn ordered(&self) -> ((u16, u16), (u16, u16)) {
        let a = (self.anchor.1, self.anchor.0);
        let b = (self.head.1, self.head.0);
        if a <= b {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// 计算指定屏幕行在选区与限定区域内的有效列区间。
    ///
    /// 参数:
    /// - `y`: 屏幕行号
    ///
    /// 返回:
    /// - 命中时返回 `Some((from_col, to_col))`，否则返回 `None`
    pub fn row_col_range(&self, y: u16) -> Option<(u16, u16)> {
        let ((sx, sy), (ex, ey)) = self.ordered();
        if y < sy
            || y > ey
            || self.zone.width == 0
            || self.zone.height == 0
            || y < self.zone.y
            || y >= self.zone.bottom()
        {
            return None;
        }
        let z_left = self.zone.x;
        let z_right = self.zone.right().saturating_sub(1);
        let from = if y == sy {
            sx.clamp(z_left, z_right)
        } else {
            z_left
        };
        let to = if y == ey {
            ex.clamp(z_left, z_right)
        } else {
            z_right
        };
        (from <= to).then_some((from, to))
    }
}

/// 扁平单块屏幕文本快照：整屏仅分配 3 块连续内存，替代逐单元格 `String` 分配。
#[derive(Default, Debug, Clone)]
pub struct ScreenSnapshot {
    pub width: u16,
    pub height: u16,
    text: String,
    /// `(col, display_width, byte_start, byte_end)`
    cells: Vec<(u16, u16, u32, u32)>,
    /// 每行在 `cells` 中的半开区间 `(start, end)`
    row_ranges: Vec<(usize, usize)>,
}

impl ScreenSnapshot {
    /// 从当前帧缓冲区捕获扁平纯文本快照（跳过宽字符第二列占位格）。
    ///
    /// 参数:
    /// - `buf`: ratatui 当前帧缓冲区
    /// - `area`: 捕获矩形区域
    ///
    /// 返回:
    /// - 紧凑存储的 `ScreenSnapshot`
    pub fn capture(buf: &Buffer, area: Rect) -> Self {
        let rows_count = usize::from(area.bottom());
        let est_cells = usize::from(area.width).saturating_mul(usize::from(area.height));
        let mut text = String::with_capacity(est_cells);
        let mut cells = Vec::with_capacity(est_cells);
        let mut row_ranges = Vec::with_capacity(rows_count);

        for y in 0..area.bottom() {
            let start = cells.len();
            if y >= area.y {
                let mut skip_until = 0u16;
                for x in area.x..area.right() {
                    if x < skip_until {
                        continue;
                    }
                    let sym = buf[(x, y)].symbol();
                    let w = u16::try_from(sym.width()).unwrap_or(1).max(1);
                    let byte_start = u32::try_from(text.len()).unwrap_or(u32::MAX);
                    text.push_str(sym);
                    let byte_end = u32::try_from(text.len()).unwrap_or(u32::MAX);
                    cells.push((x, w, byte_start, byte_end));
                    skip_until = x.saturating_add(w);
                }
            }
            row_ranges.push((start, cells.len()));
        }

        Self {
            width: area.width,
            height: area.bottom(),
            text,
            cells,
            row_ranges,
        }
    }

    /// 迭代指定屏幕行的可见单元 `(col, width, symbol)`。
    ///
    /// 参数:
    /// - `y`: 屏幕行号
    ///
    /// 返回:
    /// - 该行单元迭代器（行越界时为空）
    pub fn row_cells(&self, y: u16) -> impl Iterator<Item = (u16, u16, &str)> {
        let range = self
            .row_ranges
            .get(usize::from(y))
            .copied()
            .unwrap_or((0, 0));
        self.cells[range.0..range.1]
            .iter()
            .map(|&(x, w, s, e)| (x, w, &self.text[s as usize..e as usize]))
    }

    /// 拼接指定屏幕行在列区间 `[col_start, col_end)` 内的原始文本。
    ///
    /// 参数:
    /// - `y`: 屏幕行号
    /// - `col_start`: 起始列（含）
    /// - `col_end`: 结束列（不含）
    ///
    /// 返回:
    /// - 拼接后的子串
    #[cfg(test)]
    pub fn slice_row_text(&self, y: u16, col_start: u16, col_end: u16) -> String {
        let mut out = String::new();
        for (x, _, sym) in self.row_cells(y) {
            if x >= col_start && x < col_end {
                out.push_str(sym);
            }
        }
        out
    }
}

/// 【划词复制】【提取选区】从当前帧 hits 和选区 sel 还原可见与屏外正文，返回合并软折行后的文本。
pub(super) fn extract_selection(hits: &super::FrameHits, sel: Selection) -> String {
    let view = sel.viewport(hits.body_view(), hits.sidebar.viewport);
    let zone = view.area;
    if zone.is_empty() {
        return String::new();
    }
    let ((sy, sx), (ey, ex)) = sel.bounds(view);
    let in_body = zone == hits.body_text;
    let offscreen = if in_body {
        &hits.offscreen
    } else {
        &hits.sidebar.offscreen
    };
    let multi_row = sy < ey;
    let mut lines: Vec<String> = Vec::new();
    let mut prev_emitted_y = None;
    let mut prev_meta: Option<&RowCopyMeta> = None;
    let mut prev_from_rel = 0;
    let mut scratch = None;

    for y in sy..=ey {
        // 1. 【划词复制】【还原行】可见行沿用屏幕快照，屏外行复用单行缓冲区处理宽字符与裁切
        let screen_y = y
            .checked_sub(view.first)
            .filter(|&i| i < usize::from(zone.height))
            .map(|i| zone.y + i as u16);
        let cached = screen_y.is_none().then(|| offscreen.get(y, view)).flatten();
        let meta = if in_body {
            screen_y
                .and_then(|row| hits.row_copy_meta.get(&row))
                .or_else(|| cached.map(|(_, meta)| meta))
        } else {
            None
        };
        if multi_row && meta.is_some_and(|m| m.decorative) {
            continue;
        }
        let right = zone.right() - 1;
        let raw_from = if y == sy {
            sx.clamp(zone.x, right)
        } else {
            zone.x
        };
        let to = if y == ey {
            ex.clamp(zone.x, right)
        } else {
            right
        };
        let origin = zone.x.saturating_add(meta.map_or(0, |m| m.content_left));
        let from = raw_from.max(origin);
        if from > to {
            continue;
        }
        let mut line = String::new();
        if let Some(row) = screen_y {
            for (x, w, sym) in hits.screen_snapshot.row_cells(row) {
                if x + w > from && x <= to {
                    let chrome = (hits.scrollbar_col == Some(x) && matches!(sym, "┃" | "│"))
                        || (hits.sidebar_divider_col == Some(x) && sym == "│");
                    if !chrome {
                        line.push_str(sym);
                    }
                }
            }
        } else if let Some((source, _)) = cached {
            let buf = scratch.get_or_insert_with(|| Buffer::empty(Rect::new(0, 0, zone.width, 1)));
            buf.reset();
            buf.set_line(0, 0, source, zone.width);
            crate::sanitize::sanitize_buffer(buf);
            let mut x = 0;
            while x <= to - zone.x {
                let sym = buf[(x, 0)].symbol();
                x += sym.width().max(1) as u16;
                if x > from - zone.x {
                    line.push_str(sym);
                }
            }
        } else {
            continue;
        }

        // 2. 【划词复制】【拼接折行】保留跨越视口边界的原始空白，忽略纯装饰行
        line.truncate(line.trim_end().len());
        if meta.is_some_and(|m| m.join_previous)
            && prev_emitted_y == y.checked_sub(1)
            && let Some(last) = lines.last_mut()
        {
            if (!line.is_empty() || y < ey)
                && let Some(pm) = prev_meta
            {
                append_soft_wrap_ws(last, pm, prev_from_rel);
            }
            last.push_str(&line);
        } else {
            lines.push(line);
        }
        prev_emitted_y = Some(y);
        prev_meta = meta;
        prev_from_rel = from - origin;
    }
    lines.join("\n").trim_matches('\n').to_owned()
}

/// 在渲染缓冲区上为划词选区叠加反色高亮（跳过纯装饰行与左侧装饰列）。
///
/// 参数:
/// - `buf`: ratatui 渲染缓冲区
/// - `full`: 终端全屏区域
/// - `sel`: 当前选区
/// - `body_text`: 正文纯文字区域
/// - `row_copy_meta`: 正文各行复制元信息
pub fn apply_selection_highlight(
    buf: &mut Buffer,
    full: Rect,
    sel: TextSelection,
    body_text: Rect,
    row_copy_meta: &HashMap<u16, RowCopyMeta>,
) {
    let ((_, sy), (_, ey)) = sel.ordered();
    let multi_row = sy < ey;
    let in_body = body_text.width > 0 && sel.zone == body_text;
    let max_y = full.bottom().saturating_sub(1);
    for y in sy.max(full.y)..=ey.min(max_y) {
        let meta = if in_body { row_copy_meta.get(&y) } else { None };
        if multi_row && meta.is_some_and(|m| m.decorative) {
            continue;
        }
        if let Some((raw_from, to)) = sel.row_col_range(y) {
            let mut from = if let Some(m) = meta {
                raw_from.max(body_text.x.saturating_add(m.content_left))
            } else {
                raw_from
            };
            // 若选区起点落在双宽 CJK 字符的右半续格（symbol 为空），向左扩 1 列覆盖完整字形
            let min_x = if let Some(m) = meta {
                body_text.x.saturating_add(m.content_left)
            } else {
                full.x
            };
            if from > min_x && from < full.right() && buf[(from, y)].symbol().is_empty() {
                from = from.saturating_sub(1);
            }
            if from <= to {
                let rect = Rect::new(from, y, to.saturating_sub(from) + 1, 1).intersection(full);
                buf.set_style(rect, Style::new().add_modifier(Modifier::REVERSED));
            }
        }
    }
}

/// 【划词复制】【软折行空白还原】按上一视觉行记录的精确行尾空白与起选列偏移，无损补回被 `trim_end()` 剥离的源空白。
///
/// 参数:
/// - `dst`: 待追加文本的上一逻辑行缓冲区
/// - `prev_meta`: 上一视觉行的复制元信息
/// - `prev_from_rel`: 上一视觉行相对其内容起点 `content_left` 的起选列偏移
fn append_soft_wrap_ws(dst: &mut String, prev_meta: &RowCopyMeta, prev_from_rel: u16) {
    let ws = prev_meta.wrap_trailing_ws.as_str();
    if ws.is_empty() {
        return;
    }
    // 1. 起选点落在行尾空白之前（含常规整行选择或行中拖选），全量还原该行尾空白
    if prev_from_rel <= prev_meta.wrap_core_width {
        dst.push_str(ws);
        return;
    }
    // 2. 起选点落在行尾空白内部时，仅补入起选列之后的剩余空白；落在右侧留白外时自动忽略
    let skip_cols = usize::from(prev_from_rel.saturating_sub(prev_meta.wrap_core_width));
    let mut skipped = 0usize;
    for ch in ws.chars() {
        if skipped >= skip_cols {
            dst.push(ch);
        } else {
            skipped = skipped.saturating_add(ch.width().unwrap_or(1));
        }
    }
}
