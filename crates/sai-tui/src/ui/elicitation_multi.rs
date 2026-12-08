//! 【代理提问】【独立多选表单渲染】专责 `ElicitationFieldKind::MultiSelect` 的视觉与交互呈现：
//! 1. 使用几何复选框 `▣` / `□` 与清晰序号 `1.`（禁用 `[x]` / `[ ]` 字符画），与单选的圆形 `◉` / `○` 明确区分；
//! 2. 通过独立焦点槽位 `▸ ` 区分键盘焦点行与已勾选状态，避免高亮背景淹没勾选标记；
//! 3. 底部附带多选专属实时已选摘要与上下限约束提示，方便确认后再提交。

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::acp::{ElicitationField, ElicitationFieldKind, ElicitationOption};
use crate::app::ElicitationState;
use crate::i18n::{UiLang, is_en, t};
use crate::linebreak;
use crate::sanitize;
use crate::theme;

use super::elicitation_layout::{OptionSpan, push_prefixed_wrapped, push_wrapped_write_in};

/// 多选主体渲染后回传的焦点与光标定位信息。
pub(super) struct MultiSelectFocus {
    pub focus_start: usize,
    pub focus_end: usize,
    pub cursor_pos: Option<(u16, usize)>,
    pub cursor_is_first_opt: bool,
}

/// 生成多选题抽屉顶栏的题型与实时已选计数徽标文案（如 `多选 · 已选 2/5`）。
///
/// 参数:
/// - `field`: 当前提问字段定义
/// - `ans`: 当前字段交互状态
/// - `lang`: 当前界面语言
///
/// 返回:
/// - 顶栏拼接用的多选状态短文案
pub(super) fn multi_select_title_tag(
    state: &ElicitationState,
    active: usize,
    lang: UiLang,
) -> String {
    let Some(field) = state.req.fields.get(active) else {
        return String::new();
    };
    let Some(ans) = state.answers.get(active) else {
        return String::new();
    };
    let ElicitationFieldKind::MultiSelect {
        options,
        max_items,
        ..
    } = &field.kind
    else {
        return String::new();
    };
    let count = count_selected_items(field, &ans.checked, &ans.text, options);
    let denom = max_items.unwrap_or(options.len()).max(count);
    if is_en(lang) {
        if denom > 0 {
            format!("Multi · {count}/{denom} selected")
        } else {
            format!("Multi · {count} selected")
        }
    } else if denom > 0 {
        format!("多选 · 已选 {count}/{denom}")
    } else {
        format!("多选 · 已选 {count} 项")
    }
}

/// 将多选题的约束提示、几何复选框选项列表、可选自定义输入与实时已选摘要栏追加至内容行序列。
///
/// 参数:
/// - `lines`: 目标渲染行缓冲
/// - `options_out`: 选项屏幕命中区间收集器
/// - `state`: 当前提问表单状态
/// - `active`: 当前激活题索引
/// - `max_w`: 内容区可用列宽
/// - `lang`: 当前界面语言
///
/// 返回:
/// - 焦点行范围与编辑光标定位信息
pub(super) fn append_multi_select_body(
    lines: &mut Vec<Line<'static>>,
    options_out: &mut Vec<OptionSpan>,
    state: &ElicitationState,
    active: usize,
    max_w: usize,
    lang: UiLang,
) -> MultiSelectFocus {
    let Some(field) = state.req.fields.get(active) else {
        return MultiSelectFocus {
            focus_start: 0,
            focus_end: 1,
            cursor_pos: None,
            cursor_is_first_opt: true,
        };
    };
    let Some(ans) = state.answers.get(active) else {
        return MultiSelectFocus {
            focus_start: 0,
            focus_end: 1,
            cursor_pos: None,
            cursor_is_first_opt: true,
        };
    };
    let ElicitationFieldKind::MultiSelect {
        options,
        min_items,
        max_items,
    } = &field.kind
    else {
        return MultiSelectFocus {
            focus_start: 0,
            focus_end: 1,
            cursor_pos: None,
            cursor_is_first_opt: true,
        };
    };

    let mut focus_start = 0usize;
    let mut focus_end = 1usize;
    let mut cursor_pos = None;
    let mut cursor_is_first_opt = !ans.editing_text && ans.cursor_opt == 0;

    // 1. 存在上下限约束时在选项前展示紧凑约束提示行，明确多选规则
    if let Some(hint) = build_constraint_hint(field.required, *min_items, *max_items, lang) {
        push_prefixed_wrapped(lines, "  ", theme::faint(), &hint, theme::dim(), max_w);
    }

    // 2. 逐项渲染几何复选框（▣ 已选 / □ 未选）+ 无括号清晰序号 + 完整折行说明
    for (idx, opt) in options.iter().enumerate() {
        let is_cur = !ans.editing_text && ans.cursor_opt == idx;
        let is_on = ans.checked.get(idx).copied().unwrap_or(false);
        let span = push_checkbox_option(lines, idx, opt, is_cur, is_on, max_w);
        if is_cur {
            focus_start = span.line_start;
            focus_end = span.line_end;
        }
        options_out.push(span);
    }

    // 3. 若支持自定义补充，按对齐槽位渲染自由输入行
    if field.other_key.is_some() {
        let is_cur = ans.editing_text || ans.cursor_opt == options.len();
        let (span, cpos) = push_wrapped_write_in(
            lines,
            &ans.text,
            is_cur,
            ans.editing_text,
            max_w,
            options.len(),
            lang,
        );
        if is_cur {
            focus_start = span.line_start;
            focus_end = span.line_end;
            cursor_is_first_opt = options.is_empty();
        }
        if cpos.is_some() {
            cursor_pos = cpos;
        }
        options_out.push(span);
    }

    // 4. 追加多选专属实时已选摘要栏，直观反映当前勾选集合与是否满足约束
    push_selection_summary(
        lines,
        field,
        &ans.checked,
        &ans.text,
        options,
        *min_items,
        *max_items,
        max_w,
        lang,
    );

    MultiSelectFocus {
        focus_start,
        focus_end,
        cursor_pos,
        cursor_is_first_opt,
    }
}

