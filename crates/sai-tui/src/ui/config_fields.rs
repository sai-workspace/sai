//! 【配置面板】【字段渲染】按终端显示列分配名称、当前值和编辑区，密钥始终使用掩码。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Wrap};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::HoverTarget;
use super::overlay_hits::{KnowledgeManagerAction, KnowledgeManagerHits};
use crate::app::config_draft::{Draft, Kind};
use crate::app::config_editor::Action;
use crate::app::knowledge_manager::{KnowledgeManagerState, KnowledgeTab};
use crate::i18n::{UiLang, t};
use crate::{linebreak::clip, theme};

/// 【配置面板】【列表行】按 width 分配字段名 name、分组 group 与脱敏值 value，返回带选中态 selected 和值样式 style 的一行。
pub(super) fn row(
    name: &str,
    group: &str,
    value: &str,
    style: Style,
    selected: bool,
    width: u16,
) -> Line<'static> {
    // 1. 空间不足时先省略分组，再缩短长地址；给数值和布尔状态预留固定位置
    let available = width.saturating_sub(3);
    let show_group = name.width() + group.width() + value.width() + 2 <= usize::from(available)
        && !name.starts_with(group);
    let group = if show_group {
        format!("{group} ")
    } else {
        String::new()
    };
    let available = available.saturating_sub(group.width() as u16);
    let value = clip(
        value,
        available.saturating_sub(
            (name
                .width()
                .min(usize::from(available.saturating_mul(2) / 3))) as u16,
        ),
    );
    let name = clip(name, available.saturating_sub(value.width() as u16));
    let gap = usize::from(available).saturating_sub(name.width() + value.width()) + 1;
    let title = if selected {
        theme::accent_bold()
    } else {
        theme::text()
    };
    Line::from(vec![
        Span::styled(if selected { "› " } else { "  " }, title),
        Span::styled(name, title),
        Span::raw(" ".repeat(gap)),
        Span::styled(group, theme::faint()),
        Span::styled(value, style),
    ])
}

/// 【配置面板】【当前字段】由 mgr 和 lang 获取可展示的标题、说明及配置路径，无匹配时返回 None。
fn metadata(
    mgr: &KnowledgeManagerState,
    lang: UiLang,
) -> Option<(&'static str, &'static str, &'static str)> {
    match mgr.tab {
        KnowledgeTab::Jev => {
            let f = mgr
                .jev
                .editor
                .as_ref()
                .map(|e| e.field)
                .or_else(|| mgr.selected_jev_field())?;
            Some((
                f.label_styled(lang),
                f.description_styled(lang),
                f.json_path(),
            ))
        }
        KnowledgeTab::Web => {
            let f = mgr
                .web
                .editor
                .as_ref()
                .map(|e| e.field)
                .or_else(|| mgr.selected_web_field(lang))?;
            Some((
                f.label_styled(lang),
                f.description_styled(lang),
                f.json_path(),
            ))
        }
        _ => None,
    }
}

/// 【配置面板】【详情标题】按 mgr 和 lang 在 frame 的 title、path 两行显示分组信息，无返回值。
pub(super) fn details(
    frame: &mut Frame,
    title: Rect,
    path: Rect,
    mgr: &KnowledgeManagerState,
    lang: UiLang,
) {
    let Some((name, _, key)) = metadata(mgr, lang) else {
        return;
    };
    let value = match mgr.tab {
        KnowledgeTab::Jev => mgr
            .selected_jev_field()
            .map(|f| f.short_value_styled(&mgr.jev.config, lang)),
        KnowledgeTab::Web => mgr
            .selected_web_field(lang)
            .map(|f| f.short_value_styled(&mgr.web.config, lang)),
        _ => None,
    }
    .unwrap_or_default();
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(name, theme::accent_bold()),
            Span::raw("  "),
            Span::styled(
                clip(&value, title.width.saturating_sub(name.width() as u16 + 2)),
                theme::text(),
            ),
        ])),
        title,
    );
    frame.render_widget(
        Paragraph::new(Line::styled(clip(key, path.width), theme::dim())),
        path,
    );
}

