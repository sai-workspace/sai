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
        || matches!(status.trim().to_ascii_lowercase().as_str(), "cancelled" | "canceled");
    let is_error = matches!(status.trim().to_ascii_lowercase().as_str(), "failed" | "error");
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
    let summary_detail = build_header_summary(record.as_deref(), title, tool_labels);
    let has_detail = record.is_some();
    let fold_mark = if !has_detail {
        ""
    } else if expanded {
        " ▾"
    } else {
        " ▸"
    };

    // 1. 卡片标题行（支持点击手动收起/展开，默认保持展开）
    let mut header_spans = vec![
        Span::styled(format!("{icon} "), icon_style),
        Span::styled(verb.to_string(), verb_style),
    ];
    if !summary_detail.is_empty() {
        let used = 2 + verb.width() + 3 + fold_mark.width();
        let rest_room = usize::from(width).saturating_sub(used).max(6);
        header_spans.push(Span::styled(" · ", theme::faint()));
        header_spans.push(Span::styled(
            linebreak::clip(&summary_detail, rest_room as u16),
            theme::dim(),
        ));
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

    // 2. 顶层背景说明与可选 URL（如独立说明文案或 URL 确认请求）
    let top_msg = rec.message.trim();
    let dup_first = rec
        .items
        .first()
        .is_some_and(|it| it.question.trim() == top_msg);
    if !top_msg.is_empty() && !dup_first {
        push_rail_wrapped(entry_id, "", theme::faint(), top_msg, theme::dim(), inner_w, out);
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
                copy_meta: RowCopyMeta {
                    content_left: 2,
                    decorative: false,
                    join_previous: false,
                },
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
                copy_meta: RowCopyMeta {
                    content_left: 2,
                    decorative: true,
                    join_previous: false,
                },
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
        let a_prefix = format!("{a_base}{}", " ".repeat(label_w.saturating_sub(a_base.width()).max(1)));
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

        if !item.description.trim().is_empty() {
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
                let opt_prefix = format!("{sub_indent}[{}] ", opt_i + 1);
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
                if is_en { "Waiting for confirmation…" } else { "等待确认…" },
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
                copy_meta: RowCopyMeta {
                    content_left: 2,
                    decorative: true,
                    join_previous: false,
                },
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
                push_rail_wrapped(entry_id, a_prefix, good_bold, text, theme::text(), inner_w, out);
            } else {
                let joined = localized.join(" · ");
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
            push_rail_wrapped(entry_id, a_prefix, good_bold, text, theme::text(), inner_w, out);
        }
        QuestionAnswer::Boolean(val) => {
            let label = match (val, is_en) {
                (true, true) => "Yes",
                (false, true) => "No",
                (true, false) => "是 (Yes)",
                (false, false) => "否 (No)",
            };
            push_rail_wrapped(entry_id, a_prefix, good_bold, label, theme::text(), inner_w, out);
        }
        QuestionAnswer::Cancelled => {
            let label = if is_en { "Cancelled" } else { "已取消" };
            push_rail_wrapped(entry_id, a_prefix, theme::warn(), label, theme::warn(), inner_w, out);
        }
        QuestionAnswer::Pending => {
            let label = if is_en {
                "Waiting for answer…"
            } else {
                "等待回答…"
            };
            push_rail_wrapped(entry_id, a_prefix, theme::dim(), label, theme::dim(), inner_w, out);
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

fn build_header_summary(
    record: Option<&QuestionRecord>,
    fallback_title: &str,
    tool_labels: ToolLabelStyle,
) -> String {
    if let Some(rec) = record {
        let count = rec.items.len();
        if count > 1 {
            let first = sanitize::sanitize_inline(&rec.items[0].question);
            return match tool_labels {
                ToolLabelStyle::Zh => format!("{count} 个问题 · {first}"),
                ToolLabelStyle::Semantic => format!("{count} questions · {first}"),
            };
        }
        if count == 1 {
            return sanitize::sanitize_inline(&rec.items[0].question);
        }
        if !rec.message.trim().is_empty() {
            return sanitize::sanitize_inline(&rec.message);
        }
    }
    let clean = sanitize::sanitize_inline(fallback_title);
    if matches!(
        clean.trim().to_ascii_lowercase().as_str(),
        "" | "ask_question" | "askuserquestion" | "ask_user_question" | "ask user question"
    ) {
        String::new()
    } else {
        clean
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
        for (wrap_idx, range) in linebreak::lines(&cells, body_w).into_iter().enumerate() {
            let chunk = cells[range].concat();
            let mut spans = Vec::with_capacity(3);
            spans.push(Span::styled("│ ", theme::faint()));
            if is_first_line && !prefix.is_empty() {
                spans.push(Span::styled(prefix.to_string(), prefix_style));
            } else if !indent.is_empty() {
                spans.push(Span::raw(indent.clone()));
            }
            spans.push(Span::styled(chunk, text_style));
            out.push(RenderRow {
                entry_id,
                spans,
                links: Vec::new(),
                buttons: Vec::new(),
                action: RowAction::None,
                copy_meta: RowCopyMeta {
                    content_left: 2,
                    decorative: false,
                    join_previous: wrap_idx > 0,
                },
            });
            is_first_line = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;
    use unicode_width::UnicodeWidthStr;

    use crate::acp::{
        AcpEvent, ElicitationField, ElicitationFieldKind, ElicitationOption, ElicitationRequest,
        SessionUpdate,
    };
    use crate::app::App;
    use crate::theme::{self, ThemePreset};

    fn screen_text(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        let area = buf.area;
        let mut out = String::new();
        for y in 0..area.height {
            let mut x = 0;
            while x < area.width {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                x += u16::try_from(sym.width()).unwrap_or(1).max(1);
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn answering_elicitation_renders_expanded_qa_details_in_transcript_without_truncation() {
        theme::init(ThemePreset::MiyuLavender, true);
        let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, false);
        app.connecting = false;
        app.busy = true;
        app.transcript.session_id = Some("sess-qa".into());
        app.transcript.push_user("帮我规划发布方案".into(), Vec::new());

        // 1. 收到 ask_question 工具调用与 elicitation/create 请求
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-qa".into(),
            update: SessionUpdate::ToolCall {
                call_id: "ask_qa_1".into(),
                name: "ask_question".into(),
                title: "Ask User Question".into(),
                kind: "other".into(),
                status: "in_progress".into(),
                raw_input: None,
                output: None,
                diffs: Vec::new(),
                images: Vec::new(),
            },
        });
        app.handle_acp_event(AcpEvent::ElicitationRequested(ElicitationRequest {
            rpc_id: json!(17),
            session_id: "sess-qa".into(),
            elicitation_id: "el-qa".into(),
            mode: "form".into(),
            message: "The agent has 2 questions.".into(),
            url: None,
            fields: vec![
                ElicitationField {
                    key: "q0".into(),
                    title: "请选择目标发布环境？".into(),
                    description: "用于确定灰度比例与回滚策略".into(),
                    required: true,
                    kind: ElicitationFieldKind::SingleSelect(vec![
                        ElicitationOption {
                            value: "prod".into(),
                            label: "生产环境".into(),
                            description: String::new(),
                        },
                        ElicitationOption {
                            value: "Other".into(),
                            label: "Other".into(),
                            description: String::new(),
                        },
                    ]),
                    other_key: Some("q0_other".into()),
                    other_title: "自定义".into(),
                },
                ElicitationField {
                    key: "q1".into(),
                    title: "需要附带哪些自动化检查？".into(),
                    description: String::new(),
                    required: true,
                    kind: ElicitationFieldKind::MultiSelect {
                        options: vec![
                            ElicitationOption {
                                value: "unit".into(),
                                label: "单元测试".into(),
                                description: String::new(),
                            },
                            ElicitationOption {
                                value: "lint".into(),
                                label: "静态检查".into(),
                                description: String::new(),
                            },
                        ],
                        min_items: Some(1),
                        max_items: None,
                    },
                    other_key: None,
                    other_title: String::new(),
                },
            ],
        }));

        // 2. 第 1 题选自定义并输入灰度说明，第 2 题勾选两项并回车提交
        app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
        for ch in "预发灰度5%".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.elicitation.is_none());

        // 3. 模拟服务端稍后回传极简 ToolCallUpdate，不应覆盖已归档的完整问答细则
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-qa".into(),
            update: SessionUpdate::ToolCallUpdate {
                call_id: "ask_qa_1".into(),
                name: None,
                title: None,
                kind: None,
                status: Some("completed".into()),
                raw_input: None,
                output: Some("ok".into()),
                diffs: Vec::new(),
                images: Vec::new(),
            },
        });

        let mut term = Terminal::new(TestBackend::new(100, 32)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let text = screen_text(&term);
        for expected in [
            "提问",
            "2 个问题",
            "问1 请选择目标发布环境？",
            "用于确定灰度比例与回滚策略",
            "自定义: 预发灰度5%",
            "问2 需要附带哪些自动化检查？",
            "单元测试",
            "静态检查",
        ] {
            assert!(
                text.contains(expected),
                "post-answer transcript card must render expanded Q&A detail {expected:?}:\n{text}"
            );
        }

        // 4. 点击提问卡片标题行支持手动收起与再展开
        let header_y = app
            .last_hits
            .body_rows
            .iter()
            .find(|(_, _, toggleable, _)| *toggleable)
            .map(|(y, _, _, _)| *y)
            .expect("question card header should be toggleable");
        let click_x = app.last_hits.body.x + 2;
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            app.handle_mouse(MouseEvent {
                kind,
                column: click_x,
                row: header_y,
                modifiers: KeyModifiers::NONE,
            });
        }
        term.draw(|f| app.render(f)).unwrap();
        let collapsed = screen_text(&term);
        assert!(
            !collapsed.contains("预发灰度5%"),
            "clicking header should collapse Q&A details:\n{collapsed}"
        );
    }

    #[test]
    fn resumed_ask_question_tool_renders_full_questions_and_long_answers_without_folding() {
        theme::init(ThemePreset::MiyuLavender, true);
        let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, false);
        app.connecting = false;
        app.auto_follow = false;
        app.transcript.session_id = Some("sess-resume-qa".into());
        app.transcript.push_user("继续历史会话".into(), Vec::new());

        // 构造 12 道问答（超过普通工具 24 行截断上限），模拟会话恢复时仅收到 ToolCall
        let questions: Vec<_> = (0..12)
            .map(|i| {
                json!({
                    "question": format!("历史确认问题第 {:02} 题", i + 1),
                    "options": ["选项A", "选项B"]
                })
            })
            .collect();
        let mut ans_map = serde_json::Map::new();
        for i in 0..12 {
            ans_map.insert(format!("q{i}"), json!(format!("历史回答内容_{:02}", i + 1)));
        }
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-resume-qa".into(),
            update: SessionUpdate::ToolCall {
                call_id: "ask_hist_1".into(),
                name: "ask_question".into(),
                title: "Ask User Question".into(),
                kind: "question".into(),
                status: "completed".into(),
                raw_input: Some(json!({ "questions": questions })),
                output: Some(serde_json::Value::Object(ans_map).to_string()),
                diffs: Vec::new(),
                images: Vec::new(),
            },
        });

        let mut term = Terminal::new(TestBackend::new(100, 64)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let text = screen_text(&term);
        assert!(
            text.contains("历史确认问题第 01 题")
                && text.contains("历史回答内容_01")
                && text.contains("历史确认问题第 12 题")
                && text.contains("历史回答内容_12"),
            "resumed ask_question card must expand all 12 Q&A pairs without 24-line folding:\n{text}"
        );
        assert!(
            !text.contains("剩余"),
            "question details must never be auto-folded:\n{text}"
        );
    }
}
