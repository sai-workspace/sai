//! ACP `elicitation/create`（含 `agy ask_question`）交互式提问表单抽屉渲染。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::acp::ElicitationFieldKind;
use crate::app::ElicitationState;
use crate::theme;

use super::HoverTarget;
use super::elicitation_layout::{build_body, compute_scroll_offset};
use super::elicitation_multi::multi_select_title_tag;
use super::overlay_hits::{ElicitationHits, OverlayFooterAction, build_right_hint_line};

/// 计算提问抽屉在当前内容列宽与主栏高度下的合理外框高度（基于真实折行行数，最高可用约 75% 主栏高度）。
///
/// 参数:
/// - `state`: 活跃中的提问状态
/// - `drawer_w`: 抽屉外框列宽（含左右边框）
/// - `max_h`: 主栏最大可用高度
///
/// 返回:
/// - 抽屉边框总高度（含上下边框）
pub fn drawer_height(
    state: &ElicitationState,
    drawer_w: u16,
    max_h: u16,
    lang: crate::i18n::UiLang,
) -> u16 {
    let inner_w = drawer_w.saturating_sub(2).max(6);
    let built = build_body(state, inner_w, lang);
    let tab_rows = usize::from(state.req.fields.len() > 1);
    let body_rows = built.lines.len().saturating_add(tab_rows).max(3);
    let max_allowed = ((u32::from(max_h) * 3) / 4)
        .max(7)
        .min(u32::from(max_h.saturating_sub(4).max(5))) as u16;
    let min_h = 7u16.min(max_allowed);
    u16::try_from(body_rows)
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .clamp(min_h, max_allowed)
}

