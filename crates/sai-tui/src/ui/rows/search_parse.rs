//! 搜索工具输出解析：将 Web 搜索 JSON、grep 命中、find 文件列表与 ls 目录条目
//! 解析为结构化数据，无法识别或异常时交由调用方回退展示原输出。

use serde_json::Value;

use crate::sanitize;

use super::search::SearchKind;

/// 单条 Web 搜索结果。
#[derive(Debug, Clone, Default)]
pub(super) struct WebItem {
    pub(super) title: String,
    pub(super) url: String,
    pub(super) snippet: String,
    pub(super) summary: String,
    pub(super) content: String,
    pub(super) site: String,
    pub(super) date: String,
}

/// 单条 grep 命中记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GrepHit {
    pub(super) path: String,
    pub(super) line_no: usize,
    pub(super) text: String,
}

/// grep 输出的解析结果（含原始提示与无法归类行，避免静默丢失原输出）。
#[derive(Debug, Clone, Default)]
pub(super) struct GrepParsed {
    pub(super) hits: Vec<GrepHit>,
    pub(super) notices: Vec<String>,
    pub(super) empty_notice: Option<String>,
    pub(super) other_lines: Vec<String>,
}

/// find 文件路径列表的解析结果。
#[derive(Debug, Clone, Default)]
pub(super) struct PathListParsed {
    pub(super) paths: Vec<String>,
    pub(super) notices: Vec<String>,
    pub(super) empty_notice: Option<String>,
}

/// 搜索卡片解析后的正文形态。
#[derive(Debug, Clone)]
pub(super) enum CardBody {
    Web { items: Vec<WebItem> },
    Grep(GrepParsed),
    Find(PathListParsed),
    Ls(PathListParsed),
    Raw,
}

/// 解析工具输出为对应搜索类型的结构化正文。
///
/// 参数:
/// - `kind`: 搜索工具分类
/// - `output`: 工具原始文本输出
///
/// 返回:
/// - 可结构化展示的正文，或 `Raw` 表示应回退原输出渲染
pub(super) fn parse_body(kind: SearchKind, output: &str) -> CardBody {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return match kind {
            SearchKind::Web => CardBody::Raw,
            SearchKind::Grep | SearchKind::Generic => CardBody::Grep(GrepParsed::default()),
            SearchKind::Find => CardBody::Find(PathListParsed::default()),
            SearchKind::Ls => CardBody::Ls(PathListParsed::default()),
        };
    }
    match kind {
        SearchKind::Web => match parse_web_items(trimmed) {
            Some(items) => CardBody::Web { items },
            None => CardBody::Raw,
        },
        SearchKind::Grep => {
            let parsed = parse_grep_output(trimmed);
            if parsed.hits.is_empty()
                && parsed.empty_notice.is_none()
                && !parsed.other_lines.is_empty()
            {
                CardBody::Raw
            } else {
                CardBody::Grep(parsed)
            }
        }
        SearchKind::Find => {
            let parsed = parse_path_list_output(trimmed, &["No files found matching pattern."]);
            if parsed.paths.is_empty() && parsed.empty_notice.is_none() && parsed.notices.is_empty()
            {
                CardBody::Find(parsed)
            } else if parsed.paths.is_empty() && parsed.empty_notice.is_none() {
                CardBody::Raw
            } else {
                CardBody::Find(parsed)
            }
        }
        SearchKind::Ls => {
            let parsed = parse_path_list_output(trimmed, &["(empty directory)"]);
            if parsed.paths.is_empty() && parsed.empty_notice.is_none() && parsed.notices.is_empty()
            {
                CardBody::Ls(parsed)
            } else if parsed.paths.is_empty() && parsed.empty_notice.is_none() {
                CardBody::Raw
            } else {
                CardBody::Ls(parsed)
            }
        }
        SearchKind::Generic => {
            let grep = parse_grep_output(trimmed);
            if !grep.hits.is_empty() || grep.empty_notice.is_some() {
                CardBody::Grep(grep)
            } else {
                CardBody::Raw
            }
        }
    }
}

