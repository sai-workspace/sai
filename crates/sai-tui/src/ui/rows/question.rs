//! 【代理提问】【时间线问答卡片】渲染 `ask_question` / `elicitation` 的完整问题、说明与用户回答细则，
//! 默认展开且不做 24 行截断，确保用户回答后与会话恢复后均可完整审阅每一道问题与答复。

use std::borrow::Cow;

use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::sanitize;
use crate::theme;
use crate::transcript::{QuestionAnswer, QuestionRecord, Transcript};

use super::{RenderRow, RowAction, RowCopyMeta, ToolLabelStyle};

/// 构建向用户提问工具的时间线渲染行（默认展开展示全部问题、说明与用户回答，不截断）。
///
/// 参数:
/// - `entry_id`: 时间线条目 ID
/// - `transcript`: 会话记录（优先读取实时挂载的 `QuestionRecord`）
/// - `name`: 工具名
/// - `title`: 工具展示标题
/// - `kind`: 工具类别
/// - `status`: 工具状态
/// - `raw_input`: 工具入参 JSON（历史回放兜底解析）
/// - `output`: 工具输出文本（历史回放兜底解析）
/// - `expanded`: 当前是否展开细则
/// - `width`: 正文区可用列宽
/// - `elapsed_ms`: 应用运行时长（毫秒）
/// - `tool_labels`: 中英文语义标签风格
/// - `out`: 目标渲染行列表
#[allow(clippy::too_many_arguments)]
pub(super) fn build_question_tool(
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
    elapsed_ms: u64,
    tool_labels: ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    let record: Option<Cow<'_, QuestionRecord>> = transcript
        .question_record(entry_id)
        .map(Cow::Borrowed)
        .or_else(|| {
            QuestionRecord::from_tool_fallback(title, status, raw_input, output).map(Cow::Owned)
        });

    let effective_cancelled = record.as_ref().is_some_and(|r| r.cancelled)
        || matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "cancelled" | "canceled"
        );
    let is_error = matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "failed" | "error"
    );
    let is_pending = record.as_ref().is_some_and(|r| r.pending)
        || (!effective_cancelled
            && !is_error
            && matches!(
                status.trim().to_ascii_lowercase().as_str(),
                "in_progress" | "pending" | "running"
            ));

    let (icon, icon_style, verb_style) = if is_error {
        ("✕", theme::error(), theme::error())
    } else if effective_cancelled {
        ("✕", theme::warn(), theme::warn())
    } else if is_pending {
        let cell = crate::ui::motion::ask_indicator(elapsed_ms);
        (cell.glyph, cell.style, theme::accent())
    } else {
        ("✓", theme::good(), theme::model())
    };

    let verb = tool_labels.tool_verb(kind, name, status);
    let has_detail = record.is_some();
    let fold_mark = if !has_detail {
        ""
    } else if expanded {
        " ▾"
    } else {
        " ▸"
    };
    let used = 2 + verb.width() + 3 + fold_mark.width();
    let mut rest_room = usize::from(width).saturating_sub(used).max(6);
    // 【代理提问】【已答进度】仅在展开且有足够空间时显示答题数量，折叠态保留首题摘要
    let progress = record
        .as_deref()
        .filter(|r| {
            expanded && !is_pending && !is_error && !effective_cancelled && r.items.len() > 1
        })
        .and_then(|r| {
            let done = r
                .items
                .iter()
                .filter(|item| match &item.answer {
                    QuestionAnswer::Selected(items) => !items.is_empty(),
                    QuestionAnswer::Boolean(_) => true,
                    QuestionAnswer::Text(s) => !s.trim().is_empty(),
                    _ => false,
                })
                .count();
            let label = match tool_labels {
                ToolLabelStyle::Zh => format!(" · 已答 {done}/{}", r.items.len()),
                ToolLabelStyle::Semantic => format!(" · {done}/{} answered", r.items.len()),
            };
            (rest_room >= label.width() + 15).then_some(label)
        });
    if let Some(label) = &progress {
        rest_room -= label.width();
    }
    let (summary_detail, top_msg_in_header) =
        build_header_summary(record.as_deref(), title, expanded, rest_room, tool_labels);

    // 1. 卡片标题行（支持点击手动收起/展开，默认保持展开且避免与展开正文重复题干/说明）
    let mut header_spans = vec![
        Span::styled(format!("{icon} "), icon_style),
        Span::styled(verb.to_string(), verb_style),
    ];
    if !summary_detail.is_empty() {
        header_spans.push(Span::styled(" · ", theme::faint()));
        header_spans.push(Span::styled(
            linebreak::clip(&summary_detail, rest_room as u16),
            theme::dim(),
        ));
    }
    if let Some(label) = progress {
        header_spans.push(Span::styled(label, theme::good()));
    }
    if !fold_mark.is_empty() {
        header_spans.push(Span::styled(fold_mark, theme::faint()));
    }
    out.push(RenderRow {
        entry_id,
        spans: header_spans,
        links: Vec::new(),
        buttons: Vec::new(),
        action: if has_detail {
            RowAction::Toggle
        } else {
            RowAction::None
        },
        copy_meta: RowCopyMeta::default(),
    });

    if !expanded {
        return;
    }
    let Some(rec) = record else {
        return;
    };

    let inner_w = usize::from(width.saturating_sub(2)).max(8);

    // 2. 顶层背景说明与可选 URL（已在标题行完整呈现或与首题重复时跳过，避免重复文字）
    let top_msg = rec.message.trim();
    let dup_first = rec
        .items
        .first()
        .is_some_and(|it| it.question.trim() == top_msg);
    if !top_msg_in_header && !top_msg.is_empty() && !dup_first {
        push_rail_wrapped(
            entry_id,
            "",
            theme::faint(),
            top_msg,
            theme::dim(),
            inner_w,
            out,
        );
    }
    if let Some(url) = &rec.url {
        let clean_url = sanitize::sanitize_inline(url.trim());
        if !clean_url.is_empty() {
            let clipped = linebreak::clip(&clean_url, inner_w as u16);
            let url_w = u16::try_from(clipped.width()).unwrap_or(0);
            out.push(RenderRow {
                entry_id,
                spans: vec![
                    Span::styled("│ ", theme::faint()),
                    Span::styled(clipped, theme::md_url()),
                ],
                links: vec![(2, 2 + url_w, clean_url)],
                buttons: Vec::new(),
                action: RowAction::None,
                copy_meta: RowCopyMeta::content(2),
            });
        }
    }

    // 3. 逐题完整渲染问题、说明与用户回答（全量折行，永不截断）
    let multi = rec.items.len() > 1;
    let is_en = matches!(tool_labels, ToolLabelStyle::Semantic);
    for (idx, item) in rec.items.iter().enumerate() {
        if idx > 0 {
            out.push(RenderRow {
                entry_id,
                spans: vec![Span::styled("│", theme::faint())],
                links: Vec::new(),
                buttons: Vec::new(),
                action: RowAction::None,
                copy_meta: RowCopyMeta::decorative_line(2),
            });
        }
        let q_prefix = match (multi, is_en) {
            (true, true) => format!("Q{} ", idx + 1),
            (true, false) => format!("问{} ", idx + 1),
            (false, true) => "Q ".to_string(),
            (false, false) => "问 ".to_string(),
        };
        let label_w = q_prefix.width();
        let a_base = if is_en { "A" } else { "答" };
        let a_prefix = format!(
            "{a_base}{}",
            " ".repeat(label_w.saturating_sub(a_base.width()).max(1))
        );
        let sub_indent = " ".repeat(label_w);

        push_rail_wrapped(
            entry_id,
            &q_prefix,
            theme::accent_bold(),
            &item.question,
            theme::text().add_modifier(Modifier::BOLD),
            inner_w,
            out,
        );

        if !item.description.trim().is_empty() && item.description.trim() != item.question.trim() {
            push_rail_wrapped(
                entry_id,
                &sub_indent,
                theme::dim(),
                &item.description,
                theme::dim(),
                inner_w,
                out,
            );
        }

        // 等待回答态顺带列出全部候选项，便于在时间线中对照阅读
        if item.answer == QuestionAnswer::Pending && !item.options.is_empty() {
            for (opt_i, opt) in item.options.iter().enumerate() {
                let opt_prefix = format!("{sub_indent}{}. ", opt_i + 1);
                let opt_text = localize_question_token(opt, is_en);
                push_rail_wrapped(
                    entry_id,
                    &opt_prefix,
                    theme::faint(),
                    &opt_text,
                    theme::dim(),
                    inner_w,
                    out,
                );
            }
        }

        render_answer_rows(
            entry_id,
            &item.answer,
            &a_prefix,
            &sub_indent,
            rec.raw_output.is_some(),
            is_en,
            inner_w,
            out,
        );
    }

    // 4. 若无结构化题目但属于 URL/确认式提问，明确展示确认或取消结果
    if rec.items.is_empty() && rec.raw_output.is_none() {
        let a_prefix = if is_en { "A " } else { "答 " };
        let (label, st) = if effective_cancelled {
            (if is_en { "Cancelled" } else { "已取消" }, theme::warn())
        } else if is_pending {
            (
                if is_en {
                    "Waiting for confirmation…"
                } else {
                    "等待确认…"
                },
                theme::dim(),
            )
        } else {
            (if is_en { "Confirmed" } else { "已确认" }, theme::good())
        };
        push_rail_wrapped(entry_id, a_prefix, st, label, st, inner_w, out);
    }

    // 5. 历史回放的非结构化回答文本全量折行输出（不套 24 行截断限制）
    if let Some(raw) = &rec.raw_output {
        if !rec.items.is_empty() {
            out.push(RenderRow {
                entry_id,
                spans: vec![Span::styled("│", theme::faint())],
                links: Vec::new(),
                buttons: Vec::new(),
                action: RowAction::None,
                copy_meta: RowCopyMeta::decorative_line(2),
            });
        }
        let a_prefix = if is_en { "A " } else { "答 " };
        push_rail_wrapped(
            entry_id,
            a_prefix,
            theme::good().add_modifier(Modifier::BOLD),
            raw,
            theme::text(),
            inner_w,
            out,
        );
    }
}

