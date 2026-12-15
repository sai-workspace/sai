//! 搜索卡片请求上下文与标题行构建：提取查询/模式/作用域，
//! 按中英文与窄屏预算排版标题、计数徽标、失败提示与折叠指示。

use ratatui::style::Style;
use ratatui::text::Span;
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::sanitize;
use crate::theme;

use super::read_preview::file_basename;
use super::search::SearchKind;
use super::{RenderRow, RowAction, RowCopyMeta, ToolLabelStyle};

/// 搜索卡片请求上下文（查询词、文件模式与作用域路径）。
pub(super) struct SearchRequest {
    pub(super) target: String,
    pub(super) pattern: Option<String>,
    pub(super) scope: Option<String>,
    pub(super) glob: Option<String>,
    pub(super) ignore_case: bool,
}

/// 剥离工具标题中重复的搜索动词前缀。
///
/// 参数:
/// - `title`: 已清洗的工具标题
///
/// 返回:
/// - 去除前缀后的标题文本
fn strip_title_prefixes(title: &str) -> String {
    let trimmed = title.trim();
    let lower = trimmed.to_ascii_lowercase();
    const PREFIXES: &[&str] = &[
        "web_search:",
        "web search:",
        "websearch:",
        "searching ",
        "search:",
        "search ",
        "grep:",
        "grep ",
        "glob ",
        "find ",
        "ls ",
        "list_dir ",
        "listing ",
        "read ",
    ];
    for prefix in PREFIXES {
        if lower.starts_with(prefix) {
            let rest = trimmed[prefix.len()..].trim();
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
    }
    trimmed.to_string()
}

/// 从 JSON 入参中读取首个非空字符串字段。
///
/// 参数:
/// - `input`: 工具入参
/// - `keys`: 候选键名
///
/// 返回:
/// - 找到的非空字符串切片
fn input_str<'a>(input: Option<&'a Value>, keys: &[&str]) -> Option<&'a str> {
    let inp = input?;
    keys.iter().find_map(|key| {
        inp[*key]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    })
}

/// 从 JSON 入参读取布尔开关。
///
/// 参数:
/// - `input`: 工具入参
/// - `keys`: 候选键名
///
/// 返回:
/// - 首个可识别布尔值，缺省返回 `false`
fn input_bool(input: Option<&Value>, keys: &[&str]) -> bool {
    let Some(inp) = input else {
        return false;
    };
    keys.iter()
        .find_map(|key| inp[*key].as_bool())
        .unwrap_or(false)
}

/// 提取搜索请求的展示目标、模式、作用域与 glob 过滤。
///
/// 参数:
/// - `kind`: 搜索类型
/// - `name`: 工具名
/// - `clean_title`: 清洗后的标题
/// - `raw_input`: 工具入参
///
/// 返回:
/// - 归一化后的 `SearchRequest`
pub(super) fn extract_request(
    kind: SearchKind,
    name: &str,
    clean_title: &str,
    raw_input: Option<&Value>,
) -> SearchRequest {
    let pref = strip_title_prefixes(clean_title);
    match kind {
        SearchKind::Web => {
            let query = input_str(
                raw_input,
                &["query", "Query", "q", "search_term", "searchTerm"],
            )
            .map(str::to_string)
            .unwrap_or_else(|| {
                if !pref.is_empty() && !pref.eq_ignore_ascii_case(name) {
                    pref
                } else {
                    name.to_string()
                }
            });
            SearchRequest {
                target: sanitize::sanitize_inline(&query),
                pattern: None,
                scope: None,
                glob: None,
                ignore_case: false,
            }
        }
        SearchKind::Ls => {
            let scope = input_str(
                raw_input,
                &["path", "Path", "directory", "dir", "Directory"],
            )
            .map(|s| sanitize::sanitize_inline(s))
            .or_else(|| {
                (!pref.is_empty() && !pref.eq_ignore_ascii_case(name)).then_some(pref.clone())
            });
            let target = scope.clone().unwrap_or_else(|| {
                if !clean_title.is_empty() {
                    clean_title.to_string()
                } else {
                    ".".to_string()
                }
            });
            SearchRequest {
                target: sanitize::sanitize_inline(&target),
                pattern: None,
                scope,
                glob: None,
                ignore_case: false,
            }
        }
        SearchKind::Grep | SearchKind::Find | SearchKind::Generic => {
            let pattern = input_str(
                raw_input,
                &[
                    "pattern",
                    "Pattern",
                    "regex",
                    "Regex",
                    "query",
                    "Query",
                    "q",
                    "search_term",
                ],
            )
            .map(str::to_string)
            .or_else(|| {
                let stripped = strip_title_prefixes(clean_title);
                let head = stripped
                    .split_once(" (")
                    .map_or(stripped.as_str(), |(before, _)| before.trim());
                (!head.is_empty() && !head.eq_ignore_ascii_case(name)).then(|| head.to_string())
            })
            .unwrap_or_default();
            let scope = input_str(
                raw_input,
                &[
                    "path",
                    "Path",
                    "directory",
                    "dir",
                    "Directory",
                    "file_path",
                    "filePath",
                ],
            )
            .map(|s| sanitize::sanitize_inline(s));
            let glob = input_str(raw_input, &["glob", "Glob", "glob_filter", "globFilter"])
                .map(|s| sanitize::sanitize_inline(s));
            let pattern_clean = sanitize::sanitize_inline(&pattern);
            let mut target = if pattern_clean.is_empty() {
                pref
            } else {
                pattern_clean.clone()
            };
            if let Some(scope_str) = scope.as_deref()
                && !pattern_clean.is_empty()
            {
                let base = file_basename(scope_str);
                if !base.is_empty() && base != "." {
                    target = format!("{pattern_clean} ({base})");
                }
            }
            if target.is_empty() {
                target = name.to_string();
            }
            SearchRequest {
                target,
                pattern: (!pattern_clean.is_empty()).then_some(pattern_clean),
                scope,
                glob,
                ignore_case: input_bool(
                    raw_input,
                    &["ignoreCase", "ignore_case", "caseInsensitive"],
                ),
            }
        }
    }
}