/// 判断输出文本是否呈现明显错误信息形态（用于完成态下仍携带错误文本的兜底）。
///
/// 参数:
/// - `output`: 工具原始输出
///
/// 返回:
/// - 首行符合常见错误前缀时返回 `true`
pub(super) fn looks_like_error_text(output: &str) -> bool {
    let first = output.trim().lines().next().unwrap_or("").trim();
    if first.is_empty() {
        return false;
    }
    first.starts_with("error")
        || first.starts_with("Error")
        || first.starts_with("ERROR")
        || first.starts_with("fatal:")
        || first.contains("参数缺失")
        || first.starts_with("grep 正则表达式无效")
        || first.starts_with("grep 扫描")
        || first.starts_with("find 任务异常")
        || first.starts_with("无法读取")
        || first.starts_with("路径不存在")
        || first.starts_with("目录不存在")
}

/// 从 JSON 值按候选键提取非空字符串。
///
/// 参数:
/// - `value`: 待读取的 JSON 对象
/// - `keys`: 候选字段名（按优先级排序）
///
/// 返回:
/// - 第一个非空字符串
fn json_str(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value[*key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    })
}

/// 将单个 Web 搜索结果 JSON 对象归一化为 `WebItem`。
///
/// 参数:
/// - `value`: 单条结果 JSON
///
/// 返回:
/// - 含任意有效字段时返回 `Some(WebItem)`
fn parse_web_item(value: &Value) -> Option<WebItem> {
    if let Some(text) = value.as_str() {
        let trimmed = text.trim();
        return (!trimmed.is_empty()).then(|| WebItem {
            title: trimmed.to_string(),
            url: trimmed.to_string(),
            ..Default::default()
        });
    }
    value.as_object()?;
    let item = WebItem {
        title: json_str(value, &["title", "Title", "name"]).unwrap_or_default(),
        url: json_str(value, &["url", "Url", "URL", "link", "href"]).unwrap_or_default(),
        snippet: json_str(value, &["snippet", "Snippet", "description"]).unwrap_or_default(),
        summary: json_str(value, &["summary", "Summary"]).unwrap_or_default(),
        content: json_str(value, &["content", "Content", "text"]).unwrap_or_default(),
        site: json_str(value, &["site_name", "siteName", "site", "source"]).unwrap_or_default(),
        date: json_str(
            value,
            &["date", "published_at", "publishedAt", "publish_date"],
        )
        .unwrap_or_default(),
    };
    let non_empty = !item.title.is_empty()
        || !item.url.is_empty()
        || !item.snippet.is_empty()
        || !item.summary.is_empty()
        || !item.content.is_empty();
    non_empty.then_some(item)
}

/// 解析 `web_search` 的结构化 JSON 输出。
///
/// 参数:
/// - `output`: 已裁剪首尾空白的输出文本
///
/// 返回:
/// - 成功解析结果数组时返回 `Some`，非 JSON 或结构不符时返回 `None` 以便回退原输出
fn parse_web_items(output: &str) -> Option<Vec<WebItem>> {
    if !(output.starts_with('{') || output.starts_with('[')) {
        return None;
    }
    let value: Value = serde_json::from_str(output).ok()?;
    // 1. 标准 `{ results: [...] }` 结构
    if let Some(results) = value.get("results")
        && let Some(arr) = results.as_array()
    {
        return Some(arr.iter().filter_map(parse_web_item).collect());
    }
    // 2. 兼容直接返回结果数组或单条结果对象
    if let Some(arr) = value.as_array() {
        return Some(arr.iter().filter_map(parse_web_item).collect());
    }
    if value.get("title").is_some() || value.get("url").is_some() {
        return parse_web_item(&value).map(|item| vec![item]);
    }
    None
}