/// 在输入框区域绘制 `elicitation/create` 交互式提问/表单抽屉，并返回各页签、选项与滚动边界热区。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `area`: 抽屉外框区域
/// - `state`: 当前提问表单状态
/// - `hover`: 全局悬停目标
/// - `show_cursor`: 当前是否允许显示终端输入光标
///
/// 返回:
/// - `(抽屉鼠标热区, 可选终端硬件光标坐标)`
pub fn draw_elicitation_drawer(
    frame: &mut Frame,
    area: Rect,
    state: &ElicitationState,
    hover: &HoverTarget,
    show_cursor: bool,
    lang: crate::i18n::UiLang,
) -> (ElicitationHits, Option<(u16, u16)>) {
    let mut hits = ElicitationHits {
        area,
        ..ElicitationHits::default()
    };
    let p = theme::palette();
    frame.render_widget(Clear, area);

    let field_count = state.req.fields.len();
    let title = build_drawer_title(state, area.width, lang);

    let bottom_y = area.bottom().saturating_sub(1);
    let (hint_line, footer_actions) = build_footer_hints(area, bottom_y, state, hover, lang);
    hits.footer_actions = footer_actions;

    let inner = Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    if inner.width < 6 || inner.height == 0 {
        let block = make_drawer_block(title, None, hint_line);
        frame.render_widget(block, area);
        return (hits, None);
    }

    // 1. 按内容区可用列宽做零截断软折行；若内容超出高度则预留最右 1 列给细滚动条
    let has_tabs_candidate = field_count > 1 && state.req.mode != "url";
    let prelim_body_h = usize::from(inner.height.saturating_sub(u16::from(has_tabs_candidate)));
    let mut text_w = inner.width;
    let mut built = build_body(state, text_w, lang);
    let has_scrollbar = prelim_body_h > 0 && built.lines.len() > prelim_body_h && inner.width >= 10;
    if has_scrollbar {
        text_w = inner.width.saturating_sub(1);
        built = build_body(state, text_w, lang);
    }

    // 2. 构造固定在顶部的多题切换页签行（按实际 text_w 计算热区，与滚动条严格对齐）
    let tab_area = Rect::new(inner.x, inner.y, text_w, 1);
    let (tab_line, raw_tabs) = if has_tabs_candidate {
        build_tabs_line(state, tab_area, lang)
    } else {
        (None, Vec::new())
    };
    let has_tabs = tab_line.is_some();
    let body_top_y = inner.y.saturating_add(u16::from(has_tabs));
    let body_h = usize::from(inner.height.saturating_sub(u16::from(has_tabs)));

    // 3. 计算当前滚动偏移量（支持自动聚焦与手动滚轮/PageUp/PageDown 翻阅）
    let active = if field_count > 0 {
        state.active_field.min(field_count - 1)
    } else {
        0
    };
    let (manual_off, pinned) = state
        .answers
        .get(active)
        .map_or((0, true), |a| (a.scroll_offset, a.scroll_pinned_to_cursor));
    let (scroll_off, max_scroll) = compute_scroll_offset(
        built.lines.len(),
        body_h,
        built.focus_start,
        built.focus_end,
        built.cursor_is_first_opt,
        manual_off,
        pinned,
    );
    hits.scroll_offset = scroll_off;
    hits.max_scroll = max_scroll;

    // 4. 绘制带溢出滚动提示的抽屉外框（窄屏宽度不足时自动省略右侧滚动提示防止覆盖左标题）
    let scroll_hint = build_scroll_hint(scroll_off, max_scroll, lang).filter(|h| {
        usize::from(area.width) >= title.width() + h.width() + 4
    });
    let block = make_drawer_block(title, scroll_hint, hint_line);
    frame.render_widget(block, area);

    // 5. 登记多题页签、选项与 URL 链接的精确屏幕命中矩形（支持多行折行选项任意一行点击）
    if has_tabs {
        for (tx, tw, idx) in raw_tabs {
            hits.tabs.push((Rect::new(tx, inner.y, tw, 1), idx));
        }
    }
    let vis_end = scroll_off.saturating_add(body_h);
    for span in &built.options {
        let s = span.line_start.max(scroll_off);
        let e = span.line_end.min(vis_end);
        if s < e {
            let sy = body_top_y.saturating_add((s - scroll_off) as u16);
            let h = (e - s) as u16;
            hits.options.push((
                Rect::new(inner.x, sy, text_w, h),
                span.opt_idx,
                span.is_other,
            ));
        }
    }
    if let Some((us, ue)) = built.url_line_range {
        let s = us.max(scroll_off);
        let e = ue.min(vis_end);
        if s < e {
            let sy = body_top_y.saturating_add((s - scroll_off) as u16);
            hits.url_row = Some(Rect::new(inner.x, sy, text_w, (e - s) as u16));
        }
    }

    // 6. 渲染页签行、滚动窗口内的折行主体，以及溢出时的右侧细滚动条
    let mut rendered: Vec<Line<'static>> = Vec::with_capacity(usize::from(inner.height));
    if let Some(tline) = tab_line {
        rendered.push(tline);
    }
    rendered.extend(built.lines.into_iter().skip(scroll_off).take(body_h));
    let text_area = Rect::new(inner.x, inner.y, text_w, inner.height);
    frame.render_widget(Paragraph::new(rendered), text_area);

    if has_scrollbar && max_scroll > 0 && body_h >= 2 {
        let bar_area = Rect::new(inner.right().saturating_sub(1), body_top_y, 1, body_h as u16);
        draw_mini_scrollbar(frame, bar_area, body_h + max_scroll, body_h, scroll_off);
    }

    // 7. 编辑态终端光标映射至实际视口坐标并回传，供同步帧擦拭与图片叠绘后精准归位
    let mut cursor_pos = None;
    if show_cursor
        && let Some((rel_col, line_idx)) = built.cursor_pos
        && line_idx >= scroll_off
        && line_idx < vis_end
    {
        let cx = inner
            .x
            .saturating_add(rel_col)
            .min(inner.x.saturating_add(text_w).saturating_sub(1));
        let cy = body_top_y.saturating_add((line_idx - scroll_off) as u16);
        if cy >= body_top_y && cy < inner.bottom() {
            frame.set_cursor_position((cx, cy));
            cursor_pos = Some((cx, cy));
        }
    }
    let _ = p;
    (hits, cursor_pos)
}

/// 构造提问抽屉外框 Block（含顶部左侧标题、顶部右侧可选滚动提示与底部快捷键提示）。
fn make_drawer_block(
    title: String,
    scroll_hint: Option<String>,
    hint_line: Line<'static>,
) -> Block<'static> {
    let p = theme::palette();
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(Line::styled(title, theme::accent_bold()))
        .title_bottom(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    if let Some(sh) = scroll_hint {
        block = block.title_top(Line::styled(sh, theme::dim()).right_aligned());
    }
    block
}