/// 统计当前多选题已勾选条目数量（包含未勾选 `other` 时的非空自定义补充）。
///
/// 参数:
/// - `field`: 当前字段定义
/// - `checked`: 各候选项勾选标记切片
/// - `custom_text`: 自定义补充输入文本
/// - `options`: 候选项切片
///
/// 返回:
/// - 有效已选条目数
fn count_selected_items(
    field: &ElicitationField,
    checked: &[bool],
    custom_text: &str,
    options: &[ElicitationOption],
) -> usize {
    let mut count = options
        .iter()
        .zip(checked.iter())
        .filter(|&(_, &on)| on)
        .count();
    let custom = custom_text.trim();
    if field.other_key.is_some() && !custom.is_empty() {
        let other_already_checked = options
            .iter()
            .zip(checked.iter())
            .any(|(opt, &on)| on && opt.value.eq_ignore_ascii_case("other"));
        if !other_already_checked {
            count += 1;
        }
    }
    count
}

/// 收集当前多选题的人类可读已选标签列表，用于底部摘要栏展示。
///
/// 参数:
/// - `field`: 当前字段定义
/// - `checked`: 各候选项勾选标记切片
/// - `custom_text`: 自定义补充输入文本
/// - `options`: 候选项切片
/// - `lang`: 当前界面语言
///
/// 返回:
/// - 已选项展示文案列表
fn collect_selected_labels(
    field: &ElicitationField,
    checked: &[bool],
    custom_text: &str,
    options: &[ElicitationOption],
    lang: UiLang,
) -> Vec<String> {
    let custom = custom_text.trim();
    let mut labels: Vec<String> = options
        .iter()
        .zip(checked.iter())
        .filter(|&(_, &on)| on)
        .map(|(opt, _)| {
            if opt.value.eq_ignore_ascii_case("other") && !custom.is_empty() {
                format!("{}{custom}", t(lang, "自定义: ", "Custom: "))
            } else {
                sanitize::sanitize_inline(&opt.label)
            }
        })
        .collect();
    if field.other_key.is_some() && !custom.is_empty() {
        let tag = format!("{}{custom}", t(lang, "自定义: ", "Custom: "));
        if !labels.iter().any(|l| l == &tag) {
            labels.push(tag);
        }
    }
    labels
}

