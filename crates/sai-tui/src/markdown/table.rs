//! 表格渲染器（参考 LiteMiyu `markdown/table.rs`）：
//! 完整实线方框（`┌─┬─┐` / `├─┼─┤` / `└─┴─┘`），每两行间有柔和分隔线；
//! 窄屏或超多列放不下时自动退化为优雅的「表头：值」竖排段落卡片。

use pulldown_cmark::Alignment;
use ratatui::text::Span;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::inline::{Folded, InlinePlacementRef, Piece, fold, plain};
use super::rich_block;
use crate::theme;

pub type Cell = Vec<Piece>;

pub fn render(head: &[Cell], rows: &[Vec<Cell>], aligns: &[Alignment], width: u16) -> Vec<Folded> {
    let columns = head.len().max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if columns == 0 {
        return Vec::new();
    }
    let natural: Vec<usize> = (0..columns)
        .map(|c| {
            std::iter::once(head)
                .chain(rows.iter().map(Vec::as_slice))
                .filter_map(|row| row.get(c))
                .map(cell_width)
                .max()
                .unwrap_or(1)
                .max(1)
        })
        .collect();
    let widths = bounded(natural, usize::from(width));
    if widths.iter().sum::<usize>() + widths.len() * 3 + 1 > usize::from(width) {
        return stacked(head, rows, width);
    }

    let rule = |left: &str, mid: &str, right: &str| {
        let body: Vec<String> = widths.iter().map(|w| "─".repeat(w + 2)).collect();
        line(vec![Span::styled(
            format!("{left}{}{right}", body.join(mid)),
            theme::faint(),
        )])
    };

    let mut out = vec![rule("┌", "┬", "┐")];
    out.extend(row_lines(head, &widths, aligns, true));
    if !rows.is_empty() {
        out.push(rule("├", "┼", "┤"));
    }
    let mut prev_multiline = false;
    for (idx, row) in rows.iter().enumerate() {
        let rendered = row_lines(row, &widths, aligns, false);
        let is_multiline = rendered.len() > 1;
        // 仅在存在多行折行数据行时才插入行间横线，常规单行数据省略内横线降低约 40% 网格噪声
        if idx > 0 && (prev_multiline || is_multiline) {
            out.push(rule("├", "┼", "┤"));
        }
        out.extend(rendered);
        prev_multiline = is_multiline;
    }
    out.push(rule("└", "┴", "┘"));
    out
}

fn bounded(mut widths: Vec<usize>, room: usize) -> Vec<usize> {
    let frame = widths.len() * 3 + 1;
    let floor = match widths.len() {
        1 => 16,
        2 => 14,
        3 | 4 => 10,
        _ => 8,
    };
    while widths.iter().sum::<usize>() + frame > room {
        let Some((i, w)) = widths.iter().copied().enumerate().max_by_key(|(_, w)| *w) else {
            break;
        };
        if w <= floor {
            break;
        }
        widths[i] -= 1;
    }
    widths
}

fn stacked(head: &[Cell], rows: &[Vec<Cell>], width: u16) -> Vec<Folded> {
    let mut out = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        if r > 0 {
            // 与 Markdown 水平分隔线 <hr> 区分，使用轻量居中点线分隔卡片
            let sep = "· · ·".to_string();
            out.push(line(vec![Span::styled(sep, theme::faint())]));
        }
        for (c, cell) in row.iter().enumerate() {
            let title: String = head
                .get(c)
                .map(|h| h.iter().map(|p| p.text.as_str()).collect())
                .unwrap_or_default();
            let title = title.trim();
            let mut pieces = Vec::new();
            if !title.is_empty() {
                let wide = title
                    .chars()
                    .last()
                    .is_some_and(|ch| ch.width().unwrap_or(1) > 1);
                let colon = if wide { "：" } else { ": " };
                pieces.push(Piece::new(
                    format!("{title}{colon}"),
                    theme::md_table_head(),
                ));
            }
            pieces.extend(cell.iter().cloned());
            let folded = fold(&pieces, width.saturating_sub(2).max(1));
            for (fi, mut fl) in folded.into_iter().enumerate() {
                if fi > 0 {
                    // 续行挂起缩进 2 列，使「键：值」卡片边界更易扫读，并同步偏移 content_indent/链接/图形避免混入复制
                    fl.spans.insert(0, Span::raw("  "));
                    fl.content_indent = fl.content_indent.saturating_add(2);
                    for (a, b, _) in &mut fl.links {
                        *a = a.saturating_add(2);
                        *b = b.saturating_add(2);
                    }
                    for g in &mut fl.graphics {
                        g.col_start = g.col_start.saturating_add(2);
                    }
                }
                out.push(fl);
            }
        }
    }
    out
}

/// 若单元格仅由单条公式（允许前后空白）组成，返回其原始 LaTeX 源码供多行公式单元格渲染。
fn pure_math_tex(cell: &Cell) -> Option<&str> {
    let mut found: Option<&str> = None;
    for p in cell {
        if let Some(tex) = p.math_tex.as_deref() {
            if found.is_some() {
                return None;
            }
            found = Some(tex);
        } else if !p.text.trim().is_empty() {
            return None;
        }
    }
    found.filter(|t| !t.trim().is_empty())
}

fn cell_width(cell: &Cell) -> usize {
    if let Some(tex) = pure_math_tex(cell)
        && let Some(w) = rich_block::table_math_natural_width(tex)
    {
        return w;
    }
    let text: String = cell.iter().map(|p| p.text.as_str()).collect();
    text.split('\n')
        .map(UnicodeWidthStr::width)
        .max()
        .unwrap_or(0)
}

