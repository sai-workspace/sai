//! 【界面层】【历史会话恢复面板】独立承载 `/resume` 双行结构化卡片、范围页签与筛选渲染。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::i18n::{UiLang, is_en, t};
use crate::linebreak;
use crate::theme;
use crate::transcript::short_id;

use super::HoverTarget;
use super::format::shorten_path_left;
use super::overlay::{PickerKind, PickerState, ResumeScope};
use super::overlay_hits::{OverlayFooterAction, PickerHits, build_right_hint_line};

/// 专属 `/resume` 会话恢复面板：双行结构化卡片、当前目录/全部范围 Tab 切换、最近时间右对齐、路径尾部保留。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `area`: 整屏矩形区域
/// - `picker`: 选择器状态
/// - `hover`: 当前悬停目标
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - `(选择器鼠标热区, 可选终端硬件光标坐标)`
pub(super) fn draw_resume_picker(
    frame: &mut Frame,
    area: Rect,
    picker: &PickerState,
    hover: &HoverTarget,
    lang: UiLang,
) -> (PickerHits, Option<(u16, u16)>) {
    let max_w = area.width.max(1);
    let w = area
        .width
        .saturating_sub(4)
        .clamp(46.min(max_w), 96.min(max_w));
    let filtered = picker.filtered();
    let card_rows = filtered.len().clamp(3, 8) as u16 * 2;
    let max_h = area.height.max(1);
    let h = (card_rows + 6)
        .min(area.height.saturating_sub(4).max(1))
        .max(12.min(max_h))
        .min(max_h);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let popup = Rect::new(x, y, w, h);
    let mut hits = PickerHits {
        popup,
        ..PickerHits::default()
    };

    let p = theme::palette();
    frame.render_widget(Clear, popup);

    let cur_dir_count = picker.current_dir_count();
    let total_count = picker.items.len();
    let sel = picker.selected.min(filtered.len().saturating_sub(1));

    let title_text = if picker.kind == PickerKind::Sessions {
        t(lang, " 会话管理 ", " Session Manager ")
    } else {
        t(lang, " 恢复历史会话 ", " Resume Session ")
    };
    let title_line = Line::from(vec![Span::styled(title_text, theme::accent_bold())]);
    let pos_label = if filtered.is_empty() {
        t(lang, " 0 条 ", " 0 ").to_string()
    } else {
        format!(" {}/{} ", sel + 1, filtered.len())
    };
    let bottom_y = popup.bottom().saturating_sub(1);
    let pending_prompt = if !picker.pending_delete_many.is_empty() {
        let count = picker.pending_delete_many.len();
        Some(if is_en(lang) {
            format!("Delete {count} sessions? ")
        } else {
            format!("删除 {count} 个会话？ ")
        })
    } else {
        picker
            .pending_delete
            .as_deref()
            .and_then(|id| {
                picker
                    .items
                    .iter()
                    .find(|item| item.id == id)
                    .map(|item| item.label.clone())
            })
            .map(|title| {
                let short = linebreak::clip(&title, 18);
                if is_en(lang) {
                    format!("Delete \"{short}\"? ")
                } else {
                    format!("删除「{short}」？ ")
                }
            })
    };
    let (hint_line, footer_actions) = if let Some(prompt) = pending_prompt {
        let prompt = prompt.as_str();
        build_right_hint_line(
            popup,
            bottom_y,
            &[
                (prompt, None),
                (
                    t(lang, "y/Enter 确认", "y/Enter Confirm"),
                    Some(OverlayFooterAction::Confirm),
                ),
                (" · ", None),
                (
                    t(lang, "n/Esc 取消", "n/Esc Cancel"),
                    Some(OverlayFooterAction::Close),
                ),
            ],
            hover,
        )
    } else if picker.kind == PickerKind::Sessions {
        build_right_hint_line(
            popup,
            bottom_y,
            &[
                (t(lang, "↑↓切换 · ", "↑↓ Switch · "), None),
                (
                    t(lang, "Tab范围 · ", "Tab Scope · "),
                    Some(OverlayFooterAction::ToggleResumeScope),
                ),
                (
                    t(
                        lang,
                        "Space多选 / Ctrl+Space筛选中 · Ctrl+A全选 · ",
                        "Space Select / Ctrl+Space While Filtering · Ctrl+A All · ",
                    ),
                    None,
                ),
                (
                    t(lang, "Del删除 · ", "Del Delete · "),
                    Some(OverlayFooterAction::DeleteSession),
                ),
                (
                    t(lang, "Enter进入 · Esc关闭", "Enter Open · Esc Close"),
                    Some(OverlayFooterAction::Confirm),
                ),
            ],
            hover,
        )
    } else {
        build_right_hint_line(
            popup,
            bottom_y,
            &[
                (t(lang, "↑↓/点击 恢复 · ", "↑↓/Click Resume · "), None),
                (
                    t(lang, "Tab 切换范围", "Tab Scope"),
                    Some(OverlayFooterAction::ToggleResumeScope),
                ),
                (" · ", None),
                (
                    t(lang, "Del 删除", "Del Delete"),
                    Some(OverlayFooterAction::DeleteSession),
                ),
                (" · ", None),
                (
                    t(lang, "Enter 确认", "Enter Confirm"),
                    Some(OverlayFooterAction::Confirm),
                ),
                (" · ", None),
                (
                    t(lang, "Esc/点外部 关闭", "Esc/Outside Close"),
                    Some(OverlayFooterAction::Close),
                ),
            ],
            hover,
        )
    };
    hits.footer_actions = footer_actions;

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(title_line)
        .title_top(Line::styled(pos_label, theme::dim()).right_aligned())
        .title_bottom(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.height < 5 || inner.width < 20 {
        return (hits, None);
    }

    // 1. 顶部范围标签栏：当前目录 vs 全部会话（支持鼠标单击切换范围）
    let tab_cur = if is_en(lang) {
        format!(" This Folder ({cur_dir_count}) ")
    } else {
        format!(" 当前目录 ({cur_dir_count}) ")
    };
    let tab_all = if is_en(lang) {
        format!(" All ({total_count}) ")
    } else {
        format!(" 全部会话 ({total_count}) ")
    };
    let cur_w = u16::try_from(tab_cur.width()).unwrap_or(0);
    let all_w = u16::try_from(tab_all.width()).unwrap_or(0);
    let cur_x = inner.x.saturating_add(1);
    let all_x = cur_x.saturating_add(cur_w).saturating_add(1);
    if cur_x < inner.right() && cur_w > 0 {
        hits.resume_tabs.push((
            Rect::new(
                cur_x,
                inner.y,
                cur_w.min(inner.right().saturating_sub(cur_x)),
                1,
            ),
            ResumeScope::CurrentDir,
        ));
    }
    if all_x < inner.right() && all_w > 0 {
        hits.resume_tabs.push((
            Rect::new(
                all_x,
                inner.y,
                all_w.min(inner.right().saturating_sub(all_x)),
                1,
            ),
            ResumeScope::All,
        ));
    }
    let active_tab_style = if p.surface == ratatui::style::Color::Reset {
        theme::accent_bold().add_modifier(Modifier::UNDERLINED)
    } else {
        theme::accent_bold()
            .bg(p.surface)
            .add_modifier(Modifier::UNDERLINED)
    };
    let (cur_style, all_style) = match picker.scope {
        ResumeScope::CurrentDir => (active_tab_style, theme::dim()),
        ResumeScope::All => (theme::dim(), active_tab_style),
    };
    let cwd_room = inner
        .width
        .saturating_sub((tab_cur.width() + tab_all.width() + 6) as u16);
    let cwd_preview = if !picker.current_cwd.is_empty() && cwd_room >= 10 {
        format!(
            "  {}",
            shorten_path_left(&picker.current_cwd, cwd_room.saturating_sub(2))
        )
    } else {
        String::new()
    };
    let tab_line = Line::from(vec![
        Span::raw(" "),
        Span::styled(tab_cur, cur_style),
        Span::raw(" "),
        Span::styled(tab_all, all_style),
        Span::styled(cwd_preview, theme::faint()),
    ]);
    frame.render_widget(
        Paragraph::new(tab_line),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );

    // 2. 搜索栏
    let query_budget = inner.width.saturating_sub(4).max(1);
    let visible_query = shorten_path_left(&picker.query, query_budget);
    let search_line = if picker.query.is_empty() {
        Line::from(vec![
            Span::styled(" ❯ ", theme::accent()),
            Span::styled(
                t(
                    lang,
                    "输入关键字筛选（标题 / 目录 / ID）…",
                    "Filter by title, folder, or ID…",
                ),
                theme::faint(),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(" ❯ ", theme::accent()),
            Span::styled(visible_query.clone(), theme::text()),
        ])
    };
    frame.render_widget(
        Paragraph::new(search_line),
        Rect::new(inner.x, inner.y + 1, inner.width, 1),
    );
    let q_w = u16::try_from(visible_query.width()).unwrap_or(0);
    let cx = inner
        .x
        .saturating_add(3)
        .saturating_add(q_w)
        .min(inner.right().saturating_sub(1));
    let cursor_pos = Some((cx, inner.y + 1));

    // 3. 分隔线
    frame.render_widget(
        Paragraph::new(Line::styled(
            "─".repeat(usize::from(inner.width)),
            theme::faint(),
        )),
        Rect::new(inner.x, inner.y + 2, inner.width, 1),
    );

    // 4. 双行结构化会话卡片列表
    let list_area = Rect::new(
        inner.x,
        inner.y + 3,
        inner.width,
        inner.height.saturating_sub(3),
    );
    let visible_cards = usize::from(list_area.height) / 2;
    if visible_cards == 0 {
        return (hits, cursor_pos);
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    if filtered.is_empty() {
        let empty_msg =
            if picker.scope == ResumeScope::CurrentDir && cur_dir_count == 0 && total_count > 0 {
                if is_en(lang) {
                    format!("  No sessions in this folder · Press Tab to view all {total_count}")
                } else {
                    format!("  当前目录暂无历史会话 · 按 Tab 查看全部 {total_count} 条会话")
                }
            } else if !picker.query.is_empty() {
                t(
                    lang,
                    "  无匹配的会话（可清空关键字或按 Tab 切换范围）",
                    "  No matching sessions (clear filter or press Tab to switch scope)",
                )
                .to_string()
            } else {
                t(
                    lang,
                    "  暂无可恢复的历史会话",
                    "  No resumable sessions yet",
                )
                .to_string()
            };
        lines.push(Line::default());
        lines.push(Line::styled(
            linebreak::clip(&empty_msg, list_area.width),
            theme::dim(),
        ));
        frame.render_widget(Paragraph::new(lines), list_area);
        return (hits, cursor_pos);
    }

    let start = if sel >= visible_cards {
        sel + 1 - visible_cards
    } else {
        0
    };
    let max_w = usize::from(list_area.width);

    for (card_offset, (i, (_, item))) in filtered
        .iter()
        .enumerate()
        .skip(start)
        .take(visible_cards)
        .enumerate()
    {
        hits.items.push((
            Rect::new(
                list_area.x,
                list_area.y + (card_offset * 2) as u16,
                list_area.width,
                2,
            ),
            i,
        ));
        let is_sel = i == sel;
        let row_bg = if is_sel { Some(p.row_focus_bg) } else { None };
        let with_bg = |st: Style| match row_bg {
            Some(bg) => st.bg(bg),
            None => st,
        };

        let bar = if is_sel { "▎ " } else { "  " };
        let bar_style = if is_sel {
            with_bg(theme::accent_bold())
        } else {
            with_bg(theme::faint())
        };
        let dot = if item.active { "● " } else { "  " };
        let dot_style = if item.active {
            with_bg(theme::good())
        } else {
            with_bg(theme::faint())
        };
        let can_select =
            picker.kind == PickerKind::Sessions && picker.deletable_session_ids.contains(&item.id);
        let checked = can_select && picker.selected_session_ids.contains(&item.id);
        let selection_mark = if can_select {
            if checked { "[x] " } else { "[ ] " }
        } else if picker.kind == PickerKind::Sessions {
            "    "
        } else {
            ""
        };
        let selection_style = if checked {
            with_bg(theme::accent_bold())
        } else {
            with_bg(theme::faint())
        };
        if can_select {
            hits.session_selections.push((
                Rect::new(list_area.x, list_area.y + (card_offset * 2) as u16, 8, 2),
                i,
            ));
        }
        let prefix_w = 4 + selection_mark.width();

        let time_str = if item.meta.is_empty() {
            String::new()
        } else {
            format!(" {} ", item.meta)
        };
        let time_w = time_str.width();
        let title_room = max_w.saturating_sub(prefix_w + time_w + 1).max(6);
        let title_clipped = linebreak::clip(&item.label, title_room as u16);
        let title_style = if is_sel || item.active {
            with_bg(Style::new().fg(p.text).add_modifier(Modifier::BOLD))
        } else {
            with_bg(theme::text())
        };
        let time_style = if is_sel {
            with_bg(theme::accent())
        } else {
            with_bg(theme::dim())
        };
        let line1_used = prefix_w + title_clipped.width() + time_w;
        let line1_gap = max_w.saturating_sub(line1_used);

        lines.push(Line::from(vec![
            Span::styled(bar, bar_style),
            Span::styled(dot, dot_style),
            Span::styled(selection_mark, selection_style),
            Span::styled(title_clipped, title_style),
            Span::styled(" ".repeat(line1_gap), with_bg(Style::new())),
            Span::styled(time_str, time_style),
        ]));

        let id_str = format!("#{}", short_id(&item.id));
        let cwd_tag = if item.same_cwd {
            t(lang, " [当前目录]", " [This Folder]")
        } else {
            ""
        };
        let active_tag = if item.active {
            t(lang, " 当前会话 ", " Active ")
        } else {
            ""
        };
        let fixed_w = prefix_w + id_str.width() + cwd_tag.width() + active_tag.width() + 4;
        let path_room = max_w.saturating_sub(fixed_w);
        let path_str = if !item.detail.is_empty() && path_room >= 6 {
            format!(" · {}", shorten_path_left(&item.detail, path_room as u16))
        } else {
            String::new()
        };

        let line2_used =
            prefix_w + id_str.width() + cwd_tag.width() + path_str.width() + active_tag.width();
        let line2_gap = max_w.saturating_sub(line2_used);

        let mut row2 = vec![
            Span::styled(bar, bar_style),
            Span::styled("  ", with_bg(Style::new())),
            Span::styled(selection_mark, selection_style),
            Span::styled(id_str, with_bg(theme::faint())),
        ];
        if !cwd_tag.is_empty() {
            row2.push(Span::styled(cwd_tag, with_bg(theme::good())));
        }
        if !path_str.is_empty() {
            row2.push(Span::styled(path_str, with_bg(theme::dim())));
        }
        row2.push(Span::styled(" ".repeat(line2_gap), with_bg(Style::new())));
        if !active_tag.is_empty() {
            row2.push(Span::styled(active_tag, with_bg(theme::good())));
        }
        lines.push(Line::from(row2));
    }

    super::search_highlight::highlight_rows(&mut lines, &picker.query);
    frame.render_widget(Paragraph::new(lines), list_area);
    (hits, cursor_pos)
}
