//! 【代理提问】【零截断折行布局】将提问标题、说明、单选/多选项（含选项说明）与自由输入按列宽完整折行，
//! 避免单行裁切丢失信息，并输出精确的选项行范围与视口滚动计算。

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::acp::ElicitationFieldKind;
use crate::app::ElicitationState;
use crate::linebreak;
use crate::sanitize;
use crate::theme;
use crate::transcript::is_generic_elicitation_message;

/// 单个可点击选项在折行内容区中所占的视觉行区间 `[line_start, line_end)`。
#[derive(Debug, Clone, Copy)]
pub(super) struct OptionSpan {
    pub line_start: usize,
    pub line_end: usize,
    pub opt_idx: usize,
    pub is_other: bool,
}

/// 提问抽屉主体折行渲染结果。
pub(super) struct BuiltElicitationBody {
    pub lines: Vec<Line<'static>>,
    pub options: Vec<OptionSpan>,
    pub url_line_range: Option<(usize, usize)>,
    pub focus_start: usize,
    pub focus_end: usize,
    /// 当前编辑态光标在主体内容区内的相对位置 `(相对列, 内容行索引)`
    pub cursor_pos: Option<(u16, usize)>,
    pub cursor_is_first_opt: bool,
}

/// 按指定内容宽度构建提问抽屉完整折行主体（问题、说明、全部候选项与输入区均不做单行截断）。
///
/// 参数:
/// - `state`: 当前活跃的提问状态
/// - `inner_w`: 内容区可用列宽
///
/// 返回:
/// - 包含全部折行文本、选项行区间与焦点区间的 `BuiltElicitationBody`
pub(super) fn build_body(
    state: &ElicitationState,
    inner_w: u16,
    lang: crate::i18n::UiLang,
) -> BuiltElicitationBody {
    let width = inner_w.max(6);
    let max_w = usize::from(width);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut options: Vec<OptionSpan> = Vec::new();
    let mut url_line_range = None;
    let mut focus_start = 0usize;
    let mut focus_end = 1usize;
    let mut cursor_pos = None;
    let mut cursor_is_first_opt;

    // 1. URL 确认模式或无字段表单：完整折行展示说明文案与可点击链接
    let field_count = state.req.fields.len();
    if state.req.mode == "url" || field_count == 0 {
        push_wrapped_paragraphs(&mut lines, &state.req.message, max_w, theme::text());
        if let Some(url) = &state.req.url {
            lines.push(Line::default());
            let start = lines.len();
            push_wrapped_paragraphs(&mut lines, url, max_w, theme::md_url());
            url_line_range = Some((start, lines.len()));
        }
        return BuiltElicitationBody {
            lines,
            options,
            url_line_range,
            focus_start: 0,
            focus_end: 1,
            cursor_pos: None,
            cursor_is_first_opt: true,
        };
    }

    let active = state.active_field.min(field_count - 1);
    let field = &state.req.fields[active];
    let ans = &state.answers[active];

    // 2. 若请求附带非泛化顶层背景说明且不同于当前题干，完整折行展示在题干上方
    let top_msg = state.req.message.trim();
    if !is_generic_elicitation_message(top_msg) && top_msg != field.title.trim() {
        push_wrapped_paragraphs(&mut lines, top_msg, max_w, theme::dim());
    }

    // 3. 问题标题与补充描述：完整软折行，保留段落换行与必填星标对齐
    let req_mark = if field.required { "* " } else { "" };
    push_prefixed_wrapped(
        &mut lines,
        req_mark,
        theme::warn(),
        &field.title,
        theme::accent_bold(),
        max_w,
    );
    if !field.description.is_empty() {
        push_wrapped_paragraphs(&mut lines, &field.description, max_w, theme::dim());
    }

    // 4. 选项与自由输入区：每个选项（含说明）完整折行，并记录多行命中热区
    match &field.kind {
        ElicitationFieldKind::SingleSelect(opts) => {
            cursor_is_first_opt = !ans.editing_text && ans.cursor_opt == 0;
            for (idx, opt) in opts.iter().enumerate() {
                let is_cur = !ans.editing_text && ans.cursor_opt == idx;
                let is_picked = ans.selected_idx == Some(idx);
                let mark = if is_picked { "●" } else { "○" };
                let prefix = format!(" {mark} [{}] ", idx + 1);
                let span = push_wrapped_option(
                    &mut lines,
                    &prefix,
                    &opt.label,
                    &opt.description,
                    is_cur,
                    is_picked,
                    max_w,
                    idx,
                );
                if is_cur {
                    focus_start = span.line_start;
                    focus_end = span.line_end;
                }
                options.push(span);
            }
            if field.other_key.is_some() {
                let is_cur = ans.editing_text || ans.cursor_opt == opts.len();
                let (span, cpos) = push_wrapped_write_in(
                    &mut lines,
                    &ans.text,
                    is_cur,
                    ans.editing_text,
                    max_w,
                    opts.len(),
                    lang,
                );
                if is_cur {
                    focus_start = span.line_start;
                    focus_end = span.line_end;
                    cursor_is_first_opt = opts.is_empty();
                }
                if cpos.is_some() {
                    cursor_pos = cpos;
                }
                options.push(span);
            }
        }
        ElicitationFieldKind::MultiSelect { options: opts, .. } => {
            cursor_is_first_opt = !ans.editing_text && ans.cursor_opt == 0;
            for (idx, opt) in opts.iter().enumerate() {
                let is_cur = !ans.editing_text && ans.cursor_opt == idx;
                let is_on = ans.checked.get(idx).copied().unwrap_or(false);
                let mark = if is_on { "[x]" } else { "[ ]" };
                let prefix = format!(" {mark} [{}] ", idx + 1);
                let span = push_wrapped_option(
                    &mut lines,
                    &prefix,
                    &opt.label,
                    &opt.description,
                    is_cur,
                    is_on,
                    max_w,
                    idx,
                );
                if is_cur {
                    focus_start = span.line_start;
                    focus_end = span.line_end;
                }
                options.push(span);
            }
            if field.other_key.is_some() {
                let is_cur = ans.editing_text || ans.cursor_opt == opts.len();
                let (span, cpos) = push_wrapped_write_in(
                    &mut lines,
                    &ans.text,
                    is_cur,
                    ans.editing_text,
                    max_w,
                    opts.len(),
                    lang,
                );
                if is_cur {
                    focus_start = span.line_start;
                    focus_end = span.line_end;
                    cursor_is_first_opt = opts.is_empty();
                }
                if cpos.is_some() {
                    cursor_pos = cpos;
                }
                options.push(span);
            }
        }
        ElicitationFieldKind::Boolean { .. } => {
            cursor_is_first_opt = ans.cursor_opt == 0;
            let labels = if crate::i18n::is_en(lang) {
                ["Yes", "No"]
            } else {
                ["是 (Yes)", "否 (No)"]
            };
            for (idx, label) in labels.iter().enumerate() {
                let is_cur = ans.cursor_opt == idx;
                let is_picked = (idx == 0) == ans.bool_val;
                let mark = if is_picked { "●" } else { "○" };
                let prefix = format!(" {mark} [{}] ", idx + 1);
                let span = push_wrapped_option(
                    &mut lines,
                    &prefix,
                    label,
                    "",
                    is_cur,
                    is_picked,
                    max_w,
                    idx,
                );
                if is_cur {
                    focus_start = span.line_start;
                    focus_end = span.line_end;
                }
                options.push(span);
            }
        }
        ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. } => {
            lines.push(Line::default());
            let start = lines.len();
            cursor_pos = push_wrapped_text_input(&mut lines, &ans.text, max_w);
            focus_start = start;
            focus_end = lines.len();
            cursor_is_first_opt = false;
        }
    }

    BuiltElicitationBody {
        lines,
        options,
        url_line_range,
        focus_start,
        focus_end,
        cursor_pos,
        cursor_is_first_opt,
    }
}

