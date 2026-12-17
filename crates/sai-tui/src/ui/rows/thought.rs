//! 【正文渲染】【思考块】构建思考过程时间线行（支持收起速览、末尾预览、步进展开与无损软折行复制）。

use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::theme;
use crate::transcript::{Entry, FoldSection, ThoughtDisplay, format_duration, format_short};

use super::fold;
use super::{MdCache, RenderRow, RowAction, RowCopyMeta, ToolLabelStyle};

/// 构建思考块渲染行：常态展示末尾 3 行，支持点击完全收起为单行或展开全部正文。
///
/// 参数:
/// - `entry`: 思考时间线条目
/// - `preview_limit`: 预览态最多展示的末尾视觉行数
/// - `started`: 思考起始单调时钟
/// - `elapsed`: 思考已完成时的持续时长（运行中为 `None`）
/// - `display`: 当前展示模式（收起 / 预览 / 展开）
/// - `width`: 正文可用列宽
/// - `elapsed_ms`: 当前帧动画毫秒计数
/// - `tool_labels`: 双语界面标签风格
/// - `cache`: 多级渲染缓存
/// - `out`: 输出视觉行缓冲区
#[allow(clippy::too_many_arguments)]
pub(super) fn build_thought(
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
    let rest_clipped =
        linebreak::clip(&rest_header, u16::try_from(rest_budget).unwrap_or(u16::MAX));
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
            let clean_preview = linebreak::clip(
                &preview_line,
                u16::try_from(preview_room).unwrap_or(u16::MAX),
            );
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
        action: if has_body {
            RowAction::Toggle
        } else {
            RowAction::None
        },
        copy_meta: RowCopyMeta::default(),
    });

    // 2. 完全收起态或无正文时到此结束，严格只占 1 行
    if is_collapsed || !has_body {
        return;
    }

    // 3. 常态预览末尾 3 行（支持步进展开），展开态展示完整正文并保留软折行无损复制元信息
    let inner_w = usize::from(width.saturating_sub(2)).max(1);
    let wrapped = cache.wrap_thought(entry.id, trimmed, inner_w);
    let slice_start = if is_expanded || wrapped.len() <= preview_limit {
        0
    } else {
        wrapped.len() - preview_limit
    };
    let shown = &wrapped[slice_start..];

    let has_top_fold = !is_expanded && wrapped.len() > preview_limit;
    let show_bottom_collapse = is_expanded || preview_limit > 3;
    if has_top_fold
        && let Some(bar) = fold::action_bar(
            entry.id,
            fold::ActionBarOptions {
                fold: Some((FoldSection::Thought, wrapped.len() - preview_limit)),
                show_full_file: false,
                // 若底部已有收起条则顶部不再重复「▴ 收起」，消除上下双收起按钮
                show_collapse: !show_bottom_collapse,
                width,
                tool_labels,
            },
        )
    {
        out.push(bar);
    }

    for (idx, line) in shown.iter().enumerate() {
        // 截断窗口首行强制不拼接前序被隐藏行，其余续行完整保留软折行拼接与精确空白
        let join_previous = if idx == 0 && slice_start > 0 {
            false
        } else {
            line.join_previous
        };
        out.push(RenderRow {
            entry_id: entry.id,
            spans: vec![
                Span::styled("│ ", theme::faint()),
                Span::styled(line.text.clone(), theme::thought()),
            ],
            links: Vec::new(),
            buttons: Vec::new(),
            action: RowAction::Toggle,
            copy_meta: RowCopyMeta::wrapped(
                2,
                join_previous,
                line.wrap_core_width,
                line.wrap_trailing_ws.clone(),
            ),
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