/// 构造抽屉底部快捷键提示行与对应可点击动作热区。
fn build_footer_hints(
    area: Rect,
    bottom_y: u16,
    state: &ElicitationState,
    hover: &HoverTarget,
    lang: crate::i18n::UiLang,
) -> (Line<'static>, Vec<(Rect, OverlayFooterAction)>) {
    use crate::i18n::t;
    let field_count = state.req.fields.len();
    if state.req.mode == "url" || field_count == 0 {
        let mut segs: Vec<(&str, Option<OverlayFooterAction>)> =
            vec![(t(lang, "Enter 确认", "Enter Confirm"), Some(OverlayFooterAction::Confirm))];
        if state.req.url.is_some() {
            segs.push((" · ", None));
            segs.push((t(lang, "O 打开链接", "O Open URL"), Some(OverlayFooterAction::OpenUrl)));
        }
        segs.push((" · ", None));
        segs.push((t(lang, "Esc 取消", "Esc Cancel"), Some(OverlayFooterAction::Close)));
        return build_right_hint_line(area, bottom_y, &segs, hover);
    }
    let active = state.active_field.min(field_count - 1);
    let field = &state.req.fields[active];
    let is_editing = state.answers[active].editing_text;
    let is_multi = matches!(field.kind, ElicitationFieldKind::MultiSelect { .. });
    let prefix = match (&field.kind, is_editing, field_count > 1) {
        (ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. }, _, true) => {
            t(lang, "输入回答 · Tab 切题 · ", "Type answer · Tab Next · ")
        }
        (ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. }, _, false) => {
            t(lang, "输入回答 · ", "Type answer · ")
        }
        (_, true, _) => t(lang, "输入自定义内容 · ", "Type custom answer · "),
        (ElicitationFieldKind::MultiSelect { .. }, false, true) => {
            t(lang, "Space/点击 勾选 · ←→ 切题 · ", "Space/Click Toggle · ←→ Switch · ")
        }
        (ElicitationFieldKind::MultiSelect { .. }, false, false) => {
            t(lang, "Space/点击/1-9 勾选 · ", "Space/Click/1-9 Toggle · ")
        }
        (_, false, true) => {
            t(lang, "↑↓/点击 单选 · ←→ 切题 · ", "↑↓/Click Pick · ←→ Switch · ")
        }
        (_, false, false) => t(lang, "↑↓/点击/1-9 单选 · ", "↑↓/Click/1-9 Pick · "),
    };
    let confirm_lbl = if is_multi {
        t(lang, "Enter 提交", "Enter Submit")
    } else {
        t(lang, "Enter 确认", "Enter Confirm")
    };
    build_right_hint_line(
        area,
        bottom_y,
        &[
            (prefix, None),
            (confirm_lbl, Some(OverlayFooterAction::Confirm)),
            (" · ", None),
            (t(lang, "Esc 取消", "Esc Cancel"), Some(OverlayFooterAction::Close)),
        ],
        hover,
    )
}

/// 生成提问抽屉顶栏标题，显式区隔单选、多选（含实时已选数）、确认与输入题型。
///
/// 参数:
/// - `state`: 当前提问表单状态
/// - `drawer_w`: 抽屉外框总列宽
/// - `lang`: 当前界面语言
///
/// 返回:
/// - 带题型徽标且自适应窄屏的顶栏标题
fn build_drawer_title(
    state: &ElicitationState,
    drawer_w: u16,
    lang: crate::i18n::UiLang,
) -> String {
    use crate::i18n::{is_en, t};

    let field_count = state.req.fields.len();
    let base = if field_count > 1 {
        if is_en(lang) {
            format!(" ◇ Agent Question ({}/{})", state.active_field + 1, field_count)
        } else {
            format!(" ◇ 代理提问 ({}/{})", state.active_field + 1, field_count)
        }
    } else {
        t(lang, " ◇ 代理提问", " ◇ Agent Question").to_string()
    };

    if state.req.mode == "url" || field_count == 0 {
        return format!("{base} ");
    }
    let active = state.active_field.min(field_count - 1);
    let field = &state.req.fields[active];
    let tag = match &field.kind {
        ElicitationFieldKind::SingleSelect(_) => t(lang, "单选", "Single").to_string(),
        ElicitationFieldKind::MultiSelect { .. } => multi_select_title_tag(state, active, lang),
        ElicitationFieldKind::Boolean { .. } => t(lang, "确认", "Confirm").to_string(),
        ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. } => {
            t(lang, "输入", "Input").to_string()
        }
    };
    if tag.is_empty() {
        return format!("{base} ");
    }
    let full = format!("{base} · {tag} ");
    if full.width() + 4 <= usize::from(drawer_w) {
        full
    } else {
        format!("{base} ")
    }
}

