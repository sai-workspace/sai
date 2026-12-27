//! 【上下文压缩】【终端展示】绘制已完成分割线和实时摘要预览。

use ratatui::layout::Rect;
use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use super::{MdCache, RenderRow, RowCopyMeta, ToolLabelStyle, blank_row};
use crate::markdown::inline::{Piece, fold};
use crate::{i18n, theme};

impl super::BuiltBody {
    /// 【上下文压缩】【长摘要标题】当 scroll 已超过预览标题且 visible 足够时，用标题覆盖首行只读预览，无返回值。
    pub(in crate::ui) fn pin_compaction_preview(&mut self, scroll: usize, visible: usize) {
        if visible >= 3
            && let Some(header) = self.preview_header
            && header < scroll
        {
            self.rows[scroll] = self.rows[header].clone();
        }
    }
}

/// 【上下文压缩】【显示范围】按正文视口 view 和遮挡区域 completion、popup 筛选 ends 中末行可见的摘要，返回条目编号。
pub(in crate::ui) fn visible_ends(
    ends: Vec<(u64, usize)>,
    view: crate::ui::selection::Viewport,
    completion: Rect,
    popup: Option<Rect>,
) -> Vec<u64> {
    let area = view.area;
    ends.into_iter()
        .filter_map(|(id, row)| {
            let offset = row.checked_sub(view.first)?;
            if offset >= usize::from(area.height) || area.width == 0 {
                return None;
            }
            let line = Rect::new(area.x, area.y + offset as u16, area.width, 1);
            (!line.intersects(completion) && !popup.is_some_and(|rect| line.intersects(rect)))
                .then_some(id)
        })
        .collect()
}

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

/// 【上下文压缩】【完成标题】按 width 排版条目 id 的标题 label，用 expanded 显示折叠方向，返回可点击行。
pub(super) fn completed(id: u64, label: &str, width: u16, expanded: bool) -> RenderRow {
    let mark = if expanded { "▾" } else { "▸" };
    let mut spans = Vec::new();
    if width >= 5 {
        spans.push(Span::styled("✓ ", theme::good()));
        spans.push(Span::styled(
            crate::linebreak::clip(label, width - 4),
            theme::dim(),
        ));
        spans.push(Span::styled(format!(" {mark}"), theme::faint()));
    } else if width > 0 {
        spans.push(Span::styled(mark, theme::dim()));
    }
    let mut row = decorative(id, spans);
    row.action = super::RowAction::Toggle;
    row
}

/// 【上下文压缩】【预览标题】按 elapsed_ms 采样工具动画，返回在 width 内显示 label 的只读标题行。
fn running(label: &str, width: u16, elapsed_ms: u64) -> RenderRow {
    let cell = crate::ui::motion::tool_indicator(elapsed_ms);
    let mut spans = vec![Span::styled(cell.glyph, cell.style)];
    if width > 2 {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            crate::linebreak::clip(label, width - 2),
            theme::dim(),
        ));
    }
    decorative(0, spans)
}

/// 【上下文压缩】【绘制预览】按 width、lang 和 retrying 绘制候选 text，以 elapsed_ms 驱动动画。
/// 复用 cache 向 rows 追加只读行，返回标题行下标，零宽度时返回空。
pub(super) fn build_preview(
    text: &str,
    retrying: bool,
    elapsed_ms: u64,
    width: u16,
    lang: ToolLabelStyle,
    cache: &mut MdCache,
    rows: &mut Vec<RenderRow>,
) -> Option<usize> {
    if width == 0 {
        return None;
    }
    if !rows.is_empty() {
        rows.push(decorative(0, Vec::new()));
    }
    let label = if retrying {
        i18n::t(lang, "正在重新生成摘要…", "Retrying compaction…")
    } else {
        i18n::t(lang, "正在压缩上下文…", "Compacting context…")
    };
    let header = rows.len();
    rows.push(running(label, width, elapsed_ms));
    build_summary(0, text, width, cache, rows);
    Some(header)
}

/// 【上下文压缩】【摘要排版】用 cache 将编号 entry_id 的 text 按 width 排版到 rows，预览使用编号 0，无返回值。
pub(super) fn build_summary(
    entry_id: u64,
    text: &str,
    width: u16,
    cache: &mut MdCache,
    rows: &mut Vec<RenderRow>,
) {
    if width == 0 || text.is_empty() {
        return;
    }
    // 1. 【上下文压缩】【流式排版】使用完整候选解析跨片段的标记，跳过助手正文的源码切换栏
    let md = cache.render(entry_id, text, width);
    let skip_header = md
        .cards
        .first()
        .is_some_and(|card| card.kind == crate::markdown::preview::Kind::Document && card.row == 0);
    for line in &md.lines[usize::from(skip_header)..] {
        let spans = line.to_spans();
        if spans.iter().map(Span::width).sum::<usize>() <= usize::from(width) {
            rows.push(decorative(entry_id, spans));
            continue;
        }
        // 2. 【上下文压缩】【窄列换行】正文排版有最小宽度，实际可用列更少时按字素和样式再次折行
        let pieces: Vec<_> = spans
            .into_iter()
            .map(|span| Piece::new(span.content, span.style))
            .collect();
        for mut part in fold(&pieces, width) {
            // 折行器为复制保留断点空格，装饰行只绘制可见部分，单列无法容纳宽字时显示省略号
            let mut remaining = width;
            for span in &mut part.spans {
                if span.width() > usize::from(remaining) {
                    span.content =
                        crate::linebreak::clip(span.content.trim_end(), remaining).into();
                }
                remaining = remaining.saturating_sub(span.width() as u16);
            }
            rows.push(decorative(entry_id, part.spans));
        }
    }
}

/// 【上下文压缩】【只读行】以 entry_id 和 spans 创建无链接、按钮或复制操作的装饰行。
fn decorative(entry_id: u64, spans: Vec<Span<'static>>) -> RenderRow {
    RenderRow {
        spans,
        copy_meta: RowCopyMeta::decorative_line(0),
        ..blank_row(entry_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【上下文压缩】【终端宽度】检查中英文标签在极窄、奇数和常规列宽下均不换行，无参数和返回值。
    #[test]
    fn divider_fits_the_column_and_stays_out_of_selection() {
        for lang in [ToolLabelStyle::Zh, ToolLabelStyle::Semantic] {
            for width in 0..=120 {
                let row = divider(1, width, lang);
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