/// 根据 `min_items` / `max_items` 生成紧凑的多选约束说明（无额外上下限时返回 `None`）。
///
/// 参数:
/// - `required`: 字段是否必填
/// - `min_items`: 最少选择项数
/// - `max_items`: 最多选择项数
/// - `lang`: 当前界面语言
///
/// 返回:
/// - 可选约束提示文案
fn build_constraint_hint(
    required: bool,
    min_items: Option<usize>,
    max_items: Option<usize>,
    lang: UiLang,
) -> Option<String> {
    let min_eff = min_items.or_else(|| required.then_some(1));
    match (min_eff, max_items, is_en(lang)) {
        (Some(lo), Some(hi), false) if lo == hi => Some(format!("需选择 {lo} 项")),
        (Some(lo), Some(hi), true) if lo == hi => Some(format!("Select exactly {lo}")),
        (Some(lo), Some(hi), false) => Some(format!("可多选 {lo}–{hi} 项")),
        (Some(lo), Some(hi), true) => Some(format!("Select {lo}–{hi} items")),
        (Some(lo), None, false) if lo > 1 => Some(format!("至少勾选 {lo} 项")),
        (Some(lo), None, true) if lo > 1 => Some(format!("Select at least {lo}")),
        (None, Some(hi), false) => Some(format!("最多勾选 {hi} 项")),
        (None, Some(hi), true) => Some(format!("Select up to {hi}")),
        _ => None,
    }
}

/// 渲染单条多选几何复选框选项（`▣` 已勾选 / `□` 未勾选 + 清晰序号 + 完整折行说明）。
///
/// 参数:
/// - `lines`: 目标渲染行缓冲
/// - `idx`: 选项序号（0-based）
/// - `opt`: 选项文案与说明
/// - `is_cur`: 当前键盘/鼠标焦点是否停留在此项
/// - `is_on`: 该项是否已被勾选
/// - `max_w`: 内容区可用列宽
///
/// 返回:
/// - 该选项在内容区占据的视觉行区间
fn push_checkbox_option(
    lines: &mut Vec<Line<'static>>,
    idx: usize,
    opt: &ElicitationOption,
    is_cur: bool,
    is_on: bool,
    max_w: usize,
) -> OptionSpan {
    let line_start = lines.len();
    let clean_label = sanitize::sanitize_multiline(opt.label.trim(), 4);
    let clean_desc = sanitize::sanitize_multiline(opt.description.trim(), 4);

    let gutter = if is_cur { "▸ " } else { "  " };
    let glyph = if is_on { "▣ " } else { "□ " };
    let num = format!("{}. ", idx + 1);
    let prefix = format!("{gutter}{glyph}{num}");
    let prefix_w = prefix.width();
    let body_w = max_w.saturating_sub(prefix_w).max(4);
    let indent = " ".repeat(prefix_w);

    let single_line_ok = !clean_label.contains('\n')
        && !clean_desc.contains('\n')
        && prefix_w
            + clean_label.width()
            + if clean_desc.is_empty() {
                0
            } else {
                3 + clean_desc.width()
            }
            <= max_w;

    if single_line_ok {
        if is_cur {
            let full = if clean_desc.is_empty() {
                format!("{prefix}{clean_label}")
            } else {
                format!("{prefix}{clean_label} — {clean_desc}")
            };
            let pad = max_w.saturating_sub(full.width());
            lines.push(Line::styled(
                format!("{full}{}", " ".repeat(pad)),
                theme::picked_bar(),
            ));
        } else {
            let mut spans = build_unfocused_checkbox_spans(gutter, glyph, &num, &clean_label, is_on);
            if !clean_desc.is_empty() {
                spans.push(Span::styled(format!(" — {clean_desc}"), theme::dim()));
            }
            lines.push(Line::from(spans));
        }
        return OptionSpan {
            line_start,
            line_end: lines.len(),
            opt_idx: idx,
            is_other: false,
        };
    }

    // 多行折行：首行带复选框与序号，续行及说明按前缀列宽悬挂对齐
    let label_style = if is_cur {
        theme::picked_bar()
    } else if is_on {
        theme::good()
    } else {
        theme::text()
    };
    let desc_style = if is_cur {
        theme::picked_bar()
    } else {
        theme::dim()
    };

    let mut first = true;
    for raw in clean_label.split('\n') {
        let cells: Vec<&str> = raw.graphemes(true).collect();
        for range in linebreak::lines(&cells, body_w) {
            let chunk = cells[range].concat();
            if is_cur {
                let lead = if first { prefix.as_str() } else { indent.as_str() };
                let text_line = format!("{lead}{chunk}");
                let pad = max_w.saturating_sub(text_line.width());
                lines.push(Line::styled(
                    format!("{text_line}{}", " ".repeat(pad)),
                    label_style,
                ));
            } else if first {
                let spans = build_unfocused_checkbox_spans(gutter, glyph, &num, &chunk, is_on);
                lines.push(Line::from(spans));
            } else {
                lines.push(Line::styled(format!("{indent}{chunk}"), label_style));
            }
            first = false;
        }
    }
    if !clean_desc.is_empty() {
        for raw in clean_desc.split('\n') {
            let cells: Vec<&str> = raw.graphemes(true).collect();
            for range in linebreak::lines(&cells, body_w) {
                let text_line = format!("{indent}{}", cells[range].concat());
                if is_cur {
                    let pad = max_w.saturating_sub(text_line.width());
                    lines.push(Line::styled(
                        format!("{text_line}{}", " ".repeat(pad)),
                        desc_style,
                    ));
                } else {
                    lines.push(Line::styled(text_line, desc_style));
                }
            }
        }
    }

    OptionSpan {
        line_start,
        line_end: lines.len(),
        opt_idx: idx,
        is_other: false,
    }
}

