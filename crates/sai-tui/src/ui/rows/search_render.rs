//! 搜索卡片正文渲染：负责富文本折行、Web 结果条目、grep 命中分组、
//! find / ls 路径列表、作用域路径行与统一折叠操作条。

use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::markdown::inline::Piece;
use crate::markdown::path_style;
use crate::sanitize;
use crate::theme;
use crate::transcript::FoldSection;

use super::fold::{self, ActionBarOptions};
use super::search_parse::{GrepParsed, PathListParsed, WebItem};
use super::search_request::pick;
use super::{RenderRow, RowAction, RowCopyMeta, ToolLabelStyle};

/// 搜索工具请求上下文中的路径与 glob 过滤（用于展开态路径点击行）。
#[derive(Debug, Clone, Default)]
pub(super) struct ScopeContext {
    pub(super) scope: Option<String>,
    pub(super) glob: Option<String>,
}

/// 将一组富文本片段折行并追加为带左侧导轨 `│ ` 的正文行。
///
/// 参数:
/// - `rows`: 输出视觉行缓冲
/// - `entry_id`: 条目 ID
/// - `pieces`: 行内富文本片段
/// - `inner_w`: 去掉左侧导轨后的可用列宽
pub(super) fn push_folded_pieces(
    rows: &mut Vec<RenderRow>,
    entry_id: u64,
    pieces: &[Piece],
    inner_w: usize,
) {
    if pieces.is_empty() {
        return;
    }
    for fl in crate::markdown::inline::fold(pieces, inner_w.max(4) as u16) {
        let copy_meta = RowCopyMeta::from_folded(2, false, &fl);
        let mut spans = Vec::with_capacity(1 + fl.spans.len());
        spans.push(Span::styled("│ ", theme::faint()));
        spans.extend(fl.spans);
        let links = fl
            .links
            .into_iter()
            .map(|(a, b, url)| (a.saturating_add(2), b.saturating_add(2), url))
            .collect();
        rows.push(RenderRow {
            entry_id,
            spans,
            links,
            buttons: Vec::new(),
            action: RowAction::Toggle,
            copy_meta,
        });
    }
}

/// 追加带固定前缀的多行文本片段。
///
/// 参数:
/// - `rows`: 输出视觉行缓冲
/// - `entry_id`: 条目 ID
/// - `prefix`: 每行前缀文本
/// - `text`: 原始多行文本
/// - `style`: 文本样式
/// - `inner_w`: 行可用列宽
fn push_prefixed_multiline(
    rows: &mut Vec<RenderRow>,
    entry_id: u64,
    prefix: &str,
    text: &str,
    style: Style,
    inner_w: usize,
) {
    let clean = sanitize::sanitize_multiline(text, 4);
    for raw in clean.lines() {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let mut pieces = Vec::with_capacity(2);
        if !prefix.is_empty() {
            pieces.push(Piece::new(prefix, theme::faint()));
        }
        pieces.push(Piece::new(line, style));
        push_folded_pieces(rows, entry_id, &pieces, inner_w);
    }
}

/// 将文本按字面模式着色，突出命中关键字（忽略大小写时仅在字节长度不变时安全高亮）。
///
/// 参数:
/// - `text`: 已清洗的单行文本
/// - `pattern`: 搜索模式
/// - `ignore_case`: 是否忽略大小写
/// - `base`: 普通文本样式
/// - `hit`: 命中文本样式
///
/// 返回:
/// - 着色后的 `Piece` 列表
fn highlight_pieces(
    text: &str,
    pattern: &str,
    ignore_case: bool,
    base: Style,
    hit: Style,
) -> Vec<Piece> {
    let clean = sanitize::sanitize_inline(text);
    let pat = sanitize::sanitize_inline(pattern.trim());
    if clean.is_empty() || pat.is_empty() {
        return vec![Piece::new(clean, base)];
    }
    let (hay, needle) = if ignore_case {
        (clean.to_lowercase(), pat.to_lowercase())
    } else {
        (clean.clone(), pat.clone())
    };
    // 1. Unicode 大小写折叠可能改变字节长度，长度不一致时放弃高亮保持原文完整
    if hay.len() != clean.len() || needle.len() != pat.len() || needle.is_empty() {
        return vec![Piece::new(clean, base)];
    }
    let mut out = Vec::new();
    let mut at = 0usize;
    while let Some(rel) = hay[at..].find(&needle) {
        let start = at + rel;
        let end = start + needle.len();
        if !clean.is_char_boundary(start) || !clean.is_char_boundary(end) {
            return vec![Piece::new(clean, base)];
        }
        if start > at {
            out.push(Piece::new(clean[at..start].to_string(), base));
        }
        out.push(Piece::new(clean[start..end].to_string(), hit));
        at = end;
    }
    if at < clean.len() {
        out.push(Piece::new(clean[at..].to_string(), base));
    }
    if out.is_empty() {
        out.push(Piece::new(clean, base));
    }
    out
}

