//! 【终端】【预览操作栏】在格式标签右侧紧邻显示预览、源码和复制入口。

use super::{InlineAction, InlineButton, RenderRow, RowAction, RowCopyMeta};
use crate::i18n::{UiLang, t};
use crate::markdown::preview::{Card, Kind};
use crate::theme;
use ratatui::style::{Color, Modifier};
use ratatui::text::Span;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone)]
pub(crate) struct Target {
    pub entry: u64,
    pub block: usize,
    pub start: usize,
    pub end: usize,
    pub source: Arc<str>,
    pub showing_source: bool,
    pub failed: bool,
}

impl Target {
    /// 【终端】【定位预览】用 entry 和正文起始行 base 将 card 的局部行号转换为时间线行号。
    pub(super) fn new(entry: u64, base: usize, card: &Card) -> Self {
        Self {
            entry,
            block: card.id,
            start: base + card.row,
            end: base + card.end,
            source: Arc::clone(&card.source),
            showing_source: card.showing_source,
            failed: card.failed,
        }
    }
}

/// 【终端】【格式栏】按 width、语言 lang 和正文前缀 lead 排版 entry 中的 card，返回带精确列范围的装饰行。
pub(super) fn header(
    entry: u64,
    card: &Card,
    lead: &[Span<'static>],
    width: u16,
    lang: UiLang,
    focused: bool,
) -> RenderRow {
    let mut spans = lead.to_vec();
    let mut buttons = Vec::new();
    let mut col: usize = lead.iter().map(|s| s.content.width()).sum();
    let width = usize::from(width);
    let block = card.id;
    let palette = theme::palette();
    let bg = palette.md_code_bg;
    let muted = theme::dim().bg(bg);
    let active = if bg == Color::Reset {
        theme::accent_bold().add_modifier(Modifier::UNDERLINED)
    } else {
        theme::accent_bold().bg(palette.row_focus_bg)
    };
    // 1. 先为三个操作留足空间，长语言标签按剩余列宽裁剪
    let source = card.showing_source;
    let actions = [
        (
            " P",
            !source,
            InlineAction::Preview {
                block,
                source: false,
            },
        ),
        (
            " S",
            source,
            InlineAction::Preview {
                block,
                source: true,
            },
        ),
        (" C", false, InlineAction::CopySource { block }),
    ];
    let actions_width: usize = actions.iter().map(|(label, _, _)| label.width()).sum();
    let room = width.saturating_sub(col + actions_width + 2);
    if room > 0 {
        let name = match &card.kind {
            Kind::Document => t(lang, "Markdown · 全文", "Markdown · Message"),
            Kind::Code(language) if language.is_empty() => t(lang, "代码", "Code"),
            Kind::Code(language) => language.as_str(),
            Kind::Markdown => "Markdown",
            Kind::Math => "LaTeX",
            Kind::Mermaid => "Mermaid",
            Kind::Svg => "SVG",
        };
        let title = if focused {
            theme::accent_bold().add_modifier(Modifier::UNDERLINED)
        } else {
            theme::text()
        };
        let label = crate::linebreak::clip(name, room as u16);
        col += 2 + label.width();
        spans.push(Span::styled(" ", muted));
        spans.push(Span::styled(label, title.bg(bg)));
        spans.push(Span::styled(" ", muted));
    }
    // 2. 从标签结束列开始登记热区，预览失败时保留位置但禁用切换
    for (label, current, action) in actions {
        let end = col + label.width();
        if end > width {
            break;
        }
        let disabled = card.failed && matches!(action, InlineAction::Preview { .. });
        let style = if current {
            active
        } else if disabled {
            theme::faint().bg(bg)
        } else {
            muted
        };
        spans.push(Span::styled(label, style));
        if !current && !disabled {
            buttons.push(InlineButton {
                col_start: col as u16,
                col_end: end as u16,
                action,
            });
        }
        col = end;
    }
    if card.failed {
        let tag = t(lang, " · 预览失败", " · Unavailable");
        if col + tag.width() <= width {
            spans.push(Span::styled(tag, theme::warn().bg(bg)));
            col += tag.width();
        }
    }
    if col < width {
        spans.push(Span::styled(" ".repeat(width - col), muted));
    }
    RenderRow {
        entry_id: entry,
        spans,
        links: Vec::new(),
        buttons,
        action: RowAction::None,
        copy_meta: RowCopyMeta::decorative_line(0),
    }
}
