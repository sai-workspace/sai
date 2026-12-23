//! 【正文渲染】【Code Mode 专用工具卡片】以 JavaScript 词法高亮与 Cell 运行元信息清晰呈现
//! `exec` / `wait` 持久沙箱编排调用，支持脚本折叠、pragma 参数提取与无损软折行划词复制。

use ratatui::style::Modifier;
use ratatui::text::Span;
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use crate::kernel::code_mode::parse_exec_source;
use crate::linebreak;
use crate::markdown;
use crate::sanitize;
use crate::theme;
use crate::transcript::{FoldSection, Transcript};

use super::fold::{self, ActionBarOptions};
use super::tool_meta::push_detail_lines;
use super::{RenderRow, RowAction, RowCopyMeta, ToolLabelStyle};

/// `exec` 脚本正文首次展开时的默认最大视觉行数。
const EXEC_SCRIPT_INITIAL_LINES: usize = 12;

/// 【正文渲染】【构建 Code Mode 工具卡片】渲染 `exec` / `wait` 工具头、展开态 JS 脚本代码与 Cell 输出。
///
/// 参数:
/// - `entry_id`: 时间线条目 ID
/// - `transcript`: 对话记录（用于读取长脚本/长输出步进展开限额）
/// - `name`: 工具名（`exec` 或 `wait`）
/// - `title`: 原始工具标题
/// - `kind`: 归一化工具类别（`code_mode`）
/// - `status`: 工具执行状态
/// - `raw_input`: 工具入参 JSON（含 `code`/`cell_id`/`yield_time_ms`/`terminate` 等）
/// - `output`: Cell 观察结果或错误输出
/// - `expanded`: 是否展开详情
/// - `width`: 正文可用列宽
/// - `busy`: 当前会话是否处于活跃生成态
/// - `elapsed_ms`: 当前帧动画毫秒计数
/// - `tool_labels`: 双语界面标签风格
/// - `out`: 输出视觉行缓冲区
#[allow(clippy::too_many_arguments)]
pub(super) fn build_code_mode_tool(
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
    let is_wait = name.trim().eq_ignore_ascii_case("wait");
    let is_terminate = is_wait
        && raw_input
            .and_then(|v| v.get("terminate"))
            .and_then(Value::as_bool)
            == Some(true);

    // 1. 解析顶部状态图标与双语动词标签
    let (icon, icon_style) = match status {
        "completed" => ("✓", theme::good()),
        "failed" | "error" | "cancelled" => ("✕", theme::error()),
        "pending" => ("◌", theme::warn()),
        _ => {
            let cell = if busy {
                crate::ui::motion::tool_indicator(elapsed_ms)
            } else {
                crate::ui::motion::background_indicator(elapsed_ms)
            };
            (cell.glyph, cell.style)
        }
    };
    let verb = if is_terminate {
        crate::i18n::t(tool_labels, "终止 Cell", "Terminate Cell")
    } else {
        tool_labels.tool_verb(kind, name, status)
    };

    // 2. 提取首行摘要、脚本行数与 Cell 元徽标（无 Emoji）
    let (brief, meta_badge, parsed_script, pragma_summary) =
        extract_code_mode_header_meta(is_wait, is_terminate, title, raw_input, output, tool_labels);
    let has_body = parsed_script.is_some() || !output.trim().is_empty() || pragma_summary.is_some();
    let fold_mark = if !has_body {
        ""
    } else if expanded {
        " ▾"
    } else {
        " ▸"
    };

    let prefix_w = 2usize;
    let badge_text = meta_badge
        .as_deref()
        .map(|b| format!(" · {b}"))
        .unwrap_or_default();
    let reserve_w = prefix_w + badge_text.width() + fold_mark.width();
    let summary_room = usize::from(width).saturating_sub(reserve_w).max(8);
    let verb_style = if matches!(status, "failed" | "error" | "cancelled") {
        theme::error()
    } else if is_terminate {
        theme::warn().add_modifier(Modifier::BOLD)
    } else {
        theme::code_keyword().add_modifier(Modifier::BOLD)
    };
    let mut header_spans = vec![Span::styled(format!("{icon} "), icon_style)];
    if brief.is_empty() {
        header_spans.push(Span::styled(
            linebreak::clip(verb, u16::try_from(summary_room).unwrap_or(u16::MAX)),
            verb_style,
        ));
    } else {
        let verb_clipped = linebreak::clip(verb, u16::try_from(summary_room).unwrap_or(u16::MAX));
        let verb_w = verb_clipped.width();
        header_spans.push(Span::styled(verb_clipped, verb_style));
        header_spans.push(Span::styled(" · ", theme::faint()));
        let brief_room = summary_room.saturating_sub(verb_w + 3).max(4);
        header_spans.push(Span::styled(
            linebreak::clip(&brief, u16::try_from(brief_room).unwrap_or(u16::MAX)),
            theme::md_code(),
        ));
    }
    if !badge_text.is_empty() {
        let badge_style = if is_terminate {
            theme::warn()
        } else {
            theme::accent()
        };
        header_spans.push(Span::styled(badge_text, badge_style));
    }
    if !fold_mark.is_empty() {
        header_spans.push(Span::styled(fold_mark, theme::faint()));
    }
    out.push(RenderRow {
        entry_id,
        spans: header_spans,
        links: Vec::new(),
        buttons: Vec::new(),
        action: if has_body {
            RowAction::Toggle
        } else {
            RowAction::None
        },
        copy_meta: RowCopyMeta::content(2),
    });

    if !expanded || !has_body {
        return;
    }

    let inner_w = usize::from(width.saturating_sub(2)).max(12);
    let trimmed_out = output.trim();
    let has_output = !trimmed_out.is_empty();

    // 3. 展示 `// @exec:` pragma 或 `wait` 控制参数元行
    if let Some(meta_line) = pragma_summary {
        let (head, rest) = meta_line
            .split_once(" · ")
            .unwrap_or((meta_line.as_str(), ""));
        let head_clipped = linebreak::clip(head, inner_w as u16);
        let head_w = head_clipped.width();
        let head_style = if head == "@exec" {
            theme::code_macro()
        } else {
            theme::accent()
        };
        let mut spans = vec![
            Span::styled("│ ", theme::faint()),
            Span::styled(head_clipped, head_style),
        ];
        if !rest.is_empty() {
            spans.push(Span::styled(" · ", theme::faint()));
            let rest_room = inner_w.saturating_sub(head_w + 3).max(4);
            spans.push(Span::styled(
                linebreak::clip(rest, u16::try_from(rest_room).unwrap_or(u16::MAX)),
                theme::dim(),
            ));
        }
        out.push(RenderRow {
            entry_id,
            spans,
            links: Vec::new(),
            buttons: Vec::new(),
            action: RowAction::Toggle,
            copy_meta: RowCopyMeta::decorative_line(2),
        });
    }

    // 4. `exec` 展开态按 JavaScript 词法高亮渲染脚本正文，超长时提供增量展开条
    let mut emitted_bottom_collapse = false;
    if let Some(code_body) = parsed_script {
        let script_limit = transcript
            .fold_reveal(entry_id, FoldSection::ToolCommand)
            .effective_limit(EXEC_SCRIPT_INITIAL_LINES);
        push_js_script_lines(
            entry_id,
            &code_body,
            inner_w,
            script_limit,
            !has_output,
            width,
            tool_labels,
            out,
        );
        emitted_bottom_collapse = !has_output;
    }

    // 5. 展示 Cell 运行输出（标准输出 / 返回值 / 运行中提示 / 报错栈）
    if has_output {
        let out_limit = transcript
            .fold_reveal(entry_id, FoldSection::ToolOutput)
            .effective_limit(24);
        let output_style = if matches!(status, "failed" | "error" | "cancelled") {
            theme::error()
        } else {
            theme::dim()
        };
        push_detail_lines(
            entry_id,
            trimmed_out,
            output_style,
            inner_w,
            (FoldSection::ToolOutput, out_limit),
            true,
            width,
            tool_labels,
            out,
        );
        emitted_bottom_collapse = true;
    }

    if !emitted_bottom_collapse {
        out.push(fold::collapse_bar(entry_id, width, tool_labels));
    }
}

