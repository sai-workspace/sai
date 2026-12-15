//! 【终端】【预览操作栏】宽屏显示格式、快捷键与复制入口，窄屏优先保留模式切换。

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
    let start: usize = lead.iter().map(|s| s.content.width()).sum();
    let room = usize::from(width).saturating_sub(start);
    let (name, short) = match card.kind {
        Kind::Document => (t(lang, "Markdown · 全文", "Markdown · Message"), "MD"),
        Kind::Markdown => ("Markdown", "MD"),
        Kind::Math => ("LaTeX", "TeX"),
        Kind::Mermaid => ("Mermaid", "MMD"),
        Kind::Svg => ("SVG", "SVG"),
    };
    let block = card.id;
    let shortcut = if card.kind == Kind::Document {
        "F7"
    } else {
        "F6"
    };
    let preview = t(lang, " 预览 ", " Preview ");
    let source = t(lang, " 源码 ", " Source ");
    let copy = t(lang, " 复制源码 ", " Copy source ");
    let failed = t(lang, "预览失败", "Unavailable");
    let palette = theme::palette();
    let bg = palette.md_code_bg;
    let muted = theme::dim().bg(bg);
    let active = if bg == Color::Reset {
        theme::accent_bold().add_modifier(Modifier::UNDERLINED)
    } else {
        theme::accent_bold().bg(palette.row_focus_bg)
    };
    // 1. 从右侧预留按钮，宽度不足时只展示切换目标，禁用失败的预览入口
    let mut actions = Vec::new();
    let pair = preview.width() + source.width();
    if card.failed {
        actions.push((source, active, None));
    } else if room >= pair + short.width() + 3 {
        for (label, show) in [(preview, false), (source, true)] {
            let current = show == card.showing_source;
            actions.push((
                label,
                if current { active } else { muted },
                (!current).then_some(InlineAction::Preview {
                    block,
                    source: show,
                }),
            ));
        }
    } else {
        let label = if card.showing_source { preview } else { source };
        actions.push((
            label,
            active,
            Some(InlineAction::Preview {
                block,
                source: !card.showing_source,
            }),
        ));
    }
    let mut reserved: usize = actions.iter().map(|(label, _, _)| label.width()).sum();
    if room >= reserved + copy.width() + name.width() + 6 {
        actions.push((copy, muted, Some(InlineAction::CopySource { block })));
        reserved += copy.width();
    }
    let pad = usize::from(room >= 24);
    let left = room.saturating_sub(reserved + 2 * pad);
    let name = if name.width() + 2 <= left {
        name
    } else {
        short
    };
    let cycle = t(lang, "F6 · Shift+F6 下一块", "F6 · Shift+F6 Next");
    let tag = if card.failed {
        failed
    } else if focused && card.kind != Kind::Document && left >= name.width() + cycle.width() + 5 {
        cycle
    } else {
        shortcut
    };
    let with_tag = left >= name.width() + tag.width() + 5;
    // 2. 只在格式栏使用弱底色，复制区域不包含标签、按键说明或补齐空格
    let mut col = start;
    if left > 0 {
        spans.push(Span::raw(" ".repeat(pad)));
        col += pad;
        let label = crate::linebreak::clip(name, left.saturating_sub(1) as u16);
        col += label.width();
        let title = if focused {
            theme::accent_bold().add_modifier(Modifier::UNDERLINED)
        } else {
            theme::text()
        };
        spans.push(Span::styled(label, title.bg(bg)));
        if with_tag {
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
        let gap = (start + room).saturating_sub(pad + reserved + col);
        spans.push(Span::styled(" ".repeat(gap), muted));
        col += gap;
    }
    for (label, style, action) in actions {
        let end = col + label.width();
        if end > usize::from(width) {
            break;
        }
        spans.push(Span::styled(label, style));
        if let Some(action) = action {
            buttons.push(InlineButton {
                col_start: col as u16,
                col_end: end as u16,
                action,
            });
        }
        col = end;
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
