//! 搜索工具卡片：统一识别 `web_search` 与文件搜索（grep / find / ls），
//! 以中英文自适应标题、结果计数、可点击链接、结构化正文与折叠条替代原始平铺输出。

use serde_json::Value;

use crate::markdown::inline::Piece;
use crate::sanitize;
use crate::theme;
use crate::transcript::{FoldSection, Transcript};

use super::search_parse::{self, CardBody};
use super::search_render::{self, ScopeContext};
use super::search_request::{self, SearchRequest};
use super::{RenderRow, ToolLabelStyle};

/// 搜索工具细分类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SearchKind {
    Web,
    Grep,
    Find,
    Ls,
    Generic,
}

/// 提取工具基础名（剥离 `mcp__server__` 前缀并转小写）。
///
/// 参数:
/// - `name`: 原始工具名
///
/// 返回:
/// - 小写基础工具名
fn base_tool_name(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    lower
        .rsplit_once("__")
        .map_or(lower.as_str(), |(_, tail)| tail)
        .to_string()
}

/// 识别工具是否属于受美化搜索卡片支持的搜索工具。
///
/// 参数:
/// - `name`: 工具名
/// - `kind`: 归一化工具类别
///
/// 返回:
/// - 属于 Web 搜索或文件搜索时返回对应 `SearchKind`
pub(super) fn classify_search_tool(name: &str, kind: &str) -> Option<SearchKind> {
    let base = base_tool_name(name);
    match base.as_str() {
        "web_search" | "websearch" | "search_web" => Some(SearchKind::Web),
        "grep" | "grep_search" | "ripgrep" => Some(SearchKind::Grep),
        "find" | "find_files" | "find_by_name" | "glob" => Some(SearchKind::Find),
        "ls" | "list_dir" | "list_files" | "list_resources" => Some(SearchKind::Ls),
        "search_code" | "codebase_search" | "search_files" => Some(SearchKind::Grep),
        "tool_search" | "toolsearch" | "memory_search" | "history_search" => None,
        _ if kind.trim().eq_ignore_ascii_case("search") => Some(SearchKind::Generic),
        _ => None,
    }
}

/// 判断工具是否应渲染为美化搜索卡片。
///
/// 参数:
/// - `name`: 工具名
/// - `kind`: 工具类别
///
/// 返回:
/// - Web 搜索、文件搜索或通用 search 类别返回 `true`
pub(super) fn is_search_tool(name: &str, kind: &str) -> bool {
    classify_search_tool(name, kind).is_some()
}

/// 判断工具是否属于文件搜索（用于并入连续「探索」分组）。
///
/// 参数:
/// - `name`: 工具名
/// - `kind`: 工具类别
///
/// 返回:
/// - 仅 grep / find / ls 及其文件操作别名返回 `true`
pub(super) fn is_file_search_tool(name: &str, kind: &str) -> bool {
    matches!(
        classify_search_tool(name, kind),
        Some(SearchKind::Grep | SearchKind::Find | SearchKind::Ls)
    )
}

/// 从解析后的正文提取用于标题计数徽标的结果数。
///
/// 参数:
/// - `kind`: 搜索类型
/// - `body`: 已解析正文
///
/// 返回:
/// - 可统计时返回结果数量
fn body_count(kind: SearchKind, body: &CardBody) -> Option<usize> {
    match (kind, body) {
        (SearchKind::Web, CardBody::Web { items }) => Some(items.len()),
        (SearchKind::Grep | SearchKind::Generic, CardBody::Grep(parsed)) => Some(parsed.hits.len()),
        (SearchKind::Find, CardBody::Find(parsed)) => Some(parsed.paths.len()),
        (SearchKind::Ls, CardBody::Ls(parsed)) => Some(parsed.paths.len()),
        _ => None,
    }
}