/// 生成连续探索组收起态使用的文件搜索短标签。
///
/// 参数:
/// - `name`: 工具名
/// - `kind`: 工具类别
/// - `title`: 工具标题
/// - `raw_input`: 工具入参
///
/// 返回:
/// - grep/find 的模式或 ls 的目录名简称
pub(super) fn file_search_label(
    name: &str,
    kind: &str,
    title: &str,
    raw_input: Option<&Value>,
) -> String {
    let search_kind =
        super::search::classify_search_tool(name, kind).unwrap_or(SearchKind::Generic);
    let clean_title = sanitize::sanitize_inline(title);
    let request = extract_request(search_kind, name, &clean_title, raw_input);
    if search_kind == SearchKind::Ls {
        let path = request.scope.as_deref().unwrap_or(request.target.as_str());
        let base = file_basename(path);
        if !base.is_empty() {
            return base;
        }
    }
    if let Some(pattern) = request.pattern.as_deref()
        && !pattern.is_empty()
    {
        return pattern.to_string();
    }
    let stripped = strip_title_prefixes(&clean_title);
    if !stripped.is_empty() && !stripped.eq_ignore_ascii_case(name) {
        stripped
    } else {
        name.to_string()
    }
}

/// 判断状态是否属于失败、错误或取消态。
///
/// 参数:
/// - `status`: 工具状态字符串
///
/// 返回:
/// - 属于失败类状态时返回 `true`
pub(super) fn failed_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "failed" | "error" | "cancelled" | "canceled"
    )
}

/// 按工具状态返回标题图标与样式（与通用工具卡片保持一致）。
///
/// 参数:
/// - `status`: 工具状态
/// - `busy`: 当前会话是否忙碌
/// - `elapsed_ms`: 动画时长
///
/// 返回:
/// - `(图标字符, 图标样式)`
fn status_icon(status: &str, busy: bool, elapsed_ms: u64) -> (&'static str, Style) {
    match status.trim().to_ascii_lowercase().as_str() {
        "completed" | "complete" | "done" | "success" => ("✓", theme::good()),
        "failed" | "error" | "cancelled" | "canceled" => ("✕", theme::error()),
        "pending" => ("◌", theme::warn()),
        _ => {
            let cell = if busy {
                crate::ui::motion::tool_indicator(elapsed_ms)
            } else {
                crate::ui::motion::background_indicator(elapsed_ms)
            };
            (cell.glyph, cell.style)
        }
    }
}

/// 按当前界面语言选择文案。
///
/// 参数:
/// - `labels`: 工具标签语言风格
/// - `zh`: 中文文案
/// - `en`: 英文文案
///
/// 返回:
/// - 对应的静态文案
pub(super) fn pick<'a>(labels: ToolLabelStyle, zh: &'a str, en: &'a str) -> &'a str {
    if labels == ToolLabelStyle::Semantic {
        en
    } else {
        zh
    }
}

/// 生成搜索卡片标题右侧的结果计数徽标。
///
/// 参数:
/// - `labels`: 语言风格
/// - `kind`: 搜索类型
/// - `count`: 结果数量
///
/// 返回:
/// - 如 `3 条结果` / `3 results` 或 `4 处命中` / `4 matches`
fn count_badge(labels: ToolLabelStyle, kind: SearchKind, count: usize) -> String {
    let en = labels == ToolLabelStyle::Semantic;
    match kind {
        SearchKind::Web => {
            if en {
                if count == 1 {
                    "1 result".to_string()
                } else {
                    format!("{count} results")
                }
            } else {
                format!("{count} 条结果")
            }
        }
        SearchKind::Grep | SearchKind::Generic => {
            if en {
                if count == 1 {
                    "1 match".to_string()
                } else {
                    format!("{count} matches")
                }
            } else {
                format!("{count} 处命中")
            }
        }
        SearchKind::Find => {
            if en {
                if count == 1 {
                    "1 file".to_string()
                } else {
                    format!("{count} files")
                }
            } else {
                format!("{count} 个文件")
            }
        }
        SearchKind::Ls => {
            if en {
                if count == 1 {
                    "1 entry".to_string()
                } else {
                    format!("{count} entries")
                }
            } else {
                format!("{count} 项")
            }
        }
    }
}