/// 渲染单道题的回答行（兼容单选、多选、自由文本、布尔确认、取消态与等待态）。
#[allow(clippy::too_many_arguments)]
fn render_answer_rows(
    entry_id: u64,
    answer: &QuestionAnswer,
    a_prefix: &str,
    sub_indent: &str,
    has_raw_fallback: bool,
    is_en: bool,
    inner_w: usize,
    out: &mut Vec<RenderRow>,
) {
    let good_bold = theme::good().add_modifier(Modifier::BOLD);
    match answer {
        QuestionAnswer::Selected(picks) => {
            let localized: Vec<String> = picks
                .iter()
                .map(|p| localize_question_token(p, is_en))
                .collect();
            if localized.len() <= 1 {
                let text = localized.first().map(String::as_str).unwrap_or("");
                push_rail_wrapped(
                    entry_id,
                    a_prefix,
                    good_bold,
                    text,
                    theme::text(),
                    inner_w,
                    out,
                );
            } else {
                let joined = localized.join(if is_en { ", " } else { "、" });
                let avail = inner_w.saturating_sub(a_prefix.width());
                if !joined.contains('\n') && joined.width() <= avail {
                    push_rail_wrapped(
                        entry_id,
                        a_prefix,
                        good_bold,
                        &joined,
                        theme::text(),
                        inner_w,
                        out,
                    );
                } else {
                    for (p_idx, pick) in localized.iter().enumerate() {
                        let lead = if p_idx == 0 {
                            a_prefix.to_string()
                        } else {
                            sub_indent.to_string()
                        };
                        let bullet = format!("✓ {pick}");
                        push_rail_wrapped(
                            entry_id,
                            &lead,
                            good_bold,
                            &bullet,
                            theme::text(),
                            inner_w,
                            out,
                        );
                    }
                }
            }
        }
        QuestionAnswer::Text(text) => {
            push_rail_wrapped(
                entry_id,
                a_prefix,
                good_bold,
                text,
                theme::text(),
                inner_w,
                out,
            );
        }
        QuestionAnswer::Boolean(val) => {
            let label = match (val, is_en) {
                (true, true) => "Yes",
                (false, true) => "No",
                (true, false) => "是 (Yes)",
                (false, false) => "否 (No)",
            };
            push_rail_wrapped(
                entry_id,
                a_prefix,
                good_bold,
                label,
                theme::text(),
                inner_w,
                out,
            );
        }
        QuestionAnswer::Cancelled => {
            let label = if is_en { "Cancelled" } else { "已取消" };
            push_rail_wrapped(
                entry_id,
                a_prefix,
                theme::warn(),
                label,
                theme::warn(),
                inner_w,
                out,
            );
        }
        QuestionAnswer::Pending => {
            let label = if is_en {
                "Waiting for answer…"
            } else {
                "等待回答…"
            };
            push_rail_wrapped(
                entry_id,
                a_prefix,
                theme::dim(),
                label,
                theme::dim(),
                inner_w,
                out,
            );
        }
        QuestionAnswer::Unanswered => {
            if !has_raw_fallback {
                let label = if is_en { "Unanswered" } else { "未作答" };
                push_rail_wrapped(
                    entry_id,
                    a_prefix,
                    theme::faint(),
                    label,
                    theme::faint(),
                    inner_w,
                    out,
                );
            }
        }
    }
}

