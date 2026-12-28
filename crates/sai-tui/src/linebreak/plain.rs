//! 【终端界面】【纯文本折行】直接从原文借用视觉行，不建立整行字素或断点数组。

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::{NO_START, SoftWrapSpace, blank, breakable, is_all_whitespace_cell, marked, path_sep};

/// 【终端界面】【视觉行】原文片段及其与同一逻辑行前后片段的连接关系。
#[derive(Clone, Copy)]
pub(crate) struct PlainLine<'a> {
    pub text: &'a str,
    pub join_previous: bool,
    has_next: bool,
}

impl PlainLine<'_> {
    /// 【折行复制】【空白还原】从当前可见行计算主体列宽和续行前需要还原的精确空白。
    pub fn copy_tail(self) -> (u16, SoftWrapSpace) {
        if !self.has_next {
            return (0, SoftWrapSpace::None);
        }
        let trailing: usize = self
            .text
            .graphemes(true)
            .rev()
            .take_while(|g| is_all_whitespace_cell(g))
            .map(str::len)
            .sum();
        if trailing == 0 {
            return (0, SoftWrapSpace::None);
        }
        let (core, ws) = self.text.split_at(self.text.len() - trailing);
        let columns: usize = core.graphemes(true).map(|g| g.width()).sum();
        (
            u16::try_from(columns).unwrap_or(u16::MAX),
            SoftWrapSpace::from_trailing(ws),
        )
    }
}

/// 【终端界面】【折行位置】记录断点在原文中的字节偏移与断点之前的累计列宽。
#[derive(Clone, Copy, Default)]
struct Position {
    byte: usize,
    columns: usize,
}

/// 【终端界面】【纯文本折行】按 width 列依次将逻辑行 text 的视觉行传给 emit，无返回值。
pub(crate) fn wrap_plain<'a>(text: &'a str, width: usize, mut emit: impl FnMut(PlainLine<'a>)) {
    let width = width.max(1);
    let mut start = Position::default();
    let mut previous = Position::default();
    let mut before = "";
    let mut columns = 0;
    let mut natural = Position::default();
    let mut path = Position::default();
    for (byte, cell) in text.grapheme_indices(true) {
        let here = Position { byte, columns };
        columns += cell.width();
        // 1. 【终端界面】【候选断点】每类只保留最近的位置，换行后仍可使用新行内的路径断点
        if byte > start.byte {
            if breakable(before, cell) {
                natural = here;
            } else if path_sep(before) && !marked(NO_START, cell) {
                path = here;
            }
        }
        // 2. 【终端界面】【断行回退】切分后重新核对当前字素，窄屏下仍可能需要再次换行
        while columns - start.columns > width && byte > start.byte {
            let cut = if blank(cell) {
                Position {
                    byte: byte + cell.len(),
                    columns,
                }
            } else if natural.byte > start.byte {
                natural
            } else if path.byte > start.byte {
                path
            } else if previous.byte > start.byte && marked(NO_START, cell) {
                previous
            } else {
                here
            };
            emit(PlainLine {
                text: &text[start.byte..cut.byte],
                join_previous: start.byte != 0,
                has_next: true,
            });
            start = cut;
        }
        previous = here;
        before = cell;
    }
    // 3. 【终端界面】【末行】空段及越界空白后的空续行也占一行
    emit(PlainLine {
        text: &text[start.byte..],
        join_previous: start.byte != 0,
        has_next: false,
    });
}