/// 从 `exec` / `wait` 入参与输出提取标题摘要、紧凑元徽标、清洗后 JS 源码及参数说明行。
fn extract_code_mode_header_meta(
    is_wait: bool,
    is_terminate: bool,
    title: &str,
    raw_input: Option<&Value>,
    output: &str,
    lang: ToolLabelStyle,
) -> (String, Option<String>, Option<String>, Option<String>) {
    if is_wait {
        let cell_id = raw_input
            .and_then(|v| v.get("cell_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("cell");
        let mut params = vec![format!("cell={cell_id}")];
        if let Some(ms) = raw_input
            .and_then(|v| v.get("yield_time_ms"))
            .and_then(Value::as_u64)
        {
            params.push(format!("yield={ms}ms"));
        }
        if let Some(tok) = raw_input
            .and_then(|v| v.get("max_tokens"))
            .and_then(Value::as_u64)
        {
            params.push(format!("max_tokens={tok}"));
        }
        if is_terminate {
            params.push("terminate=true".into());
        }
        let badge = if is_terminate {
            Some(crate::i18n::t(lang, "已终止", "terminated").to_string())
        } else {
            Some(cell_id.to_string())
        };
        return (cell_id.to_string(), badge, None, Some(params.join(" · ")));
    }

    let raw_code = raw_input
        .and_then(|v| v.get("code"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(src) = raw_code else {
        let clean = sanitize::sanitize_inline(title);
        let brief = clean
            .strip_prefix("exec:")
            .map(str::trim)
            .unwrap_or(&clean)
            .to_string();
        return (brief, extract_cell_id_from_output(output), None, None);
    };

    let (clean_code, pragma_yield, pragma_tokens) = match parse_exec_source(src) {
        Ok(p) => (p.code, p.yield_time_ms, p.max_output_tokens),
        Err(_) => (src.to_string(), None, None),
    };
    let line_cnt = clean_code.lines().count().max(1);
    let first_line = clean_code
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("//"))
        .or_else(|| clean_code.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("js");

    let yield_ms = raw_input
        .and_then(|v| v.get("yield_time_ms"))
        .and_then(Value::as_u64)
        .or(pragma_yield);
    let max_tok = raw_input
        .and_then(|v| v.get("max_output_tokens"))
        .and_then(Value::as_u64)
        .or(pragma_tokens.map(|v| v as u64));

    let mut meta_parts = vec![format!("JS · {line_cnt}L")];
    if let Some(cid) = extract_cell_id_from_output(output) {
        meta_parts.push(cid);
    }
    let mut param_parts = Vec::new();
    if let Some(ms) = yield_ms {
        param_parts.push(format!("yield={ms}ms"));
    }
    if let Some(tok) = max_tok {
        param_parts.push(format!("max_tokens={tok}"));
    }
    let pragma_line =
        (!param_parts.is_empty()).then(|| format!("@exec · {}", param_parts.join(" · ")));
    (
        sanitize::sanitize_inline(first_line),
        Some(meta_parts.join(" · ")),
        Some(clean_code),
        pragma_line,
    )
}

/// 从 Cell 输出文本中提取形如 `cell-1` 的标识用于顶栏轻量徽标。
fn extract_cell_id_from_output(output: &str) -> Option<String> {
    let idx = output.find("cell-")?;
    let rest = &output[idx..];
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(rest.len());
    let cid = &rest[..end];
    (cid.len() > "cell-".len()).then(|| cid.to_string())
}

/// 按 JavaScript 语法高亮与精确软折行复制元信息逐行渲染 `exec` 脚本正文。
#[allow(clippy::too_many_arguments)]
fn push_js_script_lines(
    entry_id: u64,
    script: &str,
    inner_w: usize,
    max_lines: usize,
    include_collapse: bool,
    width: u16,
    tool_labels: ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    let clean = sanitize::sanitize_multiline(script, 4);
    let mut hl = markdown::code::Highlighter::new(markdown::code::find_language("javascript"));
    let body_w = inner_w.saturating_sub(2).max(8);
    let mut rendered: Vec<(Vec<Span<'static>>, RowCopyMeta)> = Vec::new();
    for raw_line in clean.lines() {
        let pieces = hl.line(raw_line);
        let pieces = if pieces.is_empty() {
            vec![markdown::inline::Piece::new("", theme::text())]
        } else {
            pieces
        };
        for fl in markdown::inline::fold(&pieces, body_w as u16) {
            let copy_meta = RowCopyMeta::from_folded(4, false, &fl);
            let mut spans = Vec::with_capacity(2 + fl.spans.len());
            spans.push(Span::styled("│ ", theme::faint()));
            spans.push(Span::raw("  "));
            spans.extend(fl.spans);
            rendered.push((spans, copy_meta));
        }
    }
    let omitted = rendered.len().saturating_sub(max_lines);
    for (spans, copy_meta) in rendered.into_iter().take(max_lines) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{self, ThemePreset};
    use serde_json::json;

    /// 【正文渲染】【Code Mode 配色】无参数，验证 exec 头部动词、右侧命令片段、元徽标、pragma 行与失败输出使用主题语义色，无返回值。
    #[test]
    fn colors_exec_header_pragma_and_error_output() {
        theme::init(ThemePreset::MiyuLavender, true);
        let mut tr = Transcript::new();
        let input = json!({ "code": "const a = 1;", "yield_time_ms": 5000 });
        let output = "cell-1\nScript completed\nWall time 10ms";
        let id = tr.upsert_tool(
            "cm1".into(),
            Some("exec".into()),
            Some("exec".into()),
            Some("code_mode".into()),
            Some("completed".into()),
            Some(input.clone()),
            Some(output.into()),
            Vec::new(),
        );
        let mut rows = Vec::new();
        build_code_mode_tool(
            id,
            &tr,
            "exec",
            "exec",
            "code_mode",
            "completed",
            Some(&input),
            output,
            true,
            80,
            false,
            0,
            ToolLabelStyle::Zh,
            &mut rows,
        );
        let header = &rows[0];
        assert_eq!(header.spans[0].style, theme::good());
        let verb = header
            .spans
            .iter()
            .find(|s| s.style == theme::code_keyword().add_modifier(Modifier::BOLD))
            .expect("exec verb should use code keyword bold style");
        assert!(!verb.content.trim().is_empty());
        let command = header
            .spans
            .iter()
            .find(|s| s.content.contains("const a = 1;"))
            .expect("exec command snippet");
        assert_eq!(command.style, theme::md_code());
        let badge = header
            .spans
            .iter()
            .find(|s| s.content.contains("JS"))
            .expect("JS meta badge");
        assert_eq!(badge.style, theme::accent());
        let pragma = rows
            .iter()
            .find(|r| r.spans.iter().any(|s| s.content.as_ref() == "@exec"))
            .expect("pragma row");
        let pragma_head = pragma
            .spans
            .iter()
            .find(|s| s.content.as_ref() == "@exec")
            .expect("pragma head");
        assert_eq!(pragma_head.style, theme::code_macro());

        let fail_input = json!({ "code": "throw new Error('boom');" });
        let fid = tr.upsert_tool(
            "cm2".into(),
            Some("exec".into()),
            Some("exec".into()),
            Some("code_mode".into()),
            Some("failed".into()),
            Some(fail_input.clone()),
            Some("boom".into()),
            Vec::new(),
        );
        rows.clear();
        build_code_mode_tool(
            fid,
            &tr,
            "exec",
            "exec",
            "code_mode",
            "failed",
            Some(&fail_input),
            "boom",
            true,
            80,
            false,
            0,
            ToolLabelStyle::Zh,
            &mut rows,
        );
        let failed_header = &rows[0];
        assert_eq!(failed_header.spans[0].style, theme::error());
        let failed_verb = failed_header
            .spans
            .iter()
            .find(|s| s.content.as_ref() != "✕ " && s.style == theme::error())
            .expect("failed verb should use error style");
        assert!(!failed_verb.content.trim().is_empty());
        let failed_command = failed_header
            .spans
            .iter()
            .find(|s| s.content.contains("throw new Error('boom');"))
            .expect("failed exec command snippet");
        assert_eq!(failed_command.style, theme::md_code());
        let output_span = rows
            .iter()
            .flat_map(|r| r.spans.iter())
            .find(|s| s.content.as_ref() == "boom")
            .expect("error output span");
        assert_eq!(output_span.style, theme::error());
    }

    /// 【正文渲染】【Code Mode 配色】无参数，验证 wait 终止卡动词与徽标使用告警色且参数行首段使用强调色，无返回值。
    #[test]
    fn colors_terminate_wait_header_and_params() {
        theme::init(ThemePreset::MiyuLavender, true);
        let mut tr = Transcript::new();
        let input = json!({ "cell_id": "cell-9", "terminate": true });
        let id = tr.upsert_tool(
            "cm3".into(),
            Some("wait".into()),
            Some("wait".into()),
            Some("code_mode".into()),
            Some("completed".into()),
            Some(input.clone()),
            Some("terminated".into()),
            Vec::new(),
        );
        let mut rows = Vec::new();
        build_code_mode_tool(
            id,
            &tr,
            "wait",
            "wait",
            "code_mode",
            "completed",
            Some(&input),
            "terminated",
            true,
            80,
            false,
            0,
            ToolLabelStyle::Zh,
            &mut rows,
        );
        let header = &rows[0];
        let verb = header
            .spans
            .iter()
            .find(|s| s.style == theme::warn().add_modifier(Modifier::BOLD))
            .expect("terminate verb should use warn bold style");
        assert!(verb.content.contains("Cell"));
        let badge = header
            .spans
            .iter()
            .find(|s| s.content.contains("已终止"))
            .expect("terminated badge");
        assert_eq!(badge.style, theme::warn());
        let meta = rows
            .iter()
            .find(|r| r.spans.iter().any(|s| s.content.as_ref() == "cell=cell-9"))
            .expect("wait params row");
        let head = meta
            .spans
            .iter()
            .find(|s| s.content.as_ref() == "cell=cell-9")
            .expect("wait param head");
        assert_eq!(head.style, theme::accent());
    }
}