/// 构造多题提问顶部的固定切换页签行与对应水平热区。
fn build_tabs_line(
    state: &ElicitationState,
    inner: Rect,
    lang: crate::i18n::UiLang,
) -> (Option<Line<'static>>, Vec<(u16, u16, usize)>) {
    let p = theme::palette();
    let field_count = state.req.fields.len();
    let active = state.active_field.min(field_count.saturating_sub(1));
    let mut tab_spans: Vec<Span<'static>> = Vec::new();
    let mut raw_tabs: Vec<(u16, u16, usize)> = Vec::new();
    let mut tab_x = inner.x;
    for i in 0..field_count {
        let done = state.is_field_answered(i);
        let mark = if done { "✓" } else { "·" };
        let label = if crate::i18n::is_en(lang) {
            format!(" {mark} Q{} ", i + 1)
        } else {
            format!(" {mark} 问题{} ", i + 1)
        };
        let label_w = u16::try_from(label.width()).unwrap_or(0);
        if tab_x < inner.right() && label_w > 0 {
            let w = label_w.min(inner.right().saturating_sub(tab_x));
            raw_tabs.push((tab_x, w, i));
        }
        tab_x = tab_x.saturating_add(label_w).saturating_add(1);
        let style = if i == active {
            if p.surface == ratatui::style::Color::Reset {
                theme::accent_bold().add_modifier(ratatui::style::Modifier::UNDERLINED)
            } else {
                theme::accent_bold()
                    .bg(p.surface)
                    .add_modifier(ratatui::style::Modifier::UNDERLINED)
            }
        } else if done {
            theme::good()
        } else {
            theme::dim()
        };
        tab_spans.push(Span::styled(label, style));
        tab_spans.push(Span::raw(" "));
    }
    (Some(Line::from(tab_spans)), raw_tabs)
}

/// 生成抽屉内容溢出时的顶部右侧滚动状态提示（无溢出返回 `None`）。
fn build_scroll_hint(
    scroll_off: usize,
    max_scroll: usize,
    lang: crate::i18n::UiLang,
) -> Option<String> {
    if max_scroll == 0 {
        return None;
    }
    let below = max_scroll.saturating_sub(scroll_off);
    match (crate::i18n::is_en(lang), scroll_off > 0, below > 0) {
        (false, true, true) => Some(format!(" ↑{scroll_off} · ↓{below} · 滚轮/PgUp/PgDn ")),
        (false, false, true) => Some(format!(" ↓还有 {below} 行 · 滚轮/PgDn ")),
        (false, true, false) => Some(format!(" ↑上方 {scroll_off} 行 · 滚轮/PgUp ")),
        (true, true, true) => Some(format!(" ↑{scroll_off} · ↓{below} · Wheel/PgUp/PgDn ")),
        (true, false, true) => Some(format!(" ↓{below} more · Wheel/PgDn ")),
        (true, true, false) => Some(format!(" ↑{scroll_off} above · Wheel/PgUp ")),
        (_, false, false) => None,
    }
}