/// 生成提问卡片标题行的紧凑摘要文案。
fn localize_question_token(raw: &str, is_en: bool) -> String {
    if !is_en {
        return raw.to_string();
    }
    if raw == "是 (Yes)" {
        return "Yes".to_string();
    }
    if raw == "否 (No)" {
        return "No".to_string();
    }
    if let Some(rest) = raw.strip_prefix("自定义: ") {
        return format!("Custom: {rest}");
    }
    raw.to_string()
}

/// 生成提问卡片标题行摘要，并标注是否已在标题行完整呈现了顶层 `message`（避免展开正文重复）。
///
/// 参数:
/// - `record`: 结构化问答记录
/// - `fallback_title`: 工具原始标题兜底
/// - `expanded`: 当前卡片是否处于展开态
/// - `rest_room`: 标题行摘要区可用列宽
/// - `tool_labels`: 中英文语义标签风格
///
/// 返回:
/// - `(标题行摘要文案, 顶层 message 是否已完整展示在标题行中)`
fn build_header_summary(
    record: Option<&QuestionRecord>,
    fallback_title: &str,
    expanded: bool,
    rest_room: usize,
    tool_labels: ToolLabelStyle,
) -> (String, bool) {
    if let Some(rec) = record {
        let count = rec.items.len();
        if expanded {
            // 1. 展开多题时标题仅保留题数，正文逐题展示完整 Q1..QN，杜绝首题重复
            if count > 1 {
                let label = match tool_labels {
                    ToolLabelStyle::Zh => format!("{count} 个问题"),
                    ToolLabelStyle::Semantic => format!("{count} questions"),
                };
                return (label, false);
            }
            // 2. 展开单题时不在标题重复题干；若顶层背景说明单行完整放得下则上移至标题行
            if count == 1 {
                let raw_msg = rec.message.trim();
                let first_q = rec.items[0].question.trim();
                if !raw_msg.is_empty() && raw_msg != first_q && !raw_msg.contains('\n') {
                    let clean_msg = sanitize::sanitize_inline(raw_msg);
                    if !clean_msg.is_empty() && clean_msg.width() <= rest_room {
                        return (clean_msg, true);
                    }
                }
                return (String::new(), false);
            }
            // 3. 无结构化题目（URL/确认态）时优先单行无裁切放标题行，否则全部交由正文折行
            let raw_msg = rec.message.trim();
            if !raw_msg.is_empty() {
                if !raw_msg.contains('\n') {
                    let clean_msg = sanitize::sanitize_inline(raw_msg);
                    if !clean_msg.is_empty() && clean_msg.width() <= rest_room {
                        return (clean_msg, true);
                    }
                }
                return (String::new(), false);
            }
        } else {
            if count > 1 {
                let first = sanitize::sanitize_inline(&rec.items[0].question);
                let label = match tool_labels {
                    ToolLabelStyle::Zh => format!("{count} 个问题 · {first}"),
                    ToolLabelStyle::Semantic => format!("{count} questions · {first}"),
                };
                return (label, false);
            }
            if count == 1 {
                return (sanitize::sanitize_inline(&rec.items[0].question), false);
            }
            if !rec.message.trim().is_empty() {
                return (sanitize::sanitize_inline(&rec.message), false);
            }
        }
    }
    let clean = sanitize::sanitize_inline(fallback_title);
    if matches!(
        clean.trim().to_ascii_lowercase().as_str(),
        "" | "ask_user"
            | "ask_question"
            | "askuserquestion"
            | "ask_user_question"
            | "ask user question"
    ) {
        (String::new(), false)
    } else {
        (clean, false)
    }
}