/// 根据总行数、可视高度、当前聚焦选项行范围与手动滚动状态，计算最终渲染偏移量与最大滚动量。
///
/// 参数:
/// - `total_lines`: 折行后的主体总视觉行数
/// - `body_h`: 抽屉主体可视行数
/// - `focus_start`: 聚焦选项起始行
/// - `focus_end`: 聚焦选项结束行（开区间）
/// - `cursor_is_first_opt`: 当前焦点是否停留在第 1 个选项上
/// - `manual_offset`: 用户手动滚动保存的偏移量
/// - `pinned_to_cursor`: 是否自动跟随当前焦点选项
///
/// 返回:
/// - `(实际渲染滚动偏移, 最大可滚动行数)`
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_scroll_offset(
    total_lines: usize,
    body_h: usize,
    focus_start: usize,
    focus_end: usize,
    cursor_is_first_opt: bool,
    manual_offset: usize,
    pinned_to_cursor: bool,
) -> (usize, usize) {
    if body_h == 0 || total_lines <= body_h {
        return (0, 0);
    }
    let max_off = total_lines.saturating_sub(body_h);
    if !pinned_to_cursor {
        return (manual_offset.min(max_off), max_off);
    }
    // 焦点位于首项且首项仍在首屏内时，始终保持从第 0 行展示，保证顶部完整题干与说明不被推走
    if cursor_is_first_opt && focus_end <= body_h {
        return (0, max_off);
    }
    let opt_h = focus_end.saturating_sub(focus_start).max(1);
    if opt_h >= body_h {
        return (focus_start.min(max_off), max_off);
    }
    if focus_end <= body_h {
        return (0, max_off);
    }
    let centered = focus_start.saturating_sub(body_h.saturating_sub(opt_h) / 2);
    (centered.min(max_off), max_off)
}

