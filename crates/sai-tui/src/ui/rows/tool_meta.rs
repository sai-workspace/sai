//! 工具标题的代码高亮与截断，以及工具明细行的绘制。

use ratatui::style::Style;
use ratatui::text::Span;
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::markdown;
use crate::sanitize;
use crate::theme;
use crate::transcript::FoldSection;

use super::fold::{self, ActionBarOptions};
use super::{RenderRow, RowAction, RowCopyMeta};

pub(super) fn extract_command_text(
    name: &str,
    kind: &str,
    title: &str,
    raw_input: Option<&Value>,
) -> Option<String> {
    // 1. 排除 MCP、终端控制与子代理等非 Shell 工具，避免出现伪 `$ ` 命令提示符
    if crate::acp::tool_norm::is_non_shell_tool(name, kind) {
        return None;
    }
    // 2. 兼容字符串与 Codex 数组形式的命令入参，并自动剥离外层 `bash -lc`
    if let Some(cmd) = crate::acp::tool_norm::extract_shell_command_from_input(raw_input) {
        return Some(cmd);
    }
    let is_exec = kind == "execute"
        || matches!(
            name.to_ascii_lowercase().as_str(),
            "run_command" | "execute" | "shell" | "bash" | "powershell" | "terminal"
        );
    if is_exec {
        let trimmed = title.trim();
        let unquoted = if trimmed.len() >= 2 && trimmed.starts_with('`') && trimmed.ends_with('`') {
            trimmed[1..trimmed.len() - 1].trim()
        } else {
            trimmed
        };
        let cleaned = unquoted.strip_prefix("$ ").unwrap_or(unquoted).trim();
        if !cleaned.is_empty() && !cleaned.eq_ignore_ascii_case(name) {
            return Some(cleaned.to_string());
        }
    }
    None
}

/// 【正文渲染】【命令预览】清洗并高亮单行 Shell 命令 cmd，返回不超过 max_width 列的片段。
pub(super) fn clip_highlighted_shell(cmd: &str, max_width: usize) -> Vec<Span<'static>> {
    let clean = sanitize::sanitize_inline(cmd);
    clip_highlighted(
        markdown::code::highlight_shell_line(&clean, None),
        max_width,
    )
}

/// 【正文渲染】【代码预览】按终端列宽 max_width 裁剪已着色的 pieces，返回保留原色的标题片段。
pub(super) fn clip_highlighted(
    pieces: Vec<markdown::inline::Piece>,
    max_width: usize,
) -> Vec<Span<'static>> {
    if max_width == 0 {
        return Vec::new();
    }
    // 1. 【正文渲染】【代码预览】内容完整时直接移交各片段的文本
    let total_w: usize = pieces.iter().map(|p| p.text.width()).sum();
    if total_w <= max_width {
        return pieces
            .into_iter()
            .map(|p| Span::styled(p.text, p.style))
            .collect();
    }
    // 2. 【正文渲染】【代码预览】为省略号留出一列，按字素边界截断最后一个可见片段
    let budget = max_width - 1;
    let mut used = 0usize;
    let mut out = Vec::new();
    'outer: for p in pieces {
        let mut buf = String::new();
        for g in p.text.graphemes(true) {
            let w = g.width();
            if used + w > budget {
                if !buf.is_empty() {
                    out.push(Span::styled(buf, p.style));
                }
                break 'outer;
            }
            buf.push_str(g);
            used += w;
        }
        if !buf.is_empty() {
            out.push(Span::styled(buf, p.style));
        }
    }
    out.push(Span::styled("…", theme::faint()));
    out
}

