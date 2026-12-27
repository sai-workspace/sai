//! 【上下文压缩】【终端分割线】在正文列内居中显示压缩完成标记。

use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use super::{RenderRow, RowCopyMeta, ToolLabelStyle, blank_row};
use crate::{i18n, theme};

/// 【上下文压缩】【绘制分割线】按正文列宽 width 和界面语言 lang 返回 entry_id 对应的单行装饰。
pub(super) fn divider(entry_id: u64, width: u16, lang: ToolLabelStyle) -> RenderRow {
    let width = usize::from(width);
    let label = i18n::t(lang, "上下文已压缩", "Context compacted");
    let short = i18n::t(lang, "已压缩", "Compacted");
    let mut row = blank_row(entry_id);
    row.copy_meta = RowCopyMeta::decorative_line(0);

    // 1. 预留两端横线和空格，极窄列仅显示横线
    let Some(text) = [label, short].into_iter().find(|s| s.width() + 4 <= width) else {
        row.spans
            .push(Span::styled("─".repeat(width), theme::faint()));
        return row;
    };

    // 2. 按显示列宽分配两侧横线，奇数列的余量留在右侧
    let remaining = width - text.width() - 2;
    let left = remaining / 2;
    row.spans = vec![
        Span::styled("─".repeat(left), theme::faint()),
        Span::styled(format!(" {text} "), theme::dim()),
        Span::styled("─".repeat(remaining - left), theme::faint()),
    ];
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【上下文压缩】【终端宽度】检查中英文标签在极窄、奇数和常规列宽下均不换行，无参数和返回值。
    #[test]
    fn divider_fits_the_column_and_stays_out_of_selection() {
        use super::super::{MdCache, build_body};
        use crate::transcript::Transcript;

        let mut transcript = Transcript::new();
        transcript.push_context_compaction();
        let mut cache = MdCache::new();
        for lang in [ToolLabelStyle::Zh, ToolLabelStyle::Semantic] {
            for width in 0..=120 {
                let body = build_body(&transcript, &[], width, false, 0, lang, &mut cache);
                assert_eq!(body.rows.len(), 1);
                let row = &body.rows[0];
                let cells: usize = row.spans.iter().map(Span::width).sum();
                assert_eq!(cells, usize::from(width));
                assert!(row.copy_meta.decorative);
                if width >= 16 {
                    assert_eq!(row.spans.len(), 3);
                    assert!(row.spans[0].width().abs_diff(row.spans[2].width()) <= 1);
                }
            }
        }
    }
}
