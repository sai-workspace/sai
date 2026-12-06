//! 正文时间线行构建器与 Markdown 宽度缓存。

use std::collections::HashMap;

use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::theme;
use crate::transcript::{
    Entry, EntryKind, FoldSection, ThoughtDisplay, Transcript, format_duration, format_short,
};

mod cache;
mod fold;
mod jev;
mod plan;
mod question;
mod read_group;
mod read_preview;
mod subagent;
mod tool;
mod tool_image;
pub mod tool_labels;
#[cfg(test)]
mod tool_labels_tests;
mod tool_meta;
mod turn_fold;
mod user_image;

pub use cache::MdCache;
pub use fold::{InlineAction, InlineButton};
pub use tool_labels::ToolLabelStyle;
use tool::build_tool;

#[derive(Debug, Clone, Copy, Default)]
pub struct RowCopyMeta {
    /// 正文起始列偏移（相对 `body_area.x`，划词复制时自动跳过左侧装饰列）
    pub content_left: u16,
    /// 纯装饰行（如代码块语言标签行、用户消息上下空边框），多行框选时自动跳过
    pub decorative: bool,
    /// 软折行产生的续行，复制时无缝拼接到上一行
    pub join_previous: bool,
}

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
    pub rows: Vec<RenderRow>,
    pub entry_starts: HashMap<u64, usize>,
    pub inline_images: Vec<BodyImageBlock>,
}

pub fn build_body(
    transcript: &Transcript,
    subagents: &[crate::subagent::Agent],
    width: u16,
    busy: bool,
    elapsed_ms: u64,
    tool_labels: ToolLabelStyle,
    cache: &mut MdCache,
) -> BuiltBody {
    let width = width.max(16);
    let mut rows = Vec::new();
    let mut entry_starts = HashMap::new();
    let mut inline_images = Vec::new();

    let turn_folds = turn_fold::TurnFoldLookup::from_transcript(transcript);
    let entries = &transcript.entries;
    let mut idx = 0usize;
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
                idx = next_idx;
                continue;
            }
            skip_gap = true;
        }
        // 0.1 已展开的过程明细在最终正文前追加底部收起行，避免长过程来回滚动寻找顶栏
        if let Some(&fold) = turn_folds.expanded_by_anchor.get(&idx) {
            turn_fold::build_expanded_turn_fold_footer(fold.anchor_id, width, tool_labels, &mut rows);
        }

        if idx > 0 && !skip_gap {
            let need_gap = match (&entries[idx - 1].kind, &entries[idx].kind) {
                (
                    EntryKind::Tool {
                        expanded: prev_exp,
                        images: prev_imgs,
                        image_collapsed: prev_img_col,
                        ..
                    },
                    EntryKind::Tool { .. },
                ) => *prev_exp || (!prev_imgs.is_empty() && !*prev_img_col),
                _ => true,
            };
            if need_gap {
                rows.push(blank_row(entries[idx].id));
            }
        }

        // 连续 2 条及以上纯文本读取归并为紧凑「探索 aa bb cc」；展开后原地展示逐条「读取 ...」
        if read_group::is_groupable_read_entry(&entries[idx], subagents) {
            let mut end = idx + 1;
            while end < entries.len()
                && read_group::is_groupable_read_entry(&entries[end], subagents)
            {
                end += 1;
            }
            if end - idx >= 2 {
                let group = &entries[idx..end];
                let group_id = group[0].id;
                if !transcript.is_read_group_expanded(group_id) {
                    let row_start = rows.len();
                    for e in group {
                        entry_starts.insert(e.id, row_start);
                    }
                    read_group::build_collapsed_read_group(group, width, busy, elapsed_ms, tool_labels, &mut rows);
                    idx = end;
                    continue;
                }
                read_group::build_expanded_read_group_header(group, width, busy, elapsed_ms, tool_labels, &mut rows);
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
                            row.copy_meta.content_left = row.copy_meta.content_left.saturating_add(2);
                        }
                    }
                }
                idx = end;
                continue;
            }
        }

        let entry = &entries[idx];
        entry_starts.insert(entry.id, rows.len());
        match &entry.kind {
            EntryKind::User { images } => build_user(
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
            EntryKind::Tool { expanded, name, .. } if crate::subagent::is_subagent_family_tool(name)
                && subagents.iter().any(|agent| agent.entry_id == entry.id) => {
                subagent::append(entry.id, subagents, *expanded, width, tool_labels, &mut rows);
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
            EntryKind::Assistant { done_line } => {
                build_assistant(
                    entry,
                    done_line.as_deref(),
                    width,
                    tool_labels,
                    cache,
                    &mut rows,
                    &mut inline_images,
                )
            }
            EntryKind::Plan { items, expanded } => {
                plan::build_plan(
                    entry.id,
                    items,
                    *expanded,
                    width,
                    busy,
                    elapsed_ms,
                    tool_labels,
                    &mut rows,
                )
            }
            EntryKind::Notice { is_error } => build_notice(entry, *is_error, width, &mut rows),
        }
        idx += 1;
    }

    BuiltBody {
        rows,
        entry_starts,
        inline_images,
    }
}