/// 将展开后的命令明细按 `sai` 风格逐行做 Shell 语法高亮，并在必要时附带操作条。
#[allow(clippy::too_many_arguments)]
pub(super) fn push_highlighted_command_lines(
    entry_id: u64,
    cmd: &str,
    inner_w: usize,
    max_lines: usize,
    include_collapse: bool,
    width: u16,
    tool_labels: super::ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    let clean_cmd = sanitize::sanitize_multiline(cmd, 4);
    let lang = markdown::code::detect_shell_language(&clean_cmd);
    let body_w = inner_w.saturating_sub(2).max(4);
    let mut rendered_rows: Vec<(Vec<Span<'static>>, RowCopyMeta)> = Vec::new();
    for (line_idx, raw_line) in clean_cmd.lines().enumerate() {
        let pieces = markdown::code::highlight_shell_line(raw_line, Some(lang));
        let folded = markdown::inline::fold(&pieces, body_w as u16);
        for (wrap_idx, fl) in folded.into_iter().enumerate() {
            let copy_meta = RowCopyMeta::from_folded(4, false, &fl);
            let mut spans = vec![Span::styled("│ ", theme::faint())];
            if line_idx == 0 && wrap_idx == 0 {
                spans.push(Span::styled("$ ", theme::picked()));
            } else {
                spans.push(Span::raw("  "));
            }
            spans.extend(fl.spans);
            rendered_rows.push((spans, copy_meta));
        }
    }
    let omitted = rendered_rows.len().saturating_sub(max_lines);
    for (spans, copy_meta) in rendered_rows.into_iter().take(max_lines) {
        out.push(RenderRow {
            entry_id,
            spans,
            links: Vec::new(),
            buttons: Vec::new(),
            action: RowAction::Toggle,
            copy_meta,
        });
    }
    if let Some(bar) = fold::action_bar(
        entry_id,
        ActionBarOptions {
            fold: (omitted > 0).then_some((FoldSection::ToolCommand, omitted)),
            show_full_file: false,
            show_collapse: include_collapse,
            width,
            tool_labels,
        },
    ) {
        out.push(bar);
    }
}

/// 渲染通用工具明细文本（路径/输出等），自动对 Windows/Linux 路径、URL 与状态关键词做分层着色。
#[allow(clippy::too_many_arguments)]
pub(super) fn push_detail_lines(
    entry_id: u64,
    text: &str,
    style: Style,
    inner_w: usize,
    (section, max_lines): (FoldSection, usize),
    include_collapse: bool,
    width: u16,
    tool_labels: super::ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    struct DetailRow {
        spans: Vec<Span<'static>>,
        links: Vec<(u16, u16, String)>,
        copy_meta: RowCopyMeta,
    }
    let clean_text = sanitize::sanitize_multiline(text, 4);
    let mut rendered_rows: Vec<DetailRow> = Vec::new();
    for raw in clean_text.lines() {
        let pieces = style_detail_line(raw, style);
        let folded = markdown::inline::fold(&pieces, inner_w.max(4) as u16);
        for fl in folded {
            let copy_meta = RowCopyMeta::from_folded(2, false, &fl);
            let mut spans = Vec::with_capacity(1 + fl.spans.len());
            spans.push(Span::styled("│ ", theme::faint()));
            spans.extend(fl.spans);
            let links = fl
                .links
                .into_iter()
                .map(|(a, b, url)| (a.saturating_add(2), b.saturating_add(2), url))
                .collect();
            rendered_rows.push(DetailRow {
                spans,
                links,
                copy_meta,
            });
        }
    }
    let omitted = rendered_rows.len().saturating_sub(max_lines);
    for row in rendered_rows.into_iter().take(max_lines) {
        out.push(RenderRow {
            entry_id,
            spans: row.spans,
            links: row.links,
            buttons: Vec::new(),
            action: RowAction::Toggle,
            copy_meta: row.copy_meta,
        });
    }
    if let Some(bar) = fold::action_bar(
        entry_id,
        ActionBarOptions {
            fold: (omitted > 0).then_some((section, omitted)),
            show_full_file: false,
            show_collapse: include_collapse,
            width,
            tool_labels,
        },
    ) {
        out.push(bar);
    }
}

/// 为单行工具输出做克制的语义着色：识别 Windows/Linux 文件路径、URL 以及常见错误/警告/通过状态词。
fn style_detail_line(line: &str, base: Style) -> Vec<markdown::inline::Piece> {
    use markdown::inline::Piece;
    use markdown::path_style::{self, SpanKind};

    let trimmed = line.trim_start();
    let line_base = if trimmed.starts_with("error")
        || trimmed.starts_with("FAILED")
        || trimmed.contains("... FAILED")
        || trimmed.starts_with("fatal:")
    {
        theme::error()
    } else if trimmed.starts_with("warning:") || trimmed.starts_with("WARN") {
        theme::warn()
    } else {
        base
    };

    let matches = path_style::find_urls_and_paths(line);
    if matches.is_empty() {
        return style_status_tail(line, line_base);
    }

    let mut pieces = Vec::new();
    let mut at = 0usize;
    for (start, end, kind) in matches {
        if start > at {
            pieces.extend(style_status_tail(&line[at..start], line_base));
        }
        let seg = &line[start..end];
        match kind {
            SpanKind::Url => pieces.push(Piece::linked(seg, theme::md_url(), seg)),
            SpanKind::Path => {
                let (target, _) = path_style::strip_line_suffix(seg);
                pieces.extend(path_style::style_path_pieces(seg, Some(target)));
            }
        }
        at = end;
    }
    if at < line.len() {
        pieces.extend(style_status_tail(&line[at..], line_base));
    }
    if pieces.is_empty() {
        pieces.push(Piece::new("", line_base));
    }
    pieces
}

fn style_status_tail(seg: &str, base: Style) -> Vec<markdown::inline::Piece> {
    use markdown::inline::Piece;
    if let Some(prefix) = seg.strip_suffix("... ok") {
        return vec![
            Piece::new(prefix, base),
            Piece::new("... ", theme::faint()),
            Piece::new("ok", theme::good()),
        ];
    }
    if let Some(prefix) = seg.strip_suffix("... FAILED") {
        return vec![
            Piece::new(prefix, base),
            Piece::new("... ", theme::faint()),
            Piece::new("FAILED", theme::error()),
        ];
    }
    vec![Piece::new(seg, base)]
}
