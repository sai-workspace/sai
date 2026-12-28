//! 【终端界面】【用户消息】绘制文本、图片与展开控件。

use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;

use super::{BodyImageBlock, RenderRow, RowAction, RowCopyMeta, ToolLabelStyle, fold, user_image};
use crate::linebreak;
use crate::theme;
use crate::transcript::{Entry, FoldSection};

/// 用户消息文字区默认最多展示的视觉行数，超出后折叠并提供步进/全文展开与收起入口。
pub(super) const USER_TEXT_FOLD_LIMIT: usize = 8;

/// 为折叠操作条补齐用户消息左侧 `┃ ` 竖条并平移内部行内按钮的列范围。
fn wrap_user_bar_row(mut row: RenderRow, bar: &Span<'static>) -> RenderRow {
    row.spans.insert(0, bar.clone());
    for (a, b, _) in &mut row.links {
        *a = a.saturating_add(2);
        *b = b.saturating_add(2);
    }
    for btn in &mut row.buttons {
        btn.col_start = btn.col_start.saturating_add(2);
        btn.col_end = btn.col_end.saturating_add(2);
    }
    row.copy_meta.content_left = 2;
    row.copy_meta.decorative = true;
    row
}

/// 【终端界面】【用户消息】按 width、text_limit 和 tool_labels 绘制 entry 及 images，将正文与预览写入 out 和 inline_images。
pub(super) fn build_user(
    entry: &Entry,
    images: &[crate::transcript::ImageChip],
    text_limit: usize,
    width: u16,
    tool_labels: ToolLabelStyle,
    out: &mut Vec<RenderRow>,
    inline_images: &mut Vec<BodyImageBlock>,
) {
    let bar = Span::styled("┃ ", theme::user_bar());
    let inner_w = usize::from(width.saturating_sub(2)).max(1);
    let surface = theme::palette().surface;
    let chip_style = if surface == ratatui::style::Color::Reset {
        theme::md_image()
            .add_modifier(ratatui::style::Modifier::BOLD | ratatui::style::Modifier::UNDERLINED)
    } else {
        theme::md_image().bg(surface)
    };

    out.push(RenderRow {
        entry_id: entry.id,
        spans: vec![bar.clone()],
        links: Vec::new(),
        buttons: Vec::new(),
        action: RowAction::None,
        copy_meta: RowCopyMeta::decorative_line(2),
    });
    let fallback_labels = (entry.text.trim().is_empty() && !images.is_empty()).then(|| {
        images
            .iter()
            .map(|c| c.label.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    });
    let display_text = fallback_labels
        .as_deref()
        .unwrap_or_else(|| entry.text.trim_matches('\n'));

    // 1. 【终端界面】【折叠文本】统计所有视觉行，只为当前展开范围生成样式与交互信息
    let clean_display = crate::sanitize::sanitize_multiline(display_text, 4);
    let mut total_text_rows = 0usize;
    for raw_line in clean_display.split('\n') {
        let cells: Vec<&str> = raw_line.graphemes(true).collect();
        let ranges = linebreak::lines(&cells, inner_w);
        let total_wraps = ranges.len();
        let visible = text_limit.saturating_sub(total_text_rows);
        total_text_rows += total_wraps;
        for (wrap_idx, range) in ranges.into_iter().take(visible).enumerate() {
            let (wrap_core_width, wrap_trailing_ws) =
                linebreak::soft_wrap_tail(&cells[range.clone()], wrap_idx + 1 < total_wraps);
            let text = cells[range].concat();
            let (styled_spans, line_buttons, line_links) =
                user_image::style_user_image_chips(&text, images, chip_style, 2);
            let mut spans = Vec::with_capacity(1 + styled_spans.len());
            spans.push(bar.clone());
            spans.extend(styled_spans);
            out.push(RenderRow {
                entry_id: entry.id,
                spans,
                links: line_links,
                buttons: line_buttons,
                action: RowAction::None,
                copy_meta: RowCopyMeta::wrapped(2, wrap_idx > 0, wrap_core_width, wrap_trailing_ws),
            });
        }
    }

    let omitted = total_text_rows.saturating_sub(text_limit);

    let inner_bar_w = width.saturating_sub(2).max(10);
    if omitted > 0 {
        if let Some(fold_row) = fold::action_bar(
            entry.id,
            fold::ActionBarOptions {
                fold: Some((FoldSection::UserText, omitted)),
                show_full_file: false,
                show_collapse: text_limit > USER_TEXT_FOLD_LIMIT,
                width: inner_bar_w,
                tool_labels,
            },
        ) {
            out.push(wrap_user_bar_row(fold_row, &bar));
        }
    } else if total_text_rows > USER_TEXT_FOLD_LIMIT {
        out.push(wrap_user_bar_row(
            fold::collapse_bar(entry.id, inner_bar_w, tool_labels),
            &bar,
        ));
    }

    user_image::push_user_image_controls_and_previews(
        entry.id,
        images,
        &bar,
        width,
        tool_labels,
        out,
        inline_images,
    );
    out.push(RenderRow {
        entry_id: entry.id,
        spans: vec![bar],
        links: Vec::new(),
        buttons: Vec::new(),
        action: RowAction::None,
        copy_meta: RowCopyMeta::decorative_line(2),
    });
}
