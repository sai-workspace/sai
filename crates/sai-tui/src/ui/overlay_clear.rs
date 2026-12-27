//! 【终端】【浮层避让】绘制浮层前清除跨过左右边界的双列字符。

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::widgets::{Clear, Widget};
use unicode_width::UnicodeWidthStr;

#[cfg(test)]
mod tests;

/// 清空浮层并保留边界外完整的文字与底色。
pub(super) struct ClearOverlay;

impl Widget for ClearOverlay {
    /// 【终端】【浮层避让】按显示列清理缓冲区 buf 中的浮层区域 area，无返回值。
    fn render(self, area: Rect, buf: &mut Buffer) {
        let area = area.intersection(buf.area);
        if area.is_empty() {
            return;
        }

        // 1. 左侧若只留下宽字符的首列，Ratatui 差分会跳过紧随其后的边框
        if area.left() > buf.area.left() {
            for y in area.top()..area.bottom() {
                let cell = &mut buf[(area.left() - 1, y)];
                if cell.symbol().width() > 1 {
                    cell.set_symbol(" ");
                }
            }
        }

        // 2. 右侧若只留下占位列，清除被宽字符遮住的旧内容，保留框外样式
        if area.right() < buf.area.right() {
            for y in area.top()..area.bottom() {
                if buf[(area.right() - 1, y)].symbol().width() > 1 {
                    buf[(area.right(), y)].set_symbol(" ");
                }
            }
        }

        // 3. 检查边界后再重置浮层内部，避免提前丢失右侧字符的宽度
        Clear.render(area, buf);
    }
}
