//! 正文时间线行构建器与 Markdown 宽度缓存。

use std::collections::HashMap;

use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::theme;
use crate::transcript::{Entry, EntryKind, FoldSection, ThoughtDisplay, Transcript};
use crate::ui::sticky_fold::{MIN_STICKY_BLOCK_ROWS, StickyFoldAction, StickyFoldSpan};

mod cache;
mod code_mode;
mod compaction;
mod copy_meta;
mod fold;
mod goal_turn;
mod jev;
mod plan;
pub(crate) mod preview;
mod question;
#[cfg(test)]
mod question_tests;
mod read_group;
mod read_preview;
mod search;
mod search_parse;
mod search_render;
mod search_request;
#[cfg(test)]
mod search_tests;
mod subagent;
mod thought;
mod tool;
mod tool_image;
pub mod tool_labels;
#[cfg(test)]
mod tool_labels_tests;
mod tool_meta;
mod turn_fold;
mod user;
mod user_image;

pub use cache::MdCache;
pub use copy_meta::RowCopyMeta;
pub use fold::{InlineAction, InlineButton};
use thought::build_thought;
use tool::build_tool;
pub use tool_labels::ToolLabelStyle;
use user::{USER_TEXT_FOLD_LIMIT, build_user};

#[derive(Debug, Clone)]
pub struct RenderRow {
    pub entry_id: u64,
    pub spans: Vec<Span<'static>>,
    pub links: Vec<(u16, u16, String)>,
    pub buttons: Vec<InlineButton>,
    pub action: RowAction,
    pub copy_meta: RowCopyMeta,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAction {
    None,
    Toggle,
    ToggleReadGroup,
    ToggleTurnFold,
    Fold(FoldSection),
}

/// 正文时间线中的内联图片占位块（当整块完整落入视口且无弹窗遮挡时，叠加高清图形协议绘制）。
#[derive(Debug, Clone)]
pub struct BodyImageBlock {
    pub slot_key: String,
    pub row_index: usize,
    pub col_offset: u16,
    pub cols: u16,
    pub rows: u16,
    pub content_hash: u64,
    pub source: crate::term_image::ImageSource,
    /// 为 `true` 时在原生图形叠绘前清空该行半块占位像素；行内/表格公式本身已用透明空格占位，置 `false` 保护同行文本与表格竖线
    pub clear_halfblocks: bool,
    pub placement_kind: crate::term_image::PlacementKind,
}

pub struct BuiltBody {
    pub previews: Vec<preview::Target>,
    pub rows: Vec<RenderRow>,
    pub entry_starts: HashMap<u64, usize>,
    pub inline_images: Vec<BodyImageBlock>,
    /// 本帧所有高度达标且处于展开态的可折叠块纵向跨度（供顶部吸顶折叠标题条消费）
    pub sticky_folds: Vec<StickyFoldSpan>,
}

pub fn build_body(
    transcript: &Transcript,
    subagents: &[crate::subagent::Agent],
    visible_width: u16,
    busy: bool,
    elapsed_ms: u64,
    tool_labels: ToolLabelStyle,
    cache: &mut MdCache,
) -> BuiltBody {
    let width = visible_width.max(16);
    let mut rows = Vec::new();
    let mut previews = Vec::new();
    let mut entry_starts = HashMap::new();
    let mut inline_images = Vec::new();
    let mut sticky_folds = Vec::new();
    let mut active_turn_fold: Option<(u64, usize)> = None;

    let turn_folds = turn_fold::TurnFoldLookup::from_transcript(transcript);
    let entries = &transcript.entries;
    let mut idx = 0usize;
    let mut previous_kind = None;
    while idx < entries.len() {
        let mut skip_gap = false;
        // 0. 已完成回合最终助手正文前的过程：收起态直接跳至最终正文，展开态输出顶部控制条后继续绘制明细
        if let Some(jump_to) = turn_folds.render_at_start(
            idx,
            entries,
            width,
            busy,
            elapsed_ms,
            tool_labels,
            &mut entry_starts,
            &mut rows,
        ) {
            if let Some(next_idx) = jump_to {
                previous_kind = Some(&entries[next_idx - 1].kind);
                idx = next_idx;
                continue;
            }
            if let Some(fold) = turn_folds.by_start.get(&idx)
                && !rows.is_empty()
            {
                active_turn_fold = Some((fold.anchor_id, rows.len() - 1));
            }
            skip_gap = true;
        }
        // 0.1 已展开的过程明细在最终正文前追加底部收起行，避免长过程来回滚动寻找顶栏
        if let Some(&fold) = turn_folds.expanded_by_anchor.get(&idx) {
            turn_fold::build_expanded_turn_fold_footer(
                fold.anchor_id,
                width,
                tool_labels,
                &mut rows,
            );
            if let Some((anchor_id, start_row)) = active_turn_fold.take()
                && rows.len().saturating_sub(start_row) >= MIN_STICKY_BLOCK_ROWS
            {
                sticky_folds.push(StickyFoldSpan {
                    action: StickyFoldAction::TurnFold(anchor_id),
                    header_row: start_row,
                    start_row,
                    end_row: rows.len(),
                    depth: 0,
                    strip_rail: false,
                    label_override: None,
                });
            }
        }

        // 【上下文压缩】【过程显示】实时摘要保留到本轮折叠，历史空标记只在展开过程时占行
        if matches!(entries[idx].kind, EntryKind::ContextCompacted)
            && entries[idx].text.is_empty()
            && active_turn_fold.is_none()
        {
            idx += 1;
            continue;
        }
        let previous = previous_kind.replace(&entries[idx].kind);
        if let Some(previous) = previous.filter(|_| !skip_gap) {
            let need_gap = match (previous, &entries[idx].kind) {
                (
                    EntryKind::Tool {
                        expanded: prev_exp,
                        images: prev_imgs,
                        image_collapsed: prev_img_col,
                        ..
                    },
                    EntryKind::Tool { .. },
                ) => *prev_exp || (!prev_imgs.is_empty() && !*prev_img_col),
                // 【终端】【正文分隔】带文档顶栏分割线的助手消息自身已占 1 行分隔，避免与段前空行叠加成两行
                (_, EntryKind::Assistant { .. }) => !cache
                    .render(entries[idx].id, &entries[idx].text, width)
                    .cards
                    .first()
                    .is_some_and(|card| {
                        card.kind == crate::markdown::preview::Kind::Document && card.row == 0
                    }),
                _ => true,
            };
            if need_gap {
                rows.push(blank_row(entries[idx].id));
            }
        }

        // 连续 2 条及以上纯文本读取/文件搜索归并为紧凑「探索 aa bb cc」；展开后原地展示逐条明细
        if read_group::is_groupable_read_entry(&entries[idx], subagents) {
            let mut end = idx + 1;
            while end < entries.len()
                && read_group::is_groupable_read_entry(&entries[end], subagents)
            {
                end += 1;
            }
            if end - idx >= 2 {
                let group = &entries[idx..end];
                previous_kind = group.last().map(|entry| &entry.kind);
                let group_id = group[0].id;
                if !transcript.is_read_group_expanded(group_id) {
                    let row_start = rows.len();
                    for e in group {
                        entry_starts.insert(e.id, row_start);
                    }
                    read_group::build_collapsed_read_group(
                        group,
                        width,
                        busy,
                        elapsed_ms,
                        tool_labels,
                        &mut rows,
                    );
                    idx = end;
                    continue;
                }
                let group_header_row = rows.len();
                read_group::build_expanded_read_group_header(
                    group,
                    width,
                    busy,
                    elapsed_ms,
                    tool_labels,
                    &mut rows,
                );
                let child_width = width.saturating_sub(2).max(8);
                for entry in group {
                    let child_start = rows.len();
                    entry_starts.insert(entry.id, child_start);
                    if let EntryKind::Tool {
                        name,
                        title,
                        kind,
                        status,
                        raw_input,
                        output,
                        diffs,
                        images,
                        expanded,
                        image_collapsed,
                        ..
                    } = &entry.kind
                    {
                        build_tool(
                            entry.id,
                            transcript,
                            name,
                            title,
                            kind,
                            status,
                            raw_input.as_ref(),
                            output,
                            diffs,
                            images,
                            *expanded,
                            *image_collapsed,
                            child_width,
                            busy,
                            elapsed_ms,
                            tool_labels,
                            cache,
                            &mut rows,
                            &mut inline_images,
                        );
                        // 为展开的探索组子项添加柔和左侧导轨 `│ `，清晰标示层级归属
                        for row in &mut rows[child_start..] {
                            row.spans.insert(0, Span::styled("│ ", theme::faint()));
                            for (a, b, _) in &mut row.links {
                                *a = a.saturating_add(2);
                                *b = b.saturating_add(2);
                            }
                            for btn in &mut row.buttons {
                                btn.col_start = btn.col_start.saturating_add(2);
                                btn.col_end = btn.col_end.saturating_add(2);
                            }
                            row.copy_meta.content_left =
                                row.copy_meta.content_left.saturating_add(2);
                        }
                        let child_end = rows.len();
                        let child_open = *expanded || (!images.is_empty() && !*image_collapsed);
                        if child_open
                            && child_end.saturating_sub(child_start) >= MIN_STICKY_BLOCK_ROWS
                        {
                            sticky_folds.push(StickyFoldSpan {
                                action: StickyFoldAction::Entry(entry.id),
                                header_row: child_start,
                                start_row: child_start,
                                end_row: child_end,
                                depth: 2,
                                strip_rail: true,
                                label_override: None,
                            });
                        }
                    }
                }
                let group_end = rows.len();
                if group_end.saturating_sub(group_header_row) >= MIN_STICKY_BLOCK_ROWS {
                    sticky_folds.push(StickyFoldSpan {
                        action: StickyFoldAction::ReadGroup(group_id),
                        header_row: group_header_row,
                        start_row: group_header_row,
                        end_row: group_end,
                        depth: 1,
                        strip_rail: false,
                        label_override: None,
                    });
                }
                idx = end;
                continue;
            }
        }

        let entry = &entries[idx];
        let entry_start = rows.len();
        entry_starts.insert(entry.id, entry_start);
        match &entry.kind {
            EntryKind::User { images, .. } => build_user(
                entry,
                images,
                transcript
                    .fold_reveal(entry.id, FoldSection::UserText)
                    .effective_limit(USER_TEXT_FOLD_LIMIT),
                width,
                tool_labels,
                &mut rows,
                &mut inline_images,
            ),
            EntryKind::Thought {
                started,
                elapsed,
                display,
            } => build_thought(
                entry,
                transcript
                    .fold_reveal(entry.id, FoldSection::Thought)
                    .effective_limit(3),
                *started,
                *elapsed,
                *display,
                width,
                elapsed_ms,
                tool_labels,
                cache,
                &mut rows,
            ),
            EntryKind::Tool { expanded, name, .. }
                if crate::subagent::is_subagent_family_tool(name)
                    && subagents.iter().any(|agent| agent.entry_id == entry.id) =>
            {
                subagent::append(
                    entry.id,
                    subagents,
                    *expanded,
                    width,
                    tool_labels,
                    &mut rows,
                );
            }
            EntryKind::Tool {
                name,
                title,
                kind,
                status,
                raw_input,
                output,
                diffs,
                images,
                expanded,
                image_collapsed,
                ..
            } => build_tool(
                entry.id,
                transcript,
                name,
                title,
                kind,
                status,
                raw_input.as_ref(),
                output,
                diffs,
                images,
                *expanded,
                *image_collapsed,
                width,
                busy,
                elapsed_ms,
                tool_labels,
                cache,
                &mut rows,
                &mut inline_images,
            ),
            EntryKind::Assistant { done_line } => build_assistant(
                entry,
                done_line.as_deref(),
                width,
                tool_labels,
                cache,
                &mut rows,
                &mut inline_images,
                &mut previews,
            ),
            EntryKind::Plan { items, expanded } => plan::build_plan(
                entry.id,
                items,
                *expanded,
                width,
                busy,
                elapsed_ms,
                tool_labels,
                &mut rows,
            ),
            EntryKind::ContextCompacted => {
                rows.push(compaction::divider(entry.id, visible_width, tool_labels));
                compaction::build_summary(entry.id, &entry.text, visible_width, cache, &mut rows);
            }
            EntryKind::Notice { is_error } => build_notice(entry, *is_error, width, &mut rows),
            EntryKind::GoalTurn {
                round,
                tokens_used,
                token_budget,
                time_used_seconds,
            } => goal_turn::build_goal_turn(
                entry.id,
                *round,
                &entry.text,
                *tokens_used,
                *token_budget,
                *time_used_seconds,
                width,
                tool_labels,
                &mut rows,
            ),
        }
        let entry_end = rows.len();
        if entry_end.saturating_sub(entry_start) >= MIN_STICKY_BLOCK_ROWS {
            match &entry.kind {
                EntryKind::User { .. } => {
                    let limit = transcript
                        .fold_reveal(entry.id, FoldSection::UserText)
                        .effective_limit(USER_TEXT_FOLD_LIMIT);
                    if limit > USER_TEXT_FOLD_LIMIT {
                        let visible_lines = entry_end.saturating_sub(entry_start).saturating_sub(2);
                        let label = if crate::i18n::is_en(tool_labels) {
                            format!("Expanded user message ({visible_lines} lines)")
                        } else {
                            format!("展开的用户消息（共 {visible_lines} 行）")
                        };
                        sticky_folds.push(StickyFoldSpan {
                            action: StickyFoldAction::UserFold(entry.id),
                            header_row: entry_start.saturating_add(1),
                            start_row: entry_start,
                            end_row: entry_end,
                            depth: 1,
                            strip_rail: false,
                            label_override: Some(label),
                        });
                    }
                }
                EntryKind::Thought { display, .. } if *display != ThoughtDisplay::Collapsed => {
                    sticky_folds.push(StickyFoldSpan {
                        action: StickyFoldAction::Entry(entry.id),
                        header_row: entry_start,
                        start_row: entry_start,
                        end_row: entry_end,
                        depth: 1,
                        strip_rail: false,
                        label_override: None,
                    });
                }
                EntryKind::Tool {
                    expanded,
                    images,
                    image_collapsed,
                    ..
                } if *expanded || (!images.is_empty() && !*image_collapsed) => {
                    sticky_folds.push(StickyFoldSpan {
                        action: StickyFoldAction::Entry(entry.id),
                        header_row: entry_start,
                        start_row: entry_start,
                        end_row: entry_end,
                        depth: 1,
                        strip_rail: false,
                        label_override: None,
                    });
                }
                EntryKind::Plan { expanded: true, .. } => {
                    sticky_folds.push(StickyFoldSpan {
                        action: StickyFoldAction::Entry(entry.id),
                        header_row: entry_start,
                        start_row: entry_start,
                        end_row: entry_end,
                        depth: 1,
                        strip_rail: false,
                        label_override: None,
                    });
                }
                _ => {}
            }
        }
        idx += 1;
    }

    if let Some(text) = transcript.compaction_preview() {
        compaction::build_preview(
            text,
            transcript.compaction_retrying(),
            visible_width,
            tool_labels,
            cache,
            &mut rows,
        );
    }
    BuiltBody {
        previews,
        rows,
        entry_starts,
        inline_images,
        sticky_folds,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_assistant(
    entry: &Entry,
    done_line: Option<&str>,
    width: u16,
    tool_labels: ToolLabelStyle,
    cache: &mut MdCache,
    out: &mut Vec<RenderRow>,
    inline_images: &mut Vec<BodyImageBlock>,
    previews: &mut Vec<preview::Target>,
) {
    let base_row = out.len();
    let focus = cache.preview_focus();
    let md = cache.render(entry.id, &entry.text, width);
    let mut cards = md.cards.iter().peekable();
    for (index, line) in md.lines.iter().enumerate() {
        if let Some(card) = cards.next_if(|card| card.row == index) {
            let focused = focus == Some((entry.id, card.id));
            let target = preview::Target::new(entry.id, base_row, card, line.lead.len(), focused);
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
            .map(|s| u16::try_from(s.content.width()).unwrap_or(0))
            .sum();
        let links = line
            .folded
            .links
            .iter()
            .map(|(a, b, url)| {
                (
                    a.saturating_add(lead_w),
                    b.saturating_add(lead_w),
                    url.clone(),
                )
            })
            .collect();
        out.push(RenderRow {
            entry_id: entry.id,
            spans: line.to_spans(),
            links,
            buttons: Vec::new(),
            action: RowAction::None,
            copy_meta: RowCopyMeta::from_folded(line.content_offset, line.decorative, &line.folded),
        });
    }
    for (idx, img) in md.images.iter().enumerate() {
        inline_images.push(BodyImageBlock {
            slot_key: format!("md:{}:{}:{idx}", entry.id, img.kind_label),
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

    if let Some(meta) = done_line {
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
}

fn build_notice(entry: &Entry, is_error: bool, width: u16, out: &mut Vec<RenderRow>) {
    let style = if is_error {
        theme::error()
    } else {
        theme::dim()
    };
    let prefix = if is_error { "✕ " } else { "• " };
    let inner_w = usize::from(width.saturating_sub(2)).max(1);
    let clean = crate::sanitize::sanitize_multiline(&entry.text, 4);
    for (i, raw) in clean.lines().enumerate() {
        let cells: Vec<&str> = raw.graphemes(true).collect();
        let ranges = linebreak::lines(&cells, inner_w);
        let total = ranges.len();
        for (j, r) in ranges.into_iter().enumerate() {
            let (wrap_core_width, wrap_trailing_ws) =
                linebreak::soft_wrap_tail(&cells[r.clone()], j + 1 < total);
            let lead = if i == 0 && j == 0 { prefix } else { "  " };
            out.push(RenderRow {
                entry_id: entry.id,
                spans: vec![
                    Span::styled(lead, style),
                    Span::styled(cells[r].concat(), style),
                ],
                links: Vec::new(),
                buttons: Vec::new(),
                action: RowAction::None,
                copy_meta: RowCopyMeta::wrapped(2, j > 0, wrap_core_width, wrap_trailing_ws),
            });
        }
    }
}

fn blank_row(entry_id: u64) -> RenderRow {
    RenderRow {
        entry_id,
        spans: Vec::new(),
        links: Vec::new(),
        buttons: Vec::new(),
        action: RowAction::None,
        copy_meta: RowCopyMeta::default(),
    }
}