fn row_lines(row: &[Cell], widths: &[usize], aligns: &[Alignment], head: bool) -> Vec<Folded> {
    let empty = Cell::new();
    let cells: Vec<Vec<Folded>> = widths
        .iter()
        .enumerate()
        .map(|(c, w)| {
            let raw_cell = row.get(c).unwrap_or(&empty);
            // 1. 纯公式单元格按最终列宽渲染为 1~3 行高清透明公式（支持积分/分式/矩阵）
            if let Some(tex) = pure_math_tex(raw_cell)
                && let Some(math_rows) = rich_block::render_table_math_rows(tex, *w)
            {
                return math_rows;
            }
            // 2. 图文混排或普通单元格：夹紧超宽行内公式防止破坏表格列宽，保留完整图形锚点
            let pieces: Vec<Piece> = raw_cell
                .iter()
                .map(|p| {
                    let mut cloned = if head {
                        Piece {
                            style: p.style.patch(theme::md_table_head()),
                            ..p.clone()
                        }
                    } else {
                        p.clone()
                    };
                    if let Some(g) = &mut cloned.graphic
                        && usize::from(g.cols) > *w
                    {
                        g.cols = u16::try_from((*w).max(1)).unwrap_or(1);
                        cloned.text = " ".repeat(usize::from(g.cols));
                    }
                    cloned
                })
                .collect();
            let mut folded = fold(&pieces, u16::try_from(*w).unwrap_or(u16::MAX));
            folded.iter_mut().for_each(|f| fit(f, *w));
            folded
        })
        .collect();

    let height = cells.iter().map(Vec::len).max().unwrap_or(1);
    (0..height)
        .map(|r| {
            let mut spans = Vec::new();
            let mut links = Vec::new();
            let mut graphics = Vec::new();
            let mut col = 0u16;
            for (c, w) in widths.iter().enumerate() {
                let bar = if c == 0 { "│ " } else { " │ " };
                spans.push(Span::styled(bar, theme::faint()));
                col += u16::try_from(bar.width()).unwrap_or(0);
                let folded = cells[c].get(r);
                let used = folded.map_or(0, |f| plain(f).width());
                let gap = w.saturating_sub(used);
                let (before, after) = match aligns.get(c) {
                    Some(Alignment::Right) => (gap, 0),
                    Some(Alignment::Center) => (gap / 2, gap - gap / 2),
                    _ => (0, gap),
                };
                if before > 0 {
                    spans.push(Span::raw(" ".repeat(before)));
                    col += u16::try_from(before).unwrap_or(0);
                }
                if let Some(f) = folded {
                    links.extend(
                        f.links
                            .iter()
                            .map(|(a, b, u)| (a + col, b + col, u.clone())),
                    );
                    graphics.extend(f.graphics.iter().map(|g| InlinePlacementRef {
                        col_start: g.col_start.saturating_add(col),
                        ..g.clone()
                    }));
                    spans.extend(f.spans.iter().cloned());
                }
                if after > 0 {
                    spans.push(Span::raw(" ".repeat(after)));
                }
                col += u16::try_from(used + after).unwrap_or(0);
            }
            spans.push(Span::styled(" │", theme::faint()));
            Folded {
                spans,
                links,
                graphics,
                joined: false,
                ..Folded::default()
            }
        })
        .collect()
}

fn fit(folded: &mut Folded, width: usize) {
    if !folded.graphics.is_empty() {
        return;
    }
    let mut over = plain(folded).width().saturating_sub(width);
    while over > 0 {
        let Some(last) = folded.spans.last_mut() else {
            return;
        };
        let mut text = last.content.to_string();
        while over > 0 {
            let Some(c) = text.chars().next_back().filter(|c| c.is_whitespace()) else {
                break;
            };
            text.pop();
            over = over.saturating_sub(c.width().unwrap_or(0));
        }
        let emptied = text.is_empty();
        last.content = text.into();
        if emptied {
            folded.spans.pop();
        } else if over > 0 {
            return;
        }
    }
}

fn line(spans: Vec<Span<'static>>) -> Folded {
    Folded {
        spans,
        links: Vec::new(),
        graphics: Vec::new(),
        joined: false,
        ..Folded::default()
    }
}

#[cfg(test)]
mod tests {
    use pulldown_cmark::Alignment;
    use ratatui::style::Style;
    use unicode_width::UnicodeWidthStr;

    use super::render;
    use crate::markdown::inline::{Piece, plain};

    fn cell(text: &str) -> Vec<Piece> {
        vec![Piece::new(text, Style::new())]
    }

    #[test]
    fn table_has_perfectly_aligned_box_borders() {
        let head = vec![cell("字段"), cell("说明")];
        let rows = vec![
            vec![
                cell("方案属性"),
                cell("从源头补齐 OFF -> LOCKSCREEN 终态输出"),
            ],
            vec![cell("影响范围"), cell("LSSI/Malibu 共性修复")],
        ];
        let lines: Vec<String> = render(&head, &rows, &[Alignment::Left, Alignment::Left], 48)
            .iter()
            .map(plain)
            .collect();
        assert!(lines[0].starts_with('┌'));
        assert!(lines.last().unwrap().starts_with('└'));
        assert!(lines.iter().all(|l| l.width() == lines[0].width()));
    }
}