/// 以左侧 `│ ` 竖线与悬挂缩进完整折行输出问答内容，保留原始换行且不截断任何文字。
#[allow(clippy::too_many_arguments)]
fn push_rail_wrapped(
    entry_id: u64,
    prefix: &str,
    prefix_style: Style,
    text: &str,
    text_style: Style,
    inner_w: usize,
    out: &mut Vec<RenderRow>,
) {
    let clean = sanitize::sanitize_multiline(text.trim_matches('\n'), 4);
    let prefix_w = prefix.width();
    let body_w = inner_w.saturating_sub(prefix_w).max(4);
    let indent = " ".repeat(prefix_w);
    let mut is_first_line = true;

    for raw in clean.split('\n') {
        let cells: Vec<&str> = raw.graphemes(true).collect();
        let ranges = linebreak::lines(&cells, body_w);
        let total_wraps = ranges.len();
        for (wrap_idx, range) in ranges.into_iter().enumerate() {
            let (mut wrap_core_width, wrap_trailing_ws) =
                linebreak::soft_wrap_tail(&cells[range.clone()], wrap_idx + 1 < total_wraps);
            let chunk = cells[range].concat();
            let mut spans = Vec::with_capacity(3);
            spans.push(Span::styled("│ ", theme::faint()));
            let content_left = if is_first_line && !prefix.is_empty() {
                spans.push(Span::styled(prefix.to_string(), prefix_style));
                wrap_core_width =
                    wrap_core_width.saturating_add(u16::try_from(prefix_w).unwrap_or(0));
                2
            } else if !indent.is_empty() {
                spans.push(Span::raw(indent.clone()));
                u16::try_from(2 + prefix_w).unwrap_or(u16::MAX)
            } else {
                2
            };
            spans.push(Span::styled(chunk, text_style));
            out.push(RenderRow {
                entry_id,
                spans,
                links: Vec::new(),
                buttons: Vec::new(),
                action: RowAction::None,
                copy_meta: RowCopyMeta::wrapped(
                    content_left,
                    wrap_idx > 0,
                    wrap_core_width,
                    wrap_trailing_ws,
                ),
            });
            is_first_line = false;
        }
    }
}