/// 构建搜索卡片标题行并返回目标是否因窄屏被省略。
///
/// 参数:
/// - `entry_id`: 时间线条目 ID
/// - `width`: 可用列宽
/// - `expanded`: 当前是否展开
/// - `has_detail`: 是否存在可展开明细
/// - `error_state`: 是否处于错误态
/// - `search_kind`: 搜索类型
/// - `name`: 工具名
/// - `kind`: 原始工具类别
/// - `status`: 工具状态
/// - `request`: 搜索请求上下文
/// - `count`: 结果计数
/// - `busy`: 会话忙碌态
/// - `elapsed_ms`: 动画时长
/// - `tool_labels`: 语言风格
///
/// 返回:
/// - `(标题行, 目标是否被截断)`
#[allow(clippy::too_many_arguments)]
pub(super) fn build_header(
    entry_id: u64,
    width: u16,
    expanded: bool,
    has_detail: bool,
    error_state: bool,
    search_kind: SearchKind,
    name: &str,
    kind: &str,
    status: &str,
    request: &SearchRequest,
    count: Option<usize>,
    busy: bool,
    elapsed_ms: u64,
    tool_labels: ToolLabelStyle,
) -> (RenderRow, bool) {
    let (glyph, icon_style) = if error_state {
        ("✕", theme::error())
    } else {
        status_icon(status, busy, elapsed_ms)
    };
    let verb = match search_kind {
        SearchKind::Web => pick(tool_labels, "网页搜索", "Web search"),
        SearchKind::Grep => pick(tool_labels, "搜索内容", "Grep"),
        SearchKind::Find => pick(tool_labels, "查找文件", "Find files"),
        SearchKind::Ls => pick(tool_labels, "列出目录", "List directory"),
        SearchKind::Generic => tool_labels.tool_verb(kind, name, status),
    };
    let verb_style = if error_state {
        theme::error()
    } else {
        theme::model()
    };
    let mark = if has_detail {
        if expanded { " ▾" } else { " ▸" }
    } else {
        ""
    };
    let suffix = if error_state {
        pick(tool_labels, "失败", "failed").to_string()
    } else {
        count
            .map(|n| count_badge(tool_labels, search_kind, n))
            .unwrap_or_default()
    };
    let suffix_w = if suffix.is_empty() {
        0
    } else {
        3 + suffix.width()
    };
    let mark_w = mark.width();

    // 1. 仅在保留至少 4 列给搜索目标时附带状态/计数后缀，窄屏优先展示目标主体
    let min_target = 4usize;
    let suffix_fits = !suffix.is_empty()
        && usize::from(width) >= 2 + verb.width() + 3 + mark_w + suffix_w + min_target;
    let suffix_used = if suffix_fits { suffix_w } else { 0 };
    let verb_budget = usize::from(width)
        .saturating_sub(2 + 3 + mark_w + suffix_used + min_target)
        .max(1);
    let verb_shown = if verb.width() > verb_budget {
        linebreak::clip(verb, verb_budget as u16)
    } else {
        verb.to_string()
    };
    let base = 2 + verb_shown.width() + 3 + mark_w + suffix_used;
    let target_room = usize::from(width).saturating_sub(base).max(1);
    let target_clean = sanitize::sanitize_inline(&request.target);
    let target_shown = linebreak::clip(&target_clean, target_room as u16);
    let target_clipped = target_shown != target_clean;

    let mut spans = vec![
        Span::styled(format!("{glyph} "), icon_style),
        Span::styled(verb_shown, verb_style),
        Span::styled(" · ", theme::faint()),
        Span::styled(
            target_shown,
            if error_state {
                theme::error()
            } else {
                theme::dim()
            },
        ),
    ];
    if suffix_fits {
        spans.push(Span::styled(" · ", theme::faint()));
        spans.push(Span::styled(
            suffix,
            if error_state {
                theme::error()
            } else {
                theme::faint()
            },
        ));
    }
    if !mark.is_empty() {
        spans.push(Span::styled(mark, theme::faint()));
    }
    let row = RenderRow {
        entry_id,
        spans,
        links: Vec::new(),
        buttons: Vec::new(),
        action: if has_detail {
            RowAction::Toggle
        } else {
            RowAction::None
        },
        copy_meta: RowCopyMeta::default(),
    };
    (row, target_clipped)
}