/// 从单行文本中拆分 grep 的 `path:line:text` 结构。
///
/// 参数:
/// - `line`: 单行原始输出
///
/// 返回:
/// - 成功匹配冒号数字冒号分隔时返回命中记录
fn split_grep_hit(line: &str) -> Option<GrepHit> {
    let mut search_from = 0usize;
    while let Some(rel) = line[search_from..].find(':') {
        let colon = search_from + rel;
        let rest = &line[colon + 1..];
        let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len > 0 && rest.as_bytes().get(digits_len) == Some(&b':') {
            let path = line[..colon].trim();
            let line_no = rest[..digits_len].parse::<usize>().ok()?;
            if !path.is_empty() {
                let text = sanitize::sanitize_inline(&rest[digits_len + 1..]);
                return Some(GrepHit {
                    path: sanitize::sanitize_inline(path),
                    line_no,
                    text,
                });
            }
        }
        search_from = colon + 1;
    }
    None
}

/// 解析 grep 输出文本为命中列表、提示行与未知原始行。
///
/// 参数:
/// - `output`: 已裁剪首尾空白的输出
///
/// 返回:
/// - `GrepParsed` 结构
fn parse_grep_output(output: &str) -> GrepParsed {
    let mut parsed = GrepParsed::default();
    for raw in output.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("No matches found.") {
            parsed.empty_notice = Some(trimmed.to_string());
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            parsed.notices.push(sanitize::sanitize_inline(trimmed));
            continue;
        }
        if let Some(hit) = split_grep_hit(raw) {
            parsed.hits.push(hit);
        } else {
            parsed.other_lines.push(sanitize::sanitize_inline(trimmed));
        }
    }
    parsed
}

/// 解析 find / ls 的逐行路径输出。
///
/// 参数:
/// - `output`: 已裁剪首尾空白的输出
/// - `empty_lines`: 表示空结果的原始提示行集合
///
/// 返回:
/// - `PathListParsed` 结构
fn parse_path_list_output(output: &str, empty_lines: &[&str]) -> PathListParsed {
    let mut parsed = PathListParsed::default();
    for raw in output.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if empty_lines.iter().any(|line| trimmed == *line) {
            parsed.empty_notice = Some(trimmed.to_string());
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            parsed.notices.push(sanitize::sanitize_inline(trimmed));
            continue;
        }
        parsed.paths.push(sanitize::sanitize_inline(trimmed));
    }
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_web_search_json_and_rejects_plain_text() {
        let output = r#"{
            "ok": true,
            "results": [
                {"title": "Rust 文档", "url": "https://doc.rust-lang.org", "snippet": "语言参考", "site_name": "rust-lang.org", "date": "2026-01-02"},
                {"title": "Async Book", "url": "https://rust-lang.github.io/async-book/"}
            ]
        }"#;
        let CardBody::Web { items } = parse_body(SearchKind::Web, output) else {
            panic!("expected web items");
        };
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Rust 文档");
        assert_eq!(items[0].site, "rust-lang.org");
        assert_eq!(items[1].url, "https://rust-lang.github.io/async-book/");
        assert!(matches!(
            parse_body(SearchKind::Web, "plain text results"),
            CardBody::Raw
        ));
    }

    #[test]
    fn parses_grep_hits_with_windows_path_and_notices() {
        let output = "src/a.rs:12:fn main() {}\nC:\\work\\b.rs:3:let x = 1;\n\n[Reached match limit (100). Narrow path or pattern for more.]";
        let CardBody::Grep(parsed) = parse_body(SearchKind::Grep, output) else {
            panic!("expected grep hits");
        };
        assert_eq!(parsed.hits.len(), 2);
        assert_eq!(
            (parsed.hits[0].path.as_str(), parsed.hits[0].line_no),
            ("src/a.rs", 12)
        );
        assert_eq!(parsed.hits[1].path, "C:\\work\\b.rs");
        assert_eq!(parsed.notices.len(), 1);
        assert!(matches!(
            parse_body(SearchKind::Grep, "unexpected raw log line"),
            CardBody::Raw
        ));
    }

    #[test]
    fn detects_error_output_prefixes() {
        assert!(looks_like_error_text("error: connection refused"));
        assert!(looks_like_error_text("无法读取目录 `/tmp`"));
        assert!(!looks_like_error_text("src/main.rs:1:fn main() {}"));
    }
}