/// 用户消息文字区默认最多展示的视觉行数，超出后折叠并提供步进/全文展开与收起入口。
const USER_TEXT_FOLD_LIMIT: usize = 8;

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

fn build_user(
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
        theme::md_image().add_modifier(
            ratatui::style::Modifier::BOLD | ratatui::style::Modifier::UNDERLINED,
        )
    } else {
        theme::md_image().bg(surface)
    };

    out.push(RenderRow {
        entry_id: entry.id,
        spans: vec![bar.clone()],
        links: Vec::new(),
        buttons: Vec::new(),
        action: RowAction::None,
        copy_meta: RowCopyMeta {
            content_left: 2,
            decorative: true,
            join_previous: false,
        },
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

    // 1. 先按可用宽度折出全部文字视觉行，超过 8 行时自动折叠并提供展开/收起条
    let clean_display = crate::sanitize::sanitize_multiline(display_text, 4);
    let mut text_rows = Vec::new();
    for raw_line in clean_display.split('\n') {
        let cells: Vec<&str> = raw_line.graphemes(true).collect();
        for (wrap_idx, range) in linebreak::lines(&cells, inner_w).into_iter().enumerate() {
            let text = cells[range].concat();
            let (styled_spans, line_buttons, line_links) =
                user_image::style_user_image_chips(&text, images, chip_style, 2);
            let mut spans = Vec::with_capacity(1 + styled_spans.len());
            spans.push(bar.clone());
            spans.extend(styled_spans);
            text_rows.push(RenderRow {
                entry_id: entry.id,
                spans,
                links: line_links,
                buttons: line_buttons,
                action: RowAction::None,
                copy_meta: RowCopyMeta {
                    content_left: 2,
                    decorative: false,
                    join_previous: wrap_idx > 0,
                },
            });
        }
    }

    let total_text_rows = text_rows.len();
    let omitted = total_text_rows.saturating_sub(text_limit);
    out.extend(text_rows.into_iter().take(text_limit));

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
        copy_meta: RowCopyMeta {
            content_left: 2,
            decorative: true,
            join_previous: false,
        },
    });
}

/// 构建思考块渲染行：常态展示末尾 3 行，支持点击完全收起为单行或展开全部正文。
#[allow(clippy::too_many_arguments)]
fn build_thought(
    entry: &Entry,
    preview_limit: usize,
    started: std::time::Instant,
    elapsed: Option<std::time::Duration>,
    display: ThoughtDisplay,
    width: u16,
    elapsed_ms: u64,
    tool_labels: ToolLabelStyle,
    cache: &mut MdCache,
    out: &mut Vec<RenderRow>,
) {
    let busy = elapsed.is_none();
    let dur = elapsed.unwrap_or_else(|| started.elapsed());
    let (icon, icon_style) = if busy {
        let cell = crate::ui::motion::think_indicator(elapsed_ms);
        (cell.glyph, cell.style)
    } else {
        ("◇", theme::dim())
    };
    let word = tool_labels.thought_label(busy);
    let trimmed = entry.text.trim();
    let has_body = !trimmed.is_empty();
    let is_collapsed = display == ThoughtDisplay::Collapsed;
    let is_expanded = display == ThoughtDisplay::Expanded;
    let est_tokens = trimmed.chars().count() as u64 / 3;
    let mut rest_header = format!("{word} · {}", format_duration(dur));
    if est_tokens > 0 {
        rest_header.push_str(&format!(" · {}", format_short(est_tokens)));
    }
    let hint = if !has_body {
        ""
    } else if is_collapsed {
        " ▸"
    } else {
        " ▾"
    };
    let header_style = if busy { theme::accent() } else { theme::dim() };

    // 1. 拼装单行标题（Logic 推理符号单独着色，避免影响标题文字可读性），收起态在同行右侧保留暗色速览
    let hint_w = hint.width();
    let icon_prefix = format!("{icon} ");
    let icon_w = icon_prefix.width();
    let max_header_w = usize::from(width).saturating_sub(hint_w + 1).max(6);
    let rest_budget = max_header_w.saturating_sub(icon_w).max(4);
    let rest_clipped = linebreak::clip(&rest_header, u16::try_from(rest_budget).unwrap_or(u16::MAX));
    let mut header_spans = vec![
        Span::styled(icon_prefix, icon_style),
        Span::styled(rest_clipped.clone(), header_style),
    ];
    if is_collapsed && has_body {
        let used_w = icon_w + rest_clipped.width();
        let preview_room = max_header_w.saturating_sub(used_w + 3);
        if preview_room >= 8
            && let Some(preview_line) = extract_thought_inline_preview(trimmed, busy)
        {
            let clean_preview =
                linebreak::clip(&preview_line, u16::try_from(preview_room).unwrap_or(u16::MAX));
            if !clean_preview.is_empty() {
                header_spans.push(Span::styled(" · ", theme::faint()));
                header_spans.push(Span::styled(clean_preview, theme::thought()));
            }
        }
    }
    if !hint.is_empty() {
        header_spans.push(Span::styled(hint, theme::faint()));
    }

    out.push(RenderRow {
        entry_id: entry.id,
        spans: header_spans,
        links: Vec::new(),
        buttons: Vec::new(),
        action: if has_body { RowAction::Toggle } else { RowAction::None },
        copy_meta: RowCopyMeta::default(),
    });

    // 2. 完全收起态或无正文时到此结束，严格只占 1 行
    if is_collapsed || !has_body {
        return;
    }

    // 3. 常态预览末尾 3 行（支持步进展开），展开态展示完整正文
    let inner_w = usize::from(width.saturating_sub(2)).max(1);
    let wrapped = cache.wrap_thought(entry.id, trimmed, inner_w);
    let shown: &[String] = if is_expanded || wrapped.len() <= preview_limit {
        wrapped
    } else {
        &wrapped[wrapped.len() - preview_limit..]
    };

    let has_top_fold = !is_expanded && wrapped.len() > preview_limit;
    let show_bottom_collapse = is_expanded || preview_limit > 3;
    if has_top_fold {
        if let Some(bar) = fold::action_bar(
            entry.id,
            fold::ActionBarOptions {
                fold: Some((FoldSection::Thought, wrapped.len() - preview_limit)),
                show_full_file: false,
                // 若底部已有收起条则顶部不再重复「▴ 收起」，消除上下双收起按钮
                show_collapse: !show_bottom_collapse,
                width,
                tool_labels,
            },
        ) {
            out.push(bar);
        }
    }

    for line in shown {
        out.push(RenderRow {
            entry_id: entry.id,
            spans: vec![
                Span::styled("│ ", theme::faint()),
                Span::styled(line.clone(), theme::thought()),
            ],
            links: Vec::new(),
            buttons: Vec::new(),
            action: RowAction::Toggle,
            copy_meta: RowCopyMeta {
                content_left: 2,
                decorative: false,
                join_previous: false,
            },
        });
    }

    // 展开态或已步进展开超过默认 3 行时，在底部提供收起按钮（点击直接缩回单行）
    if show_bottom_collapse {
        out.push(fold::collapse_bar(entry.id, width, tool_labels));
    }
}

