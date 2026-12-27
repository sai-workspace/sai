//! 【输入框】【视觉行】统一计算自动折行、光标位置与鼠标浏览范围。

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::{InputEditor, VisualLine};

impl InputEditor {
    /// 【输入框】【上移光标】按 width 列折行后上移一行，返回是否移动成功。
    pub fn move_up(&mut self, width: u16) -> bool {
        self.browse_start = None;
        let lines = self.visual_lines(width);
        let (cur_row, cur_col) = self.cursor_visual_in(&lines);
        if cur_row == 0 {
            return false;
        }
        let target_vl = lines[cur_row - 1];
        self.cursor = self.byte_at_visual_col(target_vl, usize::from(cur_col));
        self.snap_cursor_out_of_atom(false);
        true
    }

    /// 【输入框】【下移光标】按 width 列折行后下移一行，返回是否移动成功。
    pub fn move_down(&mut self, width: u16) -> bool {
        self.browse_start = None;
        let lines = self.visual_lines(width);
        let (cur_row, cur_col) = self.cursor_visual_in(&lines);
        if cur_row + 1 >= lines.len() {
            return false;
        }
        let target_vl = lines[cur_row + 1];
        self.cursor = self.byte_at_visual_col(target_vl, usize::from(cur_col));
        self.snap_cursor_out_of_atom(true);
        true
    }

    /// 【输入框】【草稿视口】按折行结果 lines、可见行数 visible 和光标行 caret 返回首行，调整窗口后继续显示原文位置。
    pub(crate) fn viewport_start(
        &self,
        lines: &[VisualLine],
        visible: usize,
        caret: usize,
    ) -> usize {
        let first = match self.browse_start {
            Some(byte) => lines
                .partition_point(|line| line.start <= byte)
                .saturating_sub(1),
            None => caret.saturating_sub(visible / 2),
        };
        first.min(lines.len().saturating_sub(visible))
    }

    /// 【输入框】【回看草稿】按文字区宽度 width 和高度 height 计算当前首行，将定位函数 target 的结果保存为字节位置，无返回值。
    pub(crate) fn scroll_viewport(
        &mut self,
        width: u16,
        height: u16,
        target: impl FnOnce(usize) -> usize,
    ) {
        let lines = self.visual_lines(width);
        let visible = usize::from(height);
        let first = self.viewport_start(&lines, visible, self.cursor_visual_in(&lines).0);
        let next = target(first).min(lines.len().saturating_sub(visible));
        self.browse_start = lines.get(next).map(|line| line.start);
    }

    /// 【输入框】【计算折行】按 width 列切分草稿，返回每行对应的字节区间。
    pub fn visual_lines(&self, width: u16) -> Vec<VisualLine> {
        let max_w = usize::from(width.max(1));
        let mut out = Vec::new();
        let mut line_start = 0;
        let mut used = 0;

        for (idx, g) in self.text.grapheme_indices(true) {
            if g == "\n" {
                out.push(VisualLine {
                    start: line_start,
                    end: idx,
                });
                line_start = idx + 1;
                used = 0;
                continue;
            }
            let w = if g == "\t" { 4 } else { g.width() };
            if used + w > max_w && idx > line_start {
                out.push(VisualLine {
                    start: line_start,
                    end: idx,
                });
                line_start = idx;
                used = w;
            } else {
                used += w;
            }
        }
        out.push(VisualLine {
            start: line_start,
            end: self.text.len(),
        });
        out
    }

    /// 【输入框】【定位光标】按 width 列折行，返回从零开始的行号与显示列。
    pub fn cursor_visual(&self, width: u16) -> (usize, u16) {
        let lines = self.visual_lines(width);
        self.cursor_visual_in(&lines)
    }

    /// 【输入框】【定位光标】根据现有折行结果 lines 返回光标所在行和显示列。
    pub(crate) fn cursor_visual_in(&self, lines: &[VisualLine]) -> (usize, u16) {
        for (row, vl) in lines.iter().enumerate() {
            let is_last = row + 1 == lines.len();
            let ends_with_nl = self.text.as_bytes().get(vl.end) == Some(&b'\n');
            if self.cursor >= vl.start
                && (self.cursor < vl.end || (self.cursor == vl.end && (is_last || ends_with_nl)))
            {
                let col = display_width(&self.text[vl.start..self.cursor]);
                return (row, u16::try_from(col).unwrap_or(u16::MAX));
            }
        }
        let last_row = lines.len().saturating_sub(1);
        let col = lines
            .last()
            .map_or(0, |vl| display_width(&self.text[vl.start..vl.end]));
        (last_row, u16::try_from(col).unwrap_or(u16::MAX))
    }

    /// 【输入框】【定位字节】在视觉行 vl 中查找显示列 target_col 对应的字节位置，超过行宽时返回行尾。
    fn byte_at_visual_col(&self, vl: VisualLine, target_col: usize) -> usize {
        let slice = &self.text[vl.start..vl.end];
        let mut used = 0;
        for (rel, g) in slice.grapheme_indices(true) {
            let w = if g == "\t" { 4 } else { g.width() };
            if used + w > target_col {
                return vl.start + rel;
            }
            used += w;
        }
        vl.end
    }
}

/// 【输入框】【显示宽度】计算文本 s 占用的列数，制表符按四列计。
fn display_width(s: &str) -> usize {
    if !s.contains('\t') {
        return s.width();
    }
    s.graphemes(true)
        .map(|g| if g == "\t" { 4 } else { g.width() })
        .sum()
}