/// 组装未聚焦多选行的分色文本片段（勾选符醒目绿色粗体、序号淡化、标签清晰可读）。
fn build_unfocused_checkbox_spans(
    gutter: &'static str,
    glyph: &'static str,
    num: &str,
    text: &str,
    is_on: bool,
) -> Vec<Span<'static>> {
    let (glyph_st, num_st, text_st) = if is_on {
        (
            theme::good().add_modifier(Modifier::BOLD),
            theme::dim(),
            theme::good(),
        )
    } else {
        (theme::faint(), theme::faint(), theme::text())
    };
    vec![
        Span::raw(gutter),
        Span::styled(glyph, glyph_st),
        Span::styled(num.to_string(), num_st),
        Span::styled(text.to_string(), text_st),
    ]
}

/// 在多选列表末尾追加实时已选摘要栏，帮助用户在提交前核对多选集合与上下限状态。
#[allow(clippy::too_many_arguments)]
fn push_selection_summary(
    lines: &mut Vec<Line<'static>>,
    field: &ElicitationField,
    checked: &[bool],
    custom_text: &str,
    options: &[ElicitationOption],
    min_items: Option<usize>,
    max_items: Option<usize>,
    max_w: usize,
    lang: UiLang,
) {
    let picked = collect_selected_labels(field, checked, custom_text, options, lang);
    let min_req = min_items.unwrap_or(usize::from(field.required));
    let over_max = max_items.is_some_and(|hi| picked.len() > hi);

    if picked.is_empty() {
        let empty_msg = if min_req > 0 {
            if is_en(lang) {
                format!("None selected · Space/Click to toggle (min {min_req})")
            } else {
                format!("未勾选 · Space/点击勾选（至少选 {min_req} 项）")
            }
        } else {
            t(
                lang,
                "未勾选 · 可选（Space/点击勾选，Enter 继续）",
                "None selected · Optional (Space/Click to toggle, Enter to continue)",
            )
            .to_string()
        };
        push_prefixed_wrapped(lines, "  ", theme::faint(), &empty_msg, theme::faint(), max_w);
        return;
    }

    let prefix = if is_en(lang) {
        format!("  Selected ({}): ", picked.len())
    } else {
        format!("  已选 ({}): ", picked.len())
    };
    let mut body = picked.join(" · ");
    if over_max && let Some(hi) = max_items {
        let warn = if is_en(lang) {
            format!(" (max {hi})")
        } else {
            format!("（超出上限：最多 {hi} 项）")
        };
        body.push_str(&warn);
    } else if picked.len() < min_req {
        let rem = min_req.saturating_sub(picked.len());
        let need = if is_en(lang) {
            format!(" (need {rem} more)")
        } else {
            format!("（还需选 {rem} 项）")
        };
        body.push_str(&need);
    }

    let prefix_style: Style = if over_max {
        theme::warn().add_modifier(Modifier::BOLD)
    } else {
        theme::good().add_modifier(Modifier::BOLD)
    };
    let body_style: Style = if over_max {
        theme::warn()
    } else {
        theme::dim()
    };
    push_prefixed_wrapped(lines, &prefix, prefix_style, &body, body_style, max_w);
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    use crate::acp::{
        AcpEvent, ElicitationField, ElicitationFieldKind, ElicitationOption, ElicitationRequest,
    };
    use crate::app::App;
    use crate::i18n::UiLang;
    use crate::theme::{self, ThemePreset};

    fn buffer_text(term: &Terminal<TestBackend>) -> String {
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
    fn multi_select_uses_geometric_checkboxes_and_separates_from_single_select() {
        theme::init(ThemePreset::MiyuLavender, true);
        let mut app = App::new(None, "/tmp/sai-multi".into(), None, true, false);
        app.connecting = false;
        app.busy = true;

        app.handle_acp_event(AcpEvent::ElicitationRequested(ElicitationRequest {
            rpc_id: serde_json::json!(88),
            session_id: "sess-multi".into(),
            elicitation_id: "el-multi".into(),
            mode: "form".into(),
            message: "测试单选与多选分离样式".into(),
            url: None,
            fields: vec![
                ElicitationField {
                    key: "q0".into(),
                    title: "单选测试题".into(),
                    description: String::new(),
                    required: true,
                    kind: ElicitationFieldKind::SingleSelect(vec![
                        ElicitationOption {
                            value: "py".into(),
                            label: "Python".into(),
                            description: String::new(),
                        },
                        ElicitationOption {
                            value: "go".into(),
                            label: "Go".into(),
                            description: String::new(),
                        },
                    ]),
                    other_key: None,
                    other_title: String::new(),
                },
                ElicitationField {
                    key: "q1".into(),
                    title: "多选编程语言".into(),
                    description: String::new(),
                    required: true,
                    kind: ElicitationFieldKind::MultiSelect {
                        options: vec![
                            ElicitationOption {
                                value: "py".into(),
                                label: "Python".into(),
                                description: String::new(),
                            },
                            ElicitationOption {
                                value: "go".into(),
                                label: "Go".into(),
                                description: String::new(),
                            },
                            ElicitationOption {
                                value: "rs".into(),
                                label: "Rust".into(),
                                description: String::new(),
                            },
                        ],
                        min_items: Some(1),
                        max_items: None,
                    },
                    other_key: Some("q1_other".into()),
                    other_title: "自定义".into(),
                },
            ],
        }));

        let mut term = Terminal::new(TestBackend::new(110, 32)).unwrap();

        // 1. 单选题使用圆形单选标（○）与「单选」顶栏徽标，不含复选框与字符画括号
        term.draw(|f| app.render(f)).unwrap();
        let single_zh = buffer_text(&term);
        assert!(single_zh.contains("单选"), "single select title missing:\n{single_zh}");
        assert!(single_zh.contains("○ 1. Python"), "single select radio glyph missing:\n{single_zh}");
        assert!(
            !single_zh.contains("[x]")
                && !single_zh.contains("[ ]")
                && !single_zh.contains("[1]")
                && !single_zh.contains('□')
                && !single_zh.contains('▣'),
            "single select must not contain ASCII brackets or checkboxes:\n{single_zh}"
        );

        // 2. 切换至第 2 题多选并勾选 Python 与 Go，验证几何复选框 ▣/□、顶栏计数与实时摘要
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));

        term.draw(|f| app.render(f)).unwrap();
        let multi_zh = buffer_text(&term);
        assert!(
            multi_zh.contains("多选 · 已选 2/3"),
            "multi select header badge missing:\n{multi_zh}"
        );
        assert!(
            multi_zh.contains("▣ 1. Python")
                && multi_zh.contains("▣ 2. Go")
                && multi_zh.contains("▸ □ 3. Rust"),
            "multi select must render geometric checkboxes and focus marker:\n{multi_zh}"
        );
        assert!(
            multi_zh.contains("已选 (2): Python · Go"),
            "multi select must show live selection summary:\n{multi_zh}"
        );
        assert!(
            !multi_zh.contains("[x]")
                && !multi_zh.contains("[ ]")
                && !multi_zh.contains("[1]")
                && !multi_zh.contains('○')
                && !multi_zh.contains('◉'),
            "multi select must not contain ASCII art brackets or radio circles:\n{multi_zh}"
        );

        // 3. 切换英文语言后，多选顶栏、摘要栏与提示均无中文泄漏
        app.tool_labels = UiLang::Semantic;
        term.draw(|f| app.render(f)).unwrap();
        let multi_en = buffer_text(&term);
        assert!(
            multi_en.contains("Multi · 2/3 selected")
                && multi_en.contains("Selected (2): Python · Go"),
            "English multi select view missing localized chrome:\n{multi_en}"
        );
    }
}
