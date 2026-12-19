//! 【终端搜索】【命中高亮】只处理可见行，沿用原有的选中底色和语法着色。

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;

use crate::fuzzy::Query;

/// 【终端搜索】【列表高亮】按 text 标出结果 lines 中匹配的字符，不改变列宽和可点击位置。
pub(super) fn highlight_rows(lines: &mut [Line<'static>], text: &str) {
    if text.trim().is_empty() {
        return;
    }
    let mut query = Query::new(text);
    let style = Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    for line in lines {
        let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        let content = plain.trim_start_matches([' ', '▸', '●', '▎']);
        let offset = plain.len() - content.len();
        let content = content.trim_end();
        let positions = query.indices(content);
        if !positions.is_empty() {
            let spans = std::mem::take(&mut line.spans);
            line.spans = highlight(spans, content, offset, &positions, style);
        }
    }
}

/// 【终端搜索】【着色】按 text 在 spans 中的字节偏移 offset 和命中字素 positions 叠加 style，返回分段后的文本。
pub(super) fn highlight(
    spans: Vec<Span<'static>>,
    text: &str,
    offset: usize,
    positions: &[u32],
    style: Style,
) -> Vec<Span<'static>> {
    // 1. 【终端搜索】【字素边界】匹配器返回字素序号，不能直接用作 UTF-8 字节偏移
    let mut indices = positions.iter().copied().peekable();
    let mut ranges = Vec::<std::ops::Range<usize>>::new();
    for (index, (pos, grapheme)) in text.grapheme_indices(true).enumerate() {
        let Some(&next) = indices.peek() else { break };
        if index != next as usize {
            continue;
        }
        indices.next();
        let start = offset + pos;
        let end = start + grapheme.len();
        if let Some(prev) = ranges.last_mut()
            && prev.end == start
        {
            prev.end = end;
        } else {
            ranges.push(start..end);
        }
    }
    if ranges.is_empty() {
        return spans;
    }

    // 2. 【终端搜索】【分段叠加】只切分有交集的片段，保留未命中部分与原始样式
    let mut out = Vec::with_capacity(spans.len() + ranges.len() * 2);
    let mut base = 0;
    for span in spans {
        let end = base + span.content.len();
        let mut cursor = 0;
        for range in &ranges {
            if range.start >= end {
                break;
            }
            if range.end <= base {
                continue;
            }
            let left = range.start.saturating_sub(base);
            let right = range.end.min(end) - base;
            if cursor < left {
                out.push(Span::styled(
                    span.content[cursor..left].to_string(),
                    span.style,
                ));
            }
            out.push(Span::styled(
                span.content[left..right].to_string(),
                span.style.patch(style),
            ));
            cursor = right;
        }
        if cursor == 0 {
            out.push(span);
        } else if cursor < span.content.len() {
            out.push(Span::styled(span.content[cursor..].to_string(), span.style));
        }
        base = end;
    }
    out
}
