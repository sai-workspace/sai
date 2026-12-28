//! 【终端界面】【助手消息】绘制普通回复、手动压缩回执和回合统计。

use ratatui::text::Span;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

use super::{
    BodyImageBlock, Entry, MdCache, RenderRow, RowAction, RowCopyMeta, ToolLabelStyle, blank_row,
    compaction, preview,
};
use crate::{linebreak, markdown::MdRenderResult, theme};

/// 【终端界面】【助手正文】将 entry 按 width 和 tool_labels 排版到 out，使用 cache 并登记 inline_images 和 previews。
/// expanded 仅用于手动压缩回执，prepared 复用判断间距时生成的排版，返回值为空。
#[allow(clippy::too_many_arguments)]
pub(super) fn build(
    entry: &Entry,
    expanded: Option<bool>,
    prepared: Option<Arc<MdRenderResult>>,
    width: u16,
    tool_labels: ToolLabelStyle,
    cache: &mut MdCache,
    out: &mut Vec<RenderRow>,
    inline_images: &mut Vec<BodyImageBlock>,
    previews: &mut Vec<preview::Target>,
) {
    // 1. 【上下文压缩】【手动回执】保留压缩前后的用量，正文沿用助手 Markdown 的复制和链接操作
    let entry_id = entry.id;
    let mut text = entry.text.as_str();
    if let Some(expanded) = expanded
        && let Some((title, summary)) = text.split_once("\n\n")
    {
        out.push(compaction::completed(entry_id, title, width, expanded));
        if !expanded {
            return;
        }
        text = summary;
    }
    // 2. 【终端界面】【回复正文】按正文起始行定位图片、链接和预览操作
    let width = width.max(16);
    let base_row = out.len();
    let focus = cache.preview_focus();
    let md = prepared.unwrap_or_else(|| cache.render(entry_id, text, width));
    let mut cards = md.cards.iter().peekable();
    for (index, line) in md.lines.iter().enumerate() {
        if let Some(card) = cards.next_if(|card| card.row == index) {
            let focused = focus == Some((entry_id, card.id));
            let target = preview::Target::new(entry_id, base_row, card, line.lead.len(), focused);
            out.push(preview::header(
                &target,
                &line.lead,
                width,
                tool_labels,
                false,
            ));
            previews.push(target);
            continue;
        }
        let lead_w: u16 = line
            .lead
            .iter()
            .map(|span| u16::try_from(span.content.width()).unwrap_or(0))
            .sum();
        let links = line
            .folded
            .links
            .iter()
            .map(|(start, end, url)| {
                (
                    start.saturating_add(lead_w),
                    end.saturating_add(lead_w),
                    url.clone(),
                )
            })
            .collect();
        out.push(RenderRow {
            entry_id,
            spans: line.to_spans(),
            links,
            buttons: Vec::new(),
            action: RowAction::None,
            copy_meta: RowCopyMeta::from_folded(line.content_offset, line.decorative, &line.folded),
        });
    }
    for (idx, img) in md.images.iter().enumerate() {
        inline_images.push(BodyImageBlock {
            slot_key: format!("md:{}:{}:{idx}", entry_id, img.kind_label),
            row_index: base_row.saturating_add(img.row_index),
            col_offset: img.col_offset,
            cols: img.cols,
            rows: img.rows,
            content_hash: img.content_hash,
            source: img.source.clone(),
            clear_halfblocks: img.clear_halfblocks,
            placement_kind: img.placement_kind,
        });
    }
}

/// 【终端界面】【回合结束】为 entry 按 width 和 tool_labels 向 out 追加耗时等统计信息 meta，无返回值。
pub(super) fn build_done_line(
    entry: &Entry,
    meta: &str,
    width: u16,
    tool_labels: ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    if !entry.text.trim().is_empty() {
        out.push(blank_row(entry.id));
    }
    let localized = crate::i18n::localize_done_line(meta, tool_labels);
    out.push(RenderRow {
        entry_id: entry.id,
        spans: vec![Span::styled(
            linebreak::clip(&localized, width),
            theme::faint(),
        )],
        links: Vec::new(),
        buttons: Vec::new(),
        action: RowAction::None,
        copy_meta: RowCopyMeta {
            decorative: true,
            ..Default::default()
        },
    });
}