/// 构建并追加搜索工具卡片（标题 + 可选展开正文 + 折叠操作条）。
///
/// 参数:
/// - `entry_id`: 时间线条目 ID
/// - `transcript`: 会话记录（提供折叠分区展开状态）
/// - `name`: 工具名
/// - `title`: 工具标题
/// - `kind`: 工具类别
/// - `status`: 工具状态
/// - `raw_input`: 工具入参
/// - `output`: 工具输出文本
/// - `expanded`: 当前条目是否展开
/// - `width`: 正文可用列宽
/// - `busy`: 会话是否忙碌
/// - `elapsed_ms`: 动画时长
/// - `tool_labels`: 语言风格
/// - `out`: 输出渲染行集合
#[allow(clippy::too_many_arguments)]
pub(super) fn build_search_card(
    entry_id: u64,
    transcript: &Transcript,
    name: &str,
    title: &str,
    kind: &str,
    status: &str,
    raw_input: Option<&Value>,
    output: &str,
    expanded: bool,
    width: u16,
    busy: bool,
    elapsed_ms: u64,
    tool_labels: ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    let search_kind = classify_search_tool(name, kind).unwrap_or(SearchKind::Generic);
    let clean_title = sanitize::sanitize_inline(title);
    let request: SearchRequest =
        search_request::extract_request(search_kind, name, &clean_title, raw_input);
    let body = search_parse::parse_body(search_kind, output);
    let error_state =
        search_request::failed_status(status) || search_parse::looks_like_error_text(output);
    let count = if error_state || output.trim().is_empty() {
        None
    } else {
        body_count(search_kind, &body)
    };
    let has_detail = raw_input.is_some() || !output.trim().is_empty() || count.is_some();
    let (header, target_clipped) = search_request::build_header(
        entry_id,
        width,
        expanded,
        has_detail,
        error_state,
        search_kind,
        name,
        kind,
        status,
        &request,
        count,
        busy,
        elapsed_ms,
        tool_labels,
    );
    out.push(header);
    if !expanded {
        return;
    }

    let inner_w = usize::from(width.saturating_sub(2)).max(4);
    let max_lines = transcript
        .fold_reveal(entry_id, FoldSection::ToolOutput)
        .effective_limit(24);

    // 1. 失败态优先渲染完整错误输出（保留原始文本、路径/链接高亮与折叠）
    if error_state {
        let trimmed = output.trim();
        if trimmed.is_empty() {
            search_render::push_empty_body(out, entry_id, width, tool_labels, true);
        } else {
            super::tool_meta::push_detail_lines(
                entry_id,
                trimmed,
                theme::error(),
                inner_w,
                (FoldSection::ToolOutput, max_lines),
                true,
                width,
                tool_labels,
                out,
            );
        }
        return;
    }

    // 2. 文件搜索展开时展示作用域路径与 glob 过滤，路径保持可点击
    if search_kind != SearchKind::Web {
        let ctx = ScopeContext {
            scope: request.scope.clone(),
            glob: request.glob.clone(),
        };
        search_render::push_scope_row(out, entry_id, &ctx, width);
    }

    // 3. 无输出时给出明确占位并保留底部收起条
    if output.trim().is_empty() {
        if target_clipped {
            search_render::push_full_target_row(out, entry_id, &request.target, inner_w);
        }
        search_render::push_empty_body(out, entry_id, width, tool_labels, false);
        return;
    }

    // 4. 无法结构化识别的输出原样回退到通用明细渲染，确保原输出、链接与折叠不丢失
    if matches!(body, CardBody::Raw) {
        if target_clipped {
            search_render::push_full_target_row(out, entry_id, &request.target, inner_w);
        }
        super::tool_meta::push_detail_lines(
            entry_id,
            output.trim(),
            theme::dim(),
            inner_w,
            (FoldSection::ToolOutput, max_lines),
            true,
            width,
            tool_labels,
            out,
        );
        return;
    }

    // 5. 结构化正文：窄屏标题截断时先补充完整目标行，再按类型渲染结果
    let mut rows = Vec::new();
    if target_clipped {
        let pieces = [
            Piece::new("• ", theme::faint()),
            Piece::new(request.target.clone(), theme::dim()),
        ];
        search_render::push_folded_pieces(&mut rows, entry_id, &pieces, inner_w);
    }
    match (&search_kind, &body) {
        (SearchKind::Web, CardBody::Web { items }) => {
            search_render::append_web_rows(&mut rows, entry_id, items, inner_w, tool_labels);
        }
        (SearchKind::Grep | SearchKind::Generic, CardBody::Grep(parsed)) => {
            search_render::append_grep_rows(
                &mut rows,
                entry_id,
                parsed,
                request.pattern.as_deref(),
                request.ignore_case,
                inner_w,
            );
        }
        (SearchKind::Find, CardBody::Find(parsed)) | (SearchKind::Ls, CardBody::Ls(parsed)) => {
            search_render::append_path_rows(
                &mut rows,
                entry_id,
                parsed,
                request.scope.as_deref(),
                inner_w,
            );
        }
        _ => {}
    }
    if rows.is_empty() {
        let msg = search_request::pick(tool_labels, "(暂无输出)", "(No output yet)");
        search_render::push_folded_pieces(
            &mut rows,
            entry_id,
            &[Piece::new(msg, theme::faint())],
            inner_w,
        );
    }
    search_render::emit_capped_body(out, rows, entry_id, max_lines, width, tool_labels);
}
