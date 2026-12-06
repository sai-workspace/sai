//! 输入框上方悬浮补全菜单渲染模块。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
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
/// - `hover`: 当前悬停目标（用于顶部提示按钮前景高亮）
///
/// 返回:
/// - 补全菜单外框及各可见候选项的鼠标热区
pub fn draw_completion_menu(
    frame: &mut Frame,
    input_frame: Rect,
    menu: &CompletionMenu,
    selected: usize,
    hover: &HoverTarget,
    lang: crate::i18n::UiLang,
) -> CompletionHits {
    use crate::i18n::{is_en, t};
    let suggestions = &menu.items;
    if suggestions.is_empty() || input_frame.y < 3 {
        return CompletionHits::default();
    }
    let max_visible = usize::from(input_frame.y.saturating_sub(2)).min(8);
    if max_visible == 0 {
        return CompletionHits::default();
    }
    let visible = suggestions.len().min(max_visible);
    let height = visible as u16 + 2;
    let y = input_frame.y.saturating_sub(height);
    let area = Rect::new(input_frame.x, y, input_frame.width, height);
    let mut hits = CompletionHits {
        area,
        items: Vec::with_capacity(visible),
        footer_actions: Vec::new(),
    };

    let (title, accept_label) = match menu.kind {
        CompletionKind::Command => (
            if is_en(lang) {
                format!(" Commands ({}) ", suggestions.len())
            } else {
                format!(" 命令 ({}) ", suggestions.len())
            },
            t(lang, "Enter 执行", "Enter Run"),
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
            (title, t(lang, "Enter 插入", "Enter Insert"))
        }
        CompletionKind::File => (
            if is_en(lang) {
                format!(" Workspace Files ({}) ", suggestions.len())
            } else {
                format!(" 工作区文件 ({}) ", suggestions.len())
            },
            t(lang, "Enter 插入", "Enter Insert"),
        ),
    };
    let narrow_hdr = usize::from(area.width) < title.width() + 42;
    let hint_segs: &[(&str, Option<OverlayFooterAction>)] = if narrow_hdr {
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
            (t(lang, "Esc 关闭", "Esc Close"), Some(OverlayFooterAction::Close)),
        ]
    };
    let (hint_line, footer_actions) = build_right_hint_line(area, area.y, hint_segs, hover);
    hits.footer_actions = footer_actions;

    let p = theme::palette();
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::faint())
        .title_top(Line::styled(title, theme::accent_bold()).left_aligned())
        .title_top(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let start = if selected >= visible {
        selected + 1 - visible
    } else {
        0
    };
    let mut lines = Vec::new();
    let max_w = usize::from(inner.width);
    let label_cap = match menu.kind {
        CompletionKind::File => 28,
        CompletionKind::Command | CompletionKind::Skill => 24,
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
        let clipped_label = linebreak::clip(&item.label, label_cap);
        let label_w = clipped_label.width().max(16);
        let pad_after_label = label_w.saturating_sub(clipped_label.width());
        let badge_w = item.badge.map_or(0, |b| b.width() + 1);
        let desc_room = max_w.saturating_sub(label_w + 4 + badge_w);
        let desc = linebreak::clip(&item.description, desc_room as u16);
        let badge_prefix = item
            .badge
            .map(|b| format!("{b} "))
            .unwrap_or_default();
        let row_text = format!(
            " {}{}  {badge_prefix}{desc}",
            clipped_label,
            " ".repeat(pad_after_label),
        );

        if is_sel {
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
            if let Some(badge) = item.badge {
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
