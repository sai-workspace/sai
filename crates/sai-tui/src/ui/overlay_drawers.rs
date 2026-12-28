//! 输入框上方悬浮补全菜单渲染模块。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::completion::{CompletionKind, CompletionMenu};
use crate::linebreak;
use crate::theme;

use super::HoverTarget;
use super::overlay_hits::{CompletionHits, OverlayFooterAction, build_right_hint_line};

/// 绘制输入框上方的统一悬浮补全菜单（支持 `/` 命令、`#` Skills 与 `@` 工作区文件），并返回鼠标命中热区。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `input_frame`: 输入框外框区域
/// - `menu`: 补全菜单快照
/// - `selected`: 当前选中项索引
/// - `enter_hint`: 与当前回车动作一致的提示
/// - `hover`: 当前悬停目标（用于顶部提示按钮前景高亮）
///
/// 返回:
/// - 补全菜单外框及各可见候选项的鼠标热区
pub fn draw_completion_menu(
    frame: &mut Frame,
    input_frame: Rect,
    menu: &CompletionMenu,
    selected: usize,
    enter_hint: &str,
    hover: &HoverTarget,
    lang: crate::i18n::UiLang,
) -> CompletionHits {
    use crate::i18n::{is_en, t};
    let suggestions = &menu.items;
    let loading_empty = suggestions.is_empty() && menu.loading;
    if (suggestions.is_empty() && !menu.loading) || input_frame.y < 3 {
        return CompletionHits::default();
    }
    let max_visible = usize::from(input_frame.y.saturating_sub(2)).min(8);
    if max_visible == 0 {
        return CompletionHits::default();
    }
    let visible = if loading_empty {
        1
    } else {
        suggestions.len().min(max_visible)
    };
    let height = visible as u16 + 2;
    let y = input_frame.y.saturating_sub(height);
    let area = Rect::new(input_frame.x, y, input_frame.width, height);
    let mut hits = CompletionHits {
        area,
        items: Vec::with_capacity(visible),
        footer_actions: Vec::new(),
    };

    let start = if loading_empty {
        0
    } else {
        selected
            .saturating_sub(visible / 2)
            .min(suggestions.len().saturating_sub(visible))
    };
    let count_label = if !loading_empty && suggestions.len() > visible {
        let up = if start > 0 { "▲" } else { "" };
        let down = if start + visible < suggestions.len() {
            "▼"
        } else {
            ""
        };
        if up.is_empty() && down.is_empty() {
            format!("{}-{}/{}", start + 1, start + visible, suggestions.len())
        } else {
            format!(
                "{}-{}/{} {up}{down}",
                start + 1,
                start + visible,
                suggestions.len()
            )
        }
    } else {
        suggestions.len().to_string()
    };
    let is_command_args = menu.kind == CompletionKind::Command
        && suggestions
            .first()
            .is_some_and(|item| item.label.contains(' '));

    let (title, accept_label) = match menu.kind {
        CompletionKind::Command => (
            if is_command_args {
                if is_en(lang) {
                    format!(" Command Args ({count_label}) ")
                } else {
                    format!(" 命令参数 ({count_label}) ")
                }
            } else if is_en(lang) {
                format!(" Commands ({count_label}) ")
            } else {
                format!(" 命令 ({count_label}) ")
            },
            t(lang, "Tab 补全", "Tab Complete"),
        ),
        CompletionKind::Skill => {
            let builtin_cnt = suggestions.iter().filter(|i| i.accent_primary).count();
            let ext_cnt = suggestions.len().saturating_sub(builtin_cnt);
            let title = if builtin_cnt > 0 && ext_cnt > 0 {
                if is_en(lang) {
                    format!(" Skills (built-in {builtin_cnt} · external {ext_cnt}) ")
                } else {
                    format!(" Skills (sai内置 {builtin_cnt} · 外部 {ext_cnt}) ")
                }
            } else if builtin_cnt > 0 {
                if is_en(lang) {
                    format!(" Skills (built-in {builtin_cnt}) ")
                } else {
                    format!(" Skills (sai内置 {builtin_cnt}) ")
                }
            } else {
                format!(" Skills ({ext_cnt}) ")
            };
            (title, enter_hint)
        }
        CompletionKind::File => (
            if loading_empty {
                if is_en(lang) {
                    " Workspace Files (Indexing…) ".to_string()
                } else {
                    " 工作区文件 (索引中…) ".to_string()
                }
            } else if menu.loading {
                if is_en(lang) {
                    format!(" Workspace Files ({} · Indexing…) ", suggestions.len())
                } else {
                    format!(" 工作区文件 ({} · 索引中…) ", suggestions.len())
                }
            } else if is_en(lang) {
                format!(" Workspace Files ({count_label}) ")
            } else {
                format!(" 工作区文件 ({count_label}) ")
            },
            enter_hint,
        ),
    };
    let narrow_hdr = usize::from(area.width) < title.width() + 46;
    let hint_segs: &[(&str, Option<OverlayFooterAction>)] = if loading_empty {
        &[(
            t(lang, "Esc 关闭", "Esc Close"),
            Some(OverlayFooterAction::Close),
        )]
    } else if menu.kind == CompletionKind::Command {
        let select = t(lang, "↑↓ 选择 · ", "↑↓ Select · ");
        let close = t(lang, "Esc 关闭", "Esc Close");
        let required =
            title.width() + accept_label.width() + enter_hint.width() + close.width() + 10;
        if usize::from(area.width) < required {
            &[
                ("Tab", Some(OverlayFooterAction::AcceptCompletion)),
                (" · Enter · ", None),
                ("Esc", Some(OverlayFooterAction::Close)),
            ]
        } else if usize::from(area.width) < required + select.width() {
            &[
                (accept_label, Some(OverlayFooterAction::AcceptCompletion)),
                (" · ", None),
                (enter_hint, None),
                (" · ", None),
                (close, Some(OverlayFooterAction::Close)),
            ]
        } else {
            &[
                (select, None),
                (accept_label, Some(OverlayFooterAction::AcceptCompletion)),
                (" · ", None),
                (enter_hint, None),
                (" · ", None),
                (close, Some(OverlayFooterAction::Close)),
            ]
        }
    } else if narrow_hdr {
        &[
            ("Enter", Some(OverlayFooterAction::AcceptCompletion)),
            (" · ", None),
            ("Esc", Some(OverlayFooterAction::Close)),
        ]
    } else {
        &[
            (t(lang, "↑↓/点击 选择 · ", "↑↓/Click Select · "), None),
            (accept_label, Some(OverlayFooterAction::AcceptCompletion)),
            (" · ", None),
            (
                t(lang, "Esc 关闭", "Esc Close"),
                Some(OverlayFooterAction::Close),
            ),
        ]
    };
    let (hint_line, footer_actions) = build_right_hint_line(area, area.y, hint_segs, hover);
    hits.footer_actions = footer_actions;

    let p = theme::palette();
    frame.render_widget(super::ClearOverlay, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::faint())
        .title_top(Line::styled(title, theme::accent_bold()).left_aligned())
        .title_top(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if loading_empty {
        let msg = t(
            lang,
            " 正在后台扫描工作区文件，可继续输入过滤…",
            " Indexing workspace files in background… keep typing to filter",
        );
        let clipped = linebreak::clip(msg, inner.width);
        frame.render_widget(
            Paragraph::new(vec![Line::styled(clipped, theme::dim())]),
            inner,
        );
        return hits;
    }

    let mut lines = Vec::new();
    let max_w = usize::from(inner.width);
    let label_cap = match menu.kind {
        CompletionKind::File => 28,
        CompletionKind::Command => 26,
        CompletionKind::Skill => 24,
    };
    let visible_slice = &suggestions[start..start + visible];
    let col_label_w = visible_slice
        .iter()
        .map(|item| linebreak::clip(&item.label, label_cap).width())
        .max()
        .unwrap_or(14)
        .max(14)
        .min(max_w.saturating_sub(8).max(12));
    let show_cmd_badge = menu.kind == CompletionKind::Command && max_w >= col_label_w + 26;
    let cmd_badge_w = if show_cmd_badge {
        visible_slice
            .iter()
            .filter_map(|item| item.badge)
            .map(UnicodeWidthStr::width)
            .max()
            .unwrap_or(0)
    } else {
        0
    };

    for (row_offset, (idx, item)) in suggestions
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .enumerate()
    {
        if row_offset < usize::from(inner.height) {
            hits.items.push((
                Rect::new(inner.x, inner.y + row_offset as u16, inner.width, 1),
                idx,
            ));
        }
        let is_sel = idx == selected;
        let effective_label_cap = label_cap.min(col_label_w as u16);
        let clipped_label = linebreak::clip(&item.label, effective_label_cap);
        let pad_after_label = col_label_w.saturating_sub(clipped_label.width());
        let effective_badge = if menu.kind == CompletionKind::Command && !show_cmd_badge {
            None
        } else {
            item.badge
        };
        let badge_pad = if menu.kind == CompletionKind::Command && cmd_badge_w > 0 {
            let cur_w = effective_badge.map_or(0, UnicodeWidthStr::width);
            cmd_badge_w.saturating_sub(cur_w)
        } else {
            0
        };
        let badge_col_w = if menu.kind == CompletionKind::Command && cmd_badge_w > 0 {
            cmd_badge_w + 2
        } else {
            effective_badge.map_or(0, |b| b.width() + 1)
        };
        let desc_room = max_w.saturating_sub(col_label_w + 3 + badge_col_w);
        let desc = linebreak::clip(&item.description, desc_room as u16);

        if is_sel {
            let badge_segment = if menu.kind == CompletionKind::Command && cmd_badge_w > 0 {
                format!(
                    "{}{}  ",
                    effective_badge.unwrap_or(""),
                    " ".repeat(badge_pad),
                )
            } else {
                effective_badge.map(|b| format!("{b} ")).unwrap_or_default()
            };
            let row_text = format!(
                " {}{}  {badge_segment}{desc}",
                clipped_label,
                " ".repeat(pad_after_label),
            );
            let pad = max_w.saturating_sub(row_text.width());
            lines.push(Line::styled(
                format!("{row_text}{}", " ".repeat(pad)),
                theme::picked_bar(),
            ));
        } else {
            let label_style = match menu.kind {
                CompletionKind::File => theme::md_url(),
                CompletionKind::Skill | CompletionKind::Command => {
                    if item.accent_primary {
                        theme::accent()
                    } else {
                        theme::picked()
                    }
                }
            };
            let mut spans = vec![
                Span::raw(" "),
                Span::styled(clipped_label, label_style),
                Span::raw(" ".repeat(pad_after_label + 2)),
            ];
            if menu.kind == CompletionKind::Command && cmd_badge_w > 0 {
                if let Some(badge) = effective_badge {
                    spans.push(Span::styled(badge, theme::faint()));
                    spans.push(Span::raw(" ".repeat(badge_pad + 2)));
                } else {
                    spans.push(Span::raw(" ".repeat(cmd_badge_w + 2)));
                }
            } else if let Some(badge) = effective_badge {
                let badge_style = if item.accent_primary {
                    theme::accent_bold()
                } else {
                    theme::faint()
                };
                spans.push(Span::styled(badge, badge_style));
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled(desc, theme::dim()));
            lines.push(Line::from(spans));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
    hits
}