/// 将多段纯文本按 `max_w` 完整折行（保留原始换行符，不做截断）。
fn push_wrapped_paragraphs(
    lines: &mut Vec<Line<'static>>,
    text: &str,
    max_w: usize,
    style: Style,
) {
    let clean = sanitize::sanitize_multiline(text.trim(), 4);
    if clean.is_empty() {
        return;
    }
    for raw in clean.split('\n') {
        let cells: Vec<&str> = raw.graphemes(true).collect();
        for range in linebreak::lines(&cells, max_w.max(1)) {
            lines.push(Line::styled(cells[range].concat(), style));
        }
    }
}

/// 渲染带固定前缀的完整折行段落（续行自动按前缀列宽悬挂缩进）。
fn push_prefixed_wrapped(
    lines: &mut Vec<Line<'static>>,
    prefix: &str,
    prefix_style: Style,
    text: &str,
    text_style: Style,
    max_w: usize,
) {
    let clean = sanitize::sanitize_multiline(text.trim(), 4);
    let prefix_w = prefix.width();
    let body_w = max_w.saturating_sub(prefix_w).max(4);
    let indent = " ".repeat(prefix_w);
    let mut is_first = true;
    for raw in clean.split('\n') {
        let cells: Vec<&str> = raw.graphemes(true).collect();
        for range in linebreak::lines(&cells, body_w) {
            let chunk = cells[range].concat();
            if is_first && !prefix.is_empty() {
                lines.push(Line::from(vec![
                    Span::styled(prefix.to_string(), prefix_style),
                    Span::styled(chunk, text_style),
                ]));
            } else if !indent.is_empty() {
                lines.push(Line::from(vec![
                    Span::raw(indent.clone()),
                    Span::styled(chunk, text_style),
                ]));
            } else {
                lines.push(Line::styled(chunk, text_style));
            }
            is_first = false;
        }
    }
    if is_first && !prefix.is_empty() {
        lines.push(Line::styled(prefix.to_string(), prefix_style));
    }
}

/// 渲染单个选项及其完整说明：单行放得下则紧凑同行展示，放不下则自动多行悬挂折行，绝不丢字。
#[allow(clippy::too_many_arguments)]
fn push_wrapped_option(
    lines: &mut Vec<Line<'static>>,
    prefix: &str,
    label: &str,
    description: &str,
    is_cur: bool,
    is_picked: bool,
    max_w: usize,
    opt_idx: usize,
) -> OptionSpan {
    let line_start = lines.len();
    let clean_label = sanitize::sanitize_multiline(label.trim(), 4);
    let clean_desc = sanitize::sanitize_multiline(description.trim(), 4);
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
            let st = if is_picked {
                theme::good()
            } else {
                theme::text()
            };
            let mut spans = vec![Span::styled(format!("{prefix}{clean_label}"), st)];
            if !clean_desc.is_empty() {
                spans.push(Span::styled(format!(" — {clean_desc}"), theme::dim()));
            }
            lines.push(Line::from(spans));
        }
        return OptionSpan {
            line_start,
            line_end: lines.len(),
            opt_idx,
            is_other: false,
        };
    }

    // 多行完整折行：先折选项主标题，再以等宽悬挂缩进折行展示全部选项说明
    let label_style = if is_cur {
        theme::picked_bar()
    } else if is_picked {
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
            let lead = if first { prefix } else { indent.as_str() };
            let text_line = format!("{lead}{}", cells[range].concat());
            if is_cur {
                let pad = max_w.saturating_sub(text_line.width());
                lines.push(Line::styled(
                    format!("{text_line}{}", " ".repeat(pad)),
                    label_style,
                ));
            } else {
                lines.push(Line::styled(text_line, label_style));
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
        opt_idx,
        is_other: false,
    }
}