/// 提取思考块单行收起时的同行速览文本：流式思考中取最新非空行，完成后取首条有效语义行并剥离前导 Markdown 符号。
///
/// 参数:
/// - `trimmed`: 已去除首尾空白的思考正文
/// - `busy`: 当前是否仍在流式思考中
///
/// 返回:
/// - 清洗后的单行速览文本；无可读正文时返回 `None`
fn extract_thought_inline_preview(trimmed: &str, busy: bool) -> Option<String> {
    let pick = |line: &str| -> Option<String> {
        let stripped = line
            .trim()
            .trim_start_matches(['#', '>', '-', '*', '+'])
            .trim()
            .replace("**", "")
            .replace("__", "")
            .replace('`', "");
        let clean = crate::sanitize::sanitize_inline(&stripped);
        let clean = clean.trim();
        if clean.is_empty() {
            None
        } else {
            Some(clean.to_string())
        }
    };
    if busy {
        trimmed.lines().rev().find_map(pick)
    } else {
        trimmed.lines().find_map(pick)
    }
}

fn build_assistant(
    entry: &Entry,
    done_line: Option<&str>,
    width: u16,
    tool_labels: ToolLabelStyle,
    cache: &mut MdCache,
    out: &mut Vec<RenderRow>,
    inline_images: &mut Vec<BodyImageBlock>,
) {
    let base_row = out.len();
    let md = cache.render(entry.id, &entry.text, width);
    for line in &md.lines {
        let lead_w: u16 = line
            .lead
            .iter()
            .map(|s| u16::try_from(s.content.width()).unwrap_or(0))
            .sum();
        let links = line
            .folded
            .links
            .iter()
            .map(|(a, b, url)| (a.saturating_add(lead_w), b.saturating_add(lead_w), url.clone()))
            .collect();
        out.push(RenderRow {
            entry_id: entry.id,
            spans: line.to_spans(),
            links,
            buttons: Vec::new(),
            action: RowAction::None,
            copy_meta: RowCopyMeta {
                content_left: line.content_offset,
                decorative: line.decorative,
                join_previous: line.folded.joined,
            },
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
    let style = if is_error { theme::error() } else { theme::dim() };
    let prefix = if is_error { "✕ " } else { "• " };
    let inner_w = usize::from(width.saturating_sub(2)).max(1);
    let clean = crate::sanitize::sanitize_multiline(&entry.text, 4);
    for (i, raw) in clean.lines().enumerate() {
        let cells: Vec<&str> = raw.graphemes(true).collect();
        for (j, r) in linebreak::lines(&cells, inner_w).into_iter().enumerate() {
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
                copy_meta: RowCopyMeta {
                    content_left: 2,
                    decorative: false,
                    join_previous: j > 0,
                },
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
