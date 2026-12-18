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
    pub visible: std::ops::Range<u16>,
    kind: Kind,
    lead_len: usize,
    focused: bool,
}

impl Target {
    /// 【终端】【定位预览】根据消息 entry、起始行 base、卡片 card、前缀长度 lead_len 和焦点 focused 返回预览目标。
    pub(super) fn new(
        entry: u64,
        base: usize,
        card: &Card,
        lead_len: usize,
        focused: bool,
    ) -> Self {
        Self {
            visible: 0..0,
            kind: card.kind.clone(),
            lead_len,
            focused,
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

/// 【终端】【悬停预览】按 scroll 和 area 映射 built 的可见行，依据 view 和 enabled 只重绘鼠标所在块的标题，宽度为 width。
pub(in crate::ui) fn place_headers(
    built: &mut super::BuiltBody,
    scroll: usize,
    area: ratatui::layout::Rect,
    width: u16,
    view: &crate::ui::ViewState<'_>,
    enabled: bool,
) {
    use crate::ui::HoverTarget;
    let y = match view.hover {
        HoverTarget::PreviewRow(row)
        | HoverTarget::BodyLink { row, .. }
        | HoverTarget::InlineButton { row, .. }
            if enabled =>
        {
            Some(*row)
        }
        _ => None,
    };
    // 1. 全文操作只在标题行显示，独立块覆盖标题和正文，避免同时出现两组按钮
    for target in &mut built.previews {
        let screen =
            |row: usize| area.y + row.saturating_sub(scroll).min(usize::from(area.height)) as u16;
        let end = if target.kind == Kind::Document && !target.showing_source {
            target.start + 1
        } else {
            target.end
        };
        target.visible = screen(target.start)..screen(end);
        if target.start >= scroll && y.is_some_and(|y| target.visible.contains(&y)) {
            let row = &mut built.rows[target.start];
            *row = header(
                target,
                &row.spans[..target.lead_len],
                width,
                view.tool_labels,
                true,
            );
        }
    }
}

/// 【终端】【格式栏】按 width、语言 lang 和正文前缀 lead 排版 card，返回装饰行，仅 hovered 时登记按钮。
pub(super) fn header(
    card: &Target,
    lead: &[Span<'static>],
    width: u16,
    lang: UiLang,
    hovered: bool,
) -> RenderRow {
    let mut spans = lead.to_vec();
    let mut buttons = Vec::new();
    let mut col: usize = lead.iter().map(|s| s.content.width()).sum();
    let width = usize::from(width);
    let block = card.block;
    let palette = theme::palette();
    let is_doc_divider = card.kind == Kind::Document && !card.showing_source;
    let bg = if is_doc_divider {
        Color::Reset
    } else {
        palette.md_code_bg
    };
    let muted = theme::dim().bg(bg);
    let active = if bg == Color::Reset {
        theme::accent_bold().add_modifier(Modifier::UNDERLINED)
    } else {
        theme::accent_bold().bg(palette.row_focus_bg)
    };
    // 1. 先为三个操作留足空间，长语言标签按剩余列宽裁剪
    let source = card.showing_source;
    let available = width.saturating_sub(col);
    let preview = t(lang, " 预览", " Preview");
    let raw = t(lang, " 源码", " Source");
    let mut copy = t(lang, " 复制源码", " Copy source");
    if preview.width() + raw.width() + copy.width() + 6 > available {
        copy = t(lang, " 复制", " Copy");
    }

    // 1.1 【终端】【正文分割线】全文消息以半屏细线分隔上文，悬停时分割线左侧切换为预览操作栏
    if card.kind == Kind::Document {
        let rule_style = if card.focused {
            theme::accent().bg(bg)
        } else {
            theme::faint().bg(bg)
        };
        let rule_end = col + (available / 2).max(1);
        if hovered {
            let doc_actions = [
                (
                    preview.trim_start(),
                    !source,
                    InlineAction::Preview {
                        block,
                        source: false,
                    },
                ),
                (
                    raw.trim_start(),
                    source,
                    InlineAction::Preview {
                        block,
                        source: true,
                    },
                ),
                (copy.trim_start(), false, InlineAction::CopySource { block }),
            ];
            let mut first = true;
            for (label, current, action) in doc_actions {
                let sep = usize::from(!first);
                let end = col + sep + label.width();
                if end > width {
                    break;
                }
                if !first {
                    spans.push(Span::styled(" ", muted));
                    col += 1;
                }
                let style = if current { active } else { muted };
                spans.push(Span::styled(label, style));
                if !current {
                    buttons.push(InlineButton {
                        col_start: col as u16,
                        col_end: end as u16,
                        action,
                    });
                }
                col = end;
                first = false;
            }
            if col + 1 < rule_end {
                spans.push(Span::styled(" ", muted));
                col += 1;
                spans.push(Span::styled("─".repeat(rule_end - col), rule_style));
                col = rule_end;
            }
        } else if col < rule_end {
            spans.push(Span::styled("─".repeat(rule_end - col), rule_style));
            col = rule_end;
        }
        if bg != Color::Reset && col < width {
            spans.push(Span::styled(" ".repeat(width - col), muted));
        }
        return RenderRow {
            entry_id: card.entry,
            spans,
            links: Vec::new(),
            buttons,
            action: RowAction::None,
            copy_meta: RowCopyMeta::decorative_line(0),
        };
    }
    let actions = [
        (
            preview,
            !source,
            InlineAction::Preview {
                block,
                source: false,
            },
        ),
        (
            raw,
            source,
            InlineAction::Preview {
                block,
                source: true,
            },
        ),
        (copy, false, InlineAction::CopySource { block }),
    ];
    let actions = actions.into_iter().filter(|(_, current, _)| {
        hovered && (available >= preview.width() + raw.width() + copy.width() || !current)
    });
    let actions_width: usize = actions.clone().map(|(label, _, _)| label.width()).sum();
    let room = width.saturating_sub(col + actions_width + 2);
    if room > 0 {
        let name = match &card.kind {
            Kind::Document => unreachable!(),
            Kind::Code(language) if language.is_empty() => t(lang, "代码", "Code"),
            Kind::Code(language) => language.as_str(),
            Kind::Markdown => "Markdown",
            Kind::Math => "LaTeX",
            Kind::Mermaid => "Mermaid",
            Kind::Svg => "SVG",
        };
        let title = if card.focused {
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
        entry_id: card.entry,
        spans,
        links: Vec::new(),
        buttons,
        action: RowAction::None,
        copy_meta: RowCopyMeta::decorative_line(0),
    }
}