/// 渲染单选/多选附带的「自定义」自由输入行（长内容自动折行，不截断已输入文本）。
fn push_wrapped_write_in(
    lines: &mut Vec<Line<'static>>,
    text: &str,
    highlighted: bool,
    editing: bool,
    max_w: usize,
    opt_idx: usize,
    lang: crate::i18n::UiLang,
) -> (OptionSpan, Option<(u16, usize)>) {
    let line_start = lines.len();
    let prefix = crate::i18n::t(lang, " 自定义: ", " Custom: ");
    let prefix_w = prefix.width();
    let body_w = max_w.saturating_sub(prefix_w + 1).max(4);
    let indent = " ".repeat(prefix_w);

    if text.is_empty() && !editing {
        let placeholder = crate::i18n::t(
            lang,
            "(按 i 或回车输入自定义回复)",
            "(Press i or Enter for custom reply)",
        );
        if highlighted {
            let full = format!("{prefix}{placeholder}");
            let clipped = linebreak::clip(&full, max_w as u16);
            let pad = max_w.saturating_sub(clipped.width());
            lines.push(Line::styled(
                format!("{clipped}{}", " ".repeat(pad)),
                theme::picked_bar(),
            ));
        } else {
            lines.push(Line::from(vec![
                Span::styled(prefix, theme::dim()),
                Span::styled(placeholder, theme::faint()),
            ]));
        }
        return (
            OptionSpan {
                line_start,
                line_end: lines.len(),
                opt_idx,
                is_other: true,
            },
            None,
        );
    }

    let cells: Vec<&str> = text.graphemes(true).collect();
    let wrapped = linebreak::lines(&cells, body_w);
    let mut last_col = prefix_w;
    for (idx, range) in wrapped.into_iter().enumerate() {
        let chunk = cells[range].concat();
        last_col = prefix_w + chunk.width();
        if highlighted && !editing {
            let lead = if idx == 0 { prefix } else { indent.as_str() };
            let full = format!("{lead}{chunk}");
            let pad = max_w.saturating_sub(full.width());
            lines.push(Line::styled(
                format!("{full}{}", " ".repeat(pad)),
                theme::picked_bar(),
            ));
        } else if idx == 0 {
            lines.push(Line::from(vec![
                Span::styled(
                    prefix,
                    if editing {
                        theme::accent_bold()
                    } else {
                        theme::dim()
                    },
                ),
                Span::styled(chunk, theme::text()),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::raw(indent.clone()),
                Span::styled(chunk, theme::text()),
            ]));
        }
    }
    let last_line = lines.len().saturating_sub(1);
    let cpos = editing.then_some((u16::try_from(last_col).unwrap_or(0), last_line));
    (
        OptionSpan {
            line_start,
            line_end: lines.len(),
            opt_idx,
            is_other: true,
        },
        cpos,
    )
}

/// 渲染纯文本/数值提问的自由输入区（长输入自动折行并精确定位光标到末尾）。
fn push_wrapped_text_input(
    lines: &mut Vec<Line<'static>>,
    text: &str,
    max_w: usize,
) -> Option<(u16, usize)> {
    let prefix = " ❯ ";
    let prefix_w = prefix.width();
    let body_w = max_w.saturating_sub(prefix_w + 1).max(4);
    let indent = " ".repeat(prefix_w);
    let cells: Vec<&str> = text.graphemes(true).collect();
    let wrapped = linebreak::lines(&cells, body_w);
    let mut last_col = prefix_w;
    for (idx, range) in wrapped.into_iter().enumerate() {
        let chunk = cells[range].concat();
        last_col = prefix_w + chunk.width();
        if idx == 0 {
            lines.push(Line::from(vec![
                Span::styled(prefix, theme::accent_bold()),
                Span::styled(chunk, theme::text()),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::raw(indent.clone()),
                Span::styled(chunk, theme::text()),
            ]));
        }
    }
    let last_line = lines.len().saturating_sub(1);
    Some((u16::try_from(last_col).unwrap_or(0), last_line))
}
