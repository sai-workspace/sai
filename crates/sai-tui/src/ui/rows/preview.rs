//! 【终端】【预览操作栏】左侧固定预览、源码、复制入口，剩余空间展示格式与快捷键。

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
    // 1. 每个字母连同前置空格共占两列，预览失败时保留位置但禁用切换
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
    // 2. 格式和快捷键紧随操作区，窄屏先省略快捷键，再裁剪格式名称
    let room = width.saturating_sub(col + 2);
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
        let cycle = t(lang, "F6 · Shift+F6 下一块", "F6 · Shift+F6 Next");
        let tag = if card.failed {
            t(lang, "预览失败", "Unavailable")
        } else if card.kind == Kind::Document {
            "F7"
        } else if focused && room >= name.width() + cycle.width() + 3 {
            cycle
        } else {
            "F6"
        };
        let title = if focused {
            theme::accent_bold().add_modifier(Modifier::UNDERLINED)
        } else {
            theme::text()
        };
        spans.push(Span::styled("  ", muted));
        let label = crate::linebreak::clip(name, room as u16);
        col += 2 + label.width();
        spans.push(Span::styled(label, title.bg(bg)));
        if col + tag.width() + 3 <= width {
            spans.push(Span::styled(
                format!(" · {tag}"),
                if card.failed {
                    theme::warn().bg(bg)
                } else {
                    muted
                },
            ));
            col += 3 + tag.width();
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