/// 【配置面板】【编辑区】按 mgr 和 lang 在 frame 的 area 内绘制草稿，依据 hover 标出选项并登记 hits，返回光标坐标。
pub(super) fn editor(
    frame: &mut Frame,
    area: Rect,
    mgr: &KnowledgeManagerState,
    hover: &HoverTarget,
    hits: &mut KnowledgeManagerHits,
    lang: UiLang,
) -> Option<(u16, u16)> {
    let draft = mgr.config_draft()?;
    let (name, desc, key) = metadata(mgr, lang)?;
    let width = area.width.saturating_sub(2);
    let x = area.x + 1;
    // 1. 高度不足时只保留字段名和输入内容，避免框线或说明挤掉光标
    let header = Line::from(vec![
        Span::styled(name, theme::accent_bold()),
        Span::styled(format!("  {key}"), theme::dim()),
    ]);
    frame.render_widget(Paragraph::new(header), Rect::new(x, area.y, width, 1));
    let lines = area.height.saturating_sub(5).min(3);
    if lines > 0 {
        frame.render_widget(
            Paragraph::new(desc)
                .style(theme::dim())
                .wrap(Wrap { trim: false }),
            Rect::new(x, area.y + 1, width, lines),
        );
    }
    let mut inner = Rect::new(
        x,
        area.y + 1 + lines,
        width,
        area.height.saturating_sub(1 + lines),
    );
    if let Some(index) = draft.selected() {
        let count = usize::from(inner.height);
        let first = index
            .saturating_sub(count / 2)
            .min(draft.options.len().saturating_sub(count));
        for (slot, (i, value)) in draft
            .options
            .iter()
            .enumerate()
            .skip(first)
            .take(count)
            .enumerate()
        {
            let rect = Rect::new(inner.x, inner.y + slot as u16, inner.width, 1);
            let action = KnowledgeManagerAction::Config(Action::Pick(i));
            let label = if value.is_empty() {
                t(lang, "关闭", "Off")
            } else {
                value.as_str()
            };
            let style = if index == i {
                theme::accent_bold()
            } else if matches!(hover,HoverTarget::KnowledgeAction(a) if *a==action) {
                theme::accent()
            } else {
                theme::text()
            };
            let marker = if index == i { "› " } else { "  " };
            frame.render_widget(
                Paragraph::new(format!("{marker}{}", clip(label, width.saturating_sub(2))))
                    .style(style),
                rect,
            );
            hits.actions.push((rect, action));
        }
        return None;
    }
    // 2. 多行文本与方向键复用同一折行宽度，预留最后一列给行尾光标
    if inner.height >= 3 {
        if draft.kind != Kind::Multiline {
            inner.height = 3;
        }
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::accent());
        let rect = inner;
        inner = block.inner(rect);
        frame.render_widget(block, rect);
    }
    if inner.is_empty() {
        return None;
    }
    hits.config_width = inner.width.saturating_sub(1).max(1);
    if draft.kind != Kind::Multiline {
        return Some(single_line(frame, inner, draft));
    }
    let input = &draft.input;
    let lines = input.visual_lines(hits.config_width);
    let (row, col) = input.cursor_visual_in(&lines);
    let visible = usize::from(inner.height);
    let first = input.viewport_start(&lines, visible, row);
    let text: Vec<Line> = lines
        .iter()
        .skip(first)
        .take(visible)
        .map(|l| {
            Line::styled(
                input.text()[l.start..l.end].replace('\t', "    "),
                theme::text(),
            )
        })
        .collect();
    frame.render_widget(Paragraph::new(text), inner);
    Some((
        inner.x + col.min(inner.width - 1),
        inner.y + (row - first) as u16,
    ))
}

/// 【配置面板】【单行视口】在 frame 的 area 内以草稿 draft 的插入点为基准水平滚动，返回硬件光标位置。
fn single_line(frame: &mut Frame, area: Rect, draft: &Draft) -> (u16, u16) {
    let secret = draft.kind == Kind::Secret;
    let input = &draft.input;
    let before = input.text_before_cursor();
    let mut start = before.len();
    let mut col = 0;
    for (idx, g) in before.grapheme_indices(true).rev() {
        let w = if secret { 1 } else { g.width() };
        if col + w >= usize::from(area.width) {
            break;
        }
        col += w;
        start = idx;
    }
    let rest = &input.text()[start..];
    let style = if draft.replace {
        theme::text().add_modifier(Modifier::REVERSED)
    } else {
        theme::text()
    };
    if secret {
        let count = rest.graphemes(true).take(usize::from(area.width)).count();
        frame.render_widget(Paragraph::new("*".repeat(count)).style(style), area);
    } else {
        frame.render_widget(Paragraph::new(rest).style(style), area);
    }
    (area.x + col as u16, area.y)
}