/// 判断提示行是否属于需要提醒的截断/限流/跳过说明。
///
/// 参数:
/// - `text`: 提示行文本
///
/// 返回:
/// - 含截断、限流或跳过语义时返回 `true`
fn is_warn_notice(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("limit")
        || lower.contains("truncat")
        || lower.contains("skipped")
        || lower.contains("截断")
}

/// 追加 Web 搜索结果正文（标题/URL 可点击、站点日期元信息与摘要）。
///
/// 参数:
/// - `rows`: 输出视觉行缓冲
/// - `entry_id`: 条目 ID
/// - `items`: 解析后的搜索结果
/// - `inner_w`: 可用列宽
/// - `tool_labels`: 语言风格
pub(super) fn append_web_rows(
    rows: &mut Vec<RenderRow>,
    entry_id: u64,
    items: &[WebItem],
    inner_w: usize,
    tool_labels: ToolLabelStyle,
) {
    if items.is_empty() {
        let msg = pick(tool_labels, "(无搜索结果)", "(No results)");
        push_folded_pieces(rows, entry_id, &[Piece::new(msg, theme::faint())], inner_w);
        return;
    }
    for (idx, item) in items.iter().enumerate() {
        // 1. 序号 + 标题（有 URL 时整体绑定可点击链接）
        let title = if !item.title.is_empty() {
            item.title.clone()
        } else if !item.url.is_empty() {
            item.url.clone()
        } else {
            pick(tool_labels, "(无标题)", "(Untitled)").to_string()
        };
        let title_style = theme::md_link().add_modifier(Modifier::BOLD);
        let mut pieces = vec![Piece::new(format!("{}. ", idx + 1), theme::faint())];
        if item.url.is_empty() {
            pieces.push(Piece::new(title, title_style));
        } else {
            pieces.push(Piece::linked(title, title_style, &item.url));
        }
        push_folded_pieces(rows, entry_id, &pieces, inner_w);

        // 2. 独立 URL 行：窄屏按可用宽度截断展示，链接目标仍保留完整 URL
        if !item.url.is_empty() {
            let url_shown = linebreak::clip(&item.url, inner_w.saturating_sub(4).max(4) as u16);
            let url_pieces = vec![
                Piece::new("   ", theme::faint()),
                Piece::linked(url_shown, theme::md_url(), &item.url),
            ];
            push_folded_pieces(rows, entry_id, &url_pieces, inner_w);
        }

        // 3. 来源站点与发布日期等轻量元信息
        let meta = [item.site.as_str(), item.date.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        if !meta.is_empty() {
            let meta_pieces = vec![
                Piece::new("   ", theme::faint()),
                Piece::new(meta, theme::faint()),
            ];
            push_folded_pieces(rows, entry_id, &meta_pieces, inner_w);
        }

        // 4. 摘要 / 总结 / 正文按顺序去重展示，超长由统一折叠条接管
        let mut last = String::new();
        for field in [&item.snippet, &item.summary, &item.content] {
            let value = field.trim();
            if value.is_empty() || value == last {
                continue;
            }
            last = value.to_string();
            push_prefixed_multiline(rows, entry_id, "   ", value, theme::dim(), inner_w);
        }
    }
}

/// 追加 grep 命中正文：按文件分组展示可点击路径与行号高亮命中行。
///
/// 参数:
/// - `rows`: 输出视觉行缓冲
/// - `entry_id`: 条目 ID
/// - `parsed`: grep 解析结果
/// - `pattern`: 高亮模式
/// - `ignore_case`: 是否忽略大小写
/// - `inner_w`: 可用列宽
pub(super) fn append_grep_rows(
    rows: &mut Vec<RenderRow>,
    entry_id: u64,
    parsed: &GrepParsed,
    pattern: Option<&str>,
    ignore_case: bool,
    inner_w: usize,
) {
    if parsed.hits.is_empty() {
        if let Some(empty) = &parsed.empty_notice {
            let pieces = [
                Piece::new("• ", theme::faint()),
                Piece::new(empty.clone(), theme::dim()),
            ];
            push_folded_pieces(rows, entry_id, &pieces, inner_w);
        }
        for notice in &parsed.notices {
            let style = if is_warn_notice(notice) {
                theme::warn()
            } else {
                theme::faint()
            };
            push_folded_pieces(
                rows,
                entry_id,
                &[Piece::new(notice.clone(), style)],
                inner_w,
            );
        }
        for extra in &parsed.other_lines {
            push_folded_pieces(
                rows,
                entry_id,
                &[Piece::new(extra.clone(), theme::dim())],
                inner_w,
            );
        }
        return;
    }

    // 1. 统一行号列宽（最多按 4 位对齐，避免超长行号在窄屏挤占正文）
    let max_no_w = parsed
        .hits
        .iter()
        .map(|hit| hit.line_no.to_string().len())
        .max()
        .unwrap_or(1)
        .clamp(1, 4);
    let mut last_path: Option<&str> = None;
    for hit in &parsed.hits {
        if last_path != Some(hit.path.as_str()) {
            let mut pieces = vec![Piece::new("• ", theme::faint())];
            pieces.extend(path_style::style_path_pieces(&hit.path, Some(&hit.path)));
            push_folded_pieces(rows, entry_id, &pieces, inner_w);
            last_path = Some(hit.path.as_str());
        }
        let gutter = format!("  {:>max_no_w$} │ ", hit.line_no);
        let mut pieces = vec![Piece::new(gutter, theme::faint())];
        pieces.extend(highlight_pieces(
            &hit.text,
            pattern.unwrap_or(""),
            ignore_case,
            theme::dim(),
            theme::accent(),
        ));
        push_folded_pieces(rows, entry_id, &pieces, inner_w);
    }
    for notice in &parsed.notices {
        let style = if is_warn_notice(notice) {
            theme::warn()
        } else {
            theme::faint()
        };
        push_folded_pieces(
            rows,
            entry_id,
            &[Piece::new(notice.clone(), style)],
            inner_w,
        );
    }
    for extra in &parsed.other_lines {
        push_folded_pieces(
            rows,
            entry_id,
            &[Piece::new(extra.clone(), theme::dim())],
            inner_w,
        );
    }
}

/// 【终端】【路径结果】追加 find 与 ls 的目录条目，显示相对路径，点击时补全查询目录。
///
/// 参数:
/// - `rows`: 输出视觉行缓冲
/// - `entry_id`: 条目 ID
/// - `parsed`: 目录条目解析结果
/// - `inner_w`: 可用列宽
pub(super) fn append_path_rows(
    rows: &mut Vec<RenderRow>,
    entry_id: u64,
    parsed: &PathListParsed,
    scope: Option<&str>,
    inner_w: usize,
) {
    if parsed.paths.is_empty() {
        if let Some(empty) = &parsed.empty_notice {
            let pieces = [
                Piece::new("• ", theme::faint()),
                Piece::new(empty.clone(), theme::dim()),
            ];
            push_folded_pieces(rows, entry_id, &pieces, inner_w);
        }
    }
    for path in &parsed.paths {
        let mut pieces = vec![Piece::new("• ", theme::faint())];
        let root = scope.filter(|s| *s != ".").unwrap_or_default();
        let target = std::path::Path::new(root).join(path);
        pieces.extend(path_style::style_path_pieces(
            path,
            Some(&target.to_string_lossy()),
        ));
        push_folded_pieces(rows, entry_id, &pieces, inner_w);
    }
    for notice in &parsed.notices {
        let style = if is_warn_notice(notice) {
            theme::warn()
        } else {
            theme::faint()
        };
        push_folded_pieces(
            rows,
            entry_id,
            &[Piece::new(notice.clone(), style)],
            inner_w,
        );
    }
}

/// 输出展开态作用域/glob 提示行（路径可点击，窄屏自动截断并保留完整点击目标）。
///
/// 参数:
/// - `out`: 输出行集合
/// - `entry_id`: 条目 ID
/// - `ctx`: 作用域与 glob 上下文
/// - `width`: 正文可用列宽
pub(super) fn push_scope_row(
    out: &mut Vec<RenderRow>,
    entry_id: u64,
    ctx: &ScopeContext,
    width: u16,
) {
    let scope = ctx.scope.as_deref().filter(|s| !s.is_empty());
    let glob = ctx.glob.as_deref().filter(|s| !s.is_empty());
    if scope.is_none() && glob.is_none() {
        return;
    }
    let available = usize::from(width).saturating_sub(3).max(4);
    let glob_text = glob.map(|g| format!(" · glob {g}")).unwrap_or_default();
    let include_glob = !glob_text.is_empty() && available > glob_text.width() + 6;
    let glob_budget = if include_glob { glob_text.width() } else { 0 };
    let path_budget = available.saturating_sub(glob_budget).max(4);
    let mut spans = vec![Span::styled(" • ", theme::faint())];
    let mut links = Vec::new();
    if let Some(scope) = scope {
        let shown = linebreak::clip(scope, path_budget as u16);
        let shown_w = u16::try_from(shown.width()).unwrap_or(u16::MAX);
        spans.extend(path_style::style_path_spans(&shown));
        if shown_w > 0 {
            links.push((
                3,
                3u16.saturating_add(shown_w),
                sanitize_scope_target(scope),
            ));
        }
    }
    if include_glob {
        let glob_shown = linebreak::clip(&glob_text, glob_budget as u16);
        spans.push(Span::styled(glob_shown, theme::faint()));
    }
    out.push(RenderRow {
        entry_id,
        spans,
        links,
        buttons: Vec::new(),
        action: RowAction::Toggle,
        copy_meta: RowCopyMeta::content(3),
    });
}

/// 清洗路径链接目标并去除多余空白。
///
/// 参数:
/// - `scope`: 原始作用域路径
///
/// 返回:
/// - 可安全交给 `open_target` 的目标字符串
fn sanitize_scope_target(scope: &str) -> String {
    sanitize::sanitize_inline(scope)
}

/// 将已构建的正文视觉行按上限输出并追加统一折叠/收起操作条。
///
/// 参数:
/// - `out`: 最终输出行集合
/// - `rows`: 已构建的正文视觉行
/// - `entry_id`: 条目 ID
/// - `max_lines`: 当前允许展示的最大视觉行数
/// - `width`: 正文可用列宽
/// - `tool_labels`: 语言风格
pub(super) fn emit_capped_body(
    out: &mut Vec<RenderRow>,
    rows: Vec<RenderRow>,
    entry_id: u64,
    max_lines: usize,
    width: u16,
    tool_labels: ToolLabelStyle,
) {
    let omitted = rows.len().saturating_sub(max_lines);
    for row in rows.into_iter().take(max_lines) {
        out.push(row);
    }
    if omitted > 0 {
        if let Some(bar) = fold::action_bar(
            entry_id,
            ActionBarOptions {
                fold: Some((FoldSection::ToolOutput, omitted)),
                show_full_file: false,
                show_collapse: true,
                width,
                tool_labels,
            },
        ) {
            out.push(bar);
        }
    } else {
        out.push(fold::collapse_bar(entry_id, width, tool_labels));
    }
}

/// 输出搜索卡片展开态无输出提示行与底部收起条。
///
/// 参数:
/// - `out`: 输出行集合
/// - `entry_id`: 条目 ID
/// - `width`: 正文可用列宽
/// - `tool_labels`: 语言风格
/// - `error_state`: 是否错误态
pub(super) fn push_empty_body(
    out: &mut Vec<RenderRow>,
    entry_id: u64,
    width: u16,
    tool_labels: ToolLabelStyle,
    error_state: bool,
) {
    let (zh, en) = if error_state {
        ("(错误无输出详情)", "(No error details)")
    } else {
        ("(暂无输出)", "(No output yet)")
    };
    let msg = pick(tool_labels, zh, en);
    let style = if error_state {
        theme::error()
    } else {
        theme::faint()
    };
    out.push(RenderRow {
        entry_id,
        spans: vec![
            Span::styled("│ ", theme::faint()),
            Span::styled(msg.to_string(), style),
        ],
        links: Vec::new(),
        buttons: Vec::new(),
        action: RowAction::Toggle,
        copy_meta: RowCopyMeta::content(2),
    });
    out.push(fold::collapse_bar(entry_id, width, tool_labels));
}

/// 输出窄屏标题被截断时的完整目标补充行（通过统一正文折行展示）。
///
/// 参数:
/// - `out`: 输出行集合
/// - `entry_id`: 条目 ID
/// - `target`: 完整搜索目标
/// - `inner_w`: 正文可用列宽
pub(super) fn push_full_target_row(
    out: &mut Vec<RenderRow>,
    entry_id: u64,
    target: &str,
    inner_w: usize,
) {
    let pieces = [
        Piece::new("• ", theme::faint()),
        Piece::new(sanitize::sanitize_inline(target), theme::dim()),
    ];
    let mut rows = Vec::new();
    push_folded_pieces(&mut rows, entry_id, &pieces, inner_w);
    out.extend(rows);
}