/// 在提问抽屉最右列绘制 1 列细滚动条，明确呈现当前阅读进度。
fn draw_mini_scrollbar(
    frame: &mut Frame,
    area: Rect,
    total_rows: usize,
    visible_rows: usize,
    scroll: usize,
) {
    let h = usize::from(area.height);
    if h == 0 || total_rows <= visible_rows {
        return;
    }
    let max_scroll = total_rows.saturating_sub(visible_rows);
    let thumb_h = ((visible_rows * h) / total_rows).clamp(1, h);
    let track = h.saturating_sub(thumb_h);
    let thumb_top = if max_scroll == 0 {
        0
    } else {
        (scroll.min(max_scroll) * track + max_scroll / 2) / max_scroll
    };
    let buf = frame.buffer_mut();
    for dy in 0..h {
        let cell = &mut buf[(area.x, area.y + dy as u16)];
        if dy >= thumb_top && dy < thumb_top + thumb_h {
            cell.set_symbol("┃").set_style(theme::accent());
        } else {
            cell.set_symbol("│").set_style(theme::faint());
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    use crate::acp::{
        AcpEvent, ElicitationField, ElicitationFieldKind, ElicitationOption, ElicitationRequest,
        SessionUpdate,
    };
    use crate::app::App;
    use crate::theme::{self, ThemePreset};

    fn buffer_to_text(buf: &ratatui::buffer::Buffer, w: u16, h: u16) -> String {
        let mut rendered = String::new();
        for y in 0..h {
            let mut x = 0;
            while x < w {
                let sym = buf[(x, y)].symbol();
                rendered.push_str(sym);
                x += u16::try_from(sym.width()).unwrap_or(1).max(1);
            }
            rendered.push('\n');
        }
        rendered
    }

    #[test]
    fn elicitation_drawer_handles_single_write_in_and_multi_select_without_blocking() {
        theme::init(ThemePreset::MiyuLavender, true);
        let mut app = App::new(None, r"D:\Code\agy-tui".into(), None, true, true);
        app.connecting = false;
        app.busy = true;

        // 1. ask_question 工具进入进行中时，绝不能被误标为后台运行任务
        app.handle_acp_event(AcpEvent::Update {
            session_id: "demo-8a9f2c11".into(),
            update: SessionUpdate::ToolCall {
                call_id: "ask_1".into(),
                name: "ask_question".into(),
                title: "Confirm deployment target".into(),
                kind: "other".into(),
                status: "in_progress".into(),
                raw_input: None,
                output: None,
                diffs: Vec::new(),
                images: Vec::new(),
            },
        });
        assert!(!app.has_background_tasks());

        // 2. 收到 elicitation/create 请求后渲染提问抽屉并支持单选 Write-in + 多选勾选 + 组装校验
        app.handle_acp_event(AcpEvent::ElicitationRequested(ElicitationRequest {
            rpc_id: serde_json::json!(42),
            session_id: "demo-8a9f2c11".into(),
            elicitation_id: String::new(),
            mode: "form".into(),
            message: "The agent has 2 questions.".into(),
            url: None,
            fields: vec![
                ElicitationField {
                    key: "q0".into(),
                    title: "Which target?".into(),
                    description: String::new(),
                    required: true,
                    kind: ElicitationFieldKind::SingleSelect(vec![
                        ElicitationOption {
                            value: "prod".into(),
                            label: "Production".into(),
                            description: String::new(),
                        },
                        ElicitationOption {
                            value: "Other".into(),
                            label: "Other".into(),
                            description: String::new(),
                        },
                    ]),
                    other_key: Some("q0_other".into()),
                    other_title: "Custom".into(),
                },
                ElicitationField {
                    key: "q1".into(),
                    title: "Select checks".into(),
                    description: String::new(),
                    required: true,
                    kind: ElicitationFieldKind::MultiSelect {
                        options: vec![
                            ElicitationOption {
                                value: "unit".into(),
                                label: "Unit tests".into(),
                                description: String::new(),
                            },
                            ElicitationOption {
                                value: "lint".into(),
                                label: "Clippy".into(),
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

        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| app.render(f)).unwrap();
        let drawer_view = buffer_to_text(terminal.backend().buffer(), 120, 36);
        assert!(
            drawer_view.contains("代理提问 (1/2)") && drawer_view.contains("Which target?"),
            "expected elicitation drawer:\n{drawer_view}"
        );

        // 按 2 选中 Other（因伴随 q0_other 且为空，自动进入自定义输入），键入 staging 后按 Enter 推进到第 2 题
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('2'),
            crossterm::event::KeyModifiers::NONE,
        ));
        for ch in "staging".chars() {
            app.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ));
        }
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(app.elicitation.as_ref().unwrap().active_field, 1);

        // 第 2 题空格勾选第 1 项并按方向下+空格勾选第 2 项
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char(' '),
            crossterm::event::KeyModifiers::NONE,
        ));
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Down,
            crossterm::event::KeyModifiers::NONE,
        ));
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char(' '),
            crossterm::event::KeyModifiers::NONE,
        ));
        let built = app.elicitation.as_ref().unwrap().build_content().unwrap();
        assert_eq!(
            built,
            serde_json::json!({
                "q0": "Other",
                "q0_other": "staging",
                "q1": ["unit", "lint"]
            })
        );

        // Esc 取消并关闭提问抽屉
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(app.elicitation.is_none());
    }

    #[test]
    fn elicitation_drawer_wraps_long_question_and_options_without_clipping_and_scrolls_overflow() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

        theme::init(ThemePreset::MiyuLavender, true);
        let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, false);
        app.connecting = false;
        app.transcript.push_user("请确认发布细则".into(), Vec::new());

        let req = ElicitationRequest {
            rpc_id: serde_json::json!(99),
            session_id: "sess-wrap".into(),
            elicitation_id: "el-wrap".into(),
            mode: "form".into(),
            message: "The agent has 1 question.".into(),
            url: None,
            fields: vec![ElicitationField {
                key: "q0".into(),
                title: "这是一段超过单行宽度的详细提问标题，用于确认是否需要在不截断任何字符的前提下完整折行展示末尾标识_TITLE_END".into(),
                description: "补充背景第一行说明\n补充背景第二行完整内容_DESC_END".into(),
                required: true,
                kind: ElicitationFieldKind::SingleSelect(vec![
                    ElicitationOption {
                        value: "opt1".into(),
                        label: "方案一：保持现有模块拆分并补充完整说明".into(),
                        description: "附带超长选项细则说明，确保即使超过终端单行宽度也完整折行展示_OPT1_END".into(),
                    },
                    ElicitationOption {
                        value: "opt2".into(),
                        label: "方案二：启用全量折行与自适应抽屉高度_OPT2_END".into(),
                        description: "第二选项补充说明文字，用于验证多行选项任意一行均可点击选中_OPT2_DESC".into(),
                    },
                    ElicitationOption {
                        value: "opt3".into(),
                        label: "方案三：保留原有行为_OPT3_END".into(),
                        description: String::new(),
                    },
                ]),
                other_key: None,
                other_title: String::new(),
            }],
        };
        app.handle_acp_event(AcpEvent::ElicitationRequested(req));

        // 1. 常规高度下抽屉按真实折行行数自动增高，问题标题、两行说明与全部长选项说明完整可见且无滚动折叠
        let mut term = Terminal::new(TestBackend::new(80, 36)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let full_view = buffer_to_text(term.backend().buffer(), 80, 36);
        for marker in [
            "TITLE_END",
            "DESC_END",
            "OPT1_END",
            "OPT2_END",
            "OPT2_DESC",
            "OPT3_END",
        ] {
            assert!(
                full_view.contains(marker),
                "elicitation drawer must wrap without clipping {marker}:\n{full_view}"
            );
        }
        assert_eq!(app.last_hits.overlay.elicitation.max_scroll, 0);
        let opt2_rect = app.last_hits.overlay.elicitation.options[1].0;
        assert!(
            opt2_rect.height >= 2,
            "wrapped option with description should span multiple clickable rows: {opt2_rect:?}"
        );

        // 2. 极矮终端下抽屉溢出时明确展示顶部滚动提示并支持滚轮与 PageUp 完整翻阅
        let mut short_term = Terminal::new(TestBackend::new(70, 14)).unwrap();
        short_term.draw(|f| app.render(f)).unwrap();
        assert!(
            app.last_hits.overlay.elicitation.max_scroll > 0,
            "short terminal should trigger scrollable viewport"
        );
        let short_view = buffer_to_text(short_term.backend().buffer(), 70, 14);
        assert!(
            short_view.contains("还有"),
            "overflowing drawer must display explicit scroll hint:\n{short_view}"
        );
        let area = app.last_hits.overlay.elicitation.area;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: area.x + 2,
            row: area.y + 2,
            modifiers: KeyModifiers::NONE,
        });
        short_term.draw(|f| app.render(f)).unwrap();
        assert!(app.last_hits.overlay.elicitation.scroll_offset > 0);
        app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        short_term.draw(|f| app.render(f)).unwrap();
        assert_eq!(app.last_hits.overlay.elicitation.scroll_offset, 0);

        // 3. 在常规高度下点击第 2 项折行后的第 2 行，应直接命中并提交第 2 项
        term.draw(|f| app.render(f)).unwrap();
        let opt2 = app.last_hits.overlay.elicitation.options[1].0;
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            app.handle_mouse(MouseEvent {
                kind,
                column: opt2.x + 2,
                row: opt2.y + 1,
                modifiers: KeyModifiers::NONE,
            });
        }
        assert!(app.elicitation.is_none(), "clicking wrapped row of option 2 should submit");
    }
}
