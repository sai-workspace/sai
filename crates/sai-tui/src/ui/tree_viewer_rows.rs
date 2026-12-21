//! 【界面层】【分支树单行渲染】绘制普通会话节点行与折叠工具过程分组行，
//! 共用树状连接线、激活路径标记、分叉计数与宽度裁剪逻辑。

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::acp::{SessionTreeNode, SessionTreeNodeKind};
use crate::app::tree_viewer::{TreeToolGroup, VisibleTreeRow};
use crate::i18n::{self, UiLang};
use crate::linebreak;
use crate::theme;

pub(super) fn render_tree_row(
    node: &SessionTreeNode,
    row_meta: &VisibleTreeRow,
    selected: bool,
    width: u16,
    focus_bg: ratatui::style::Color,
    lang: crate::i18n::UiLang,
) -> Line<'static> {
    let row_bg = if selected {
        Style::new().bg(focus_bg)
    } else {
        Style::new()
    };
    let marker_style = if node.is_active_leaf {
        theme::good().patch(row_bg).add_modifier(Modifier::BOLD)
    } else if node.on_active_path {
        theme::accent().patch(row_bg)
    } else {
        theme::faint().patch(row_bg)
    };
    let marker = if node.is_active_leaf {
        "● "
    } else if node.on_active_path {
        "• "
    } else {
        "○ "
    };

    let kind_style = match node.kind {
        SessionTreeNodeKind::Root => theme::accent().patch(row_bg),
        SessionTreeNodeKind::User => theme::text().add_modifier(Modifier::BOLD).patch(row_bg),
        SessionTreeNodeKind::Assistant => theme::model().patch(row_bg),
        SessionTreeNodeKind::Compaction | SessionTreeNodeKind::Goal => theme::warn().patch(row_bg),
        _ => theme::dim().patch(row_bg),
    };

    let mut spans: Vec<Span<'static>> = Vec::with_capacity(8);
    let mut used = 0usize;
    let max_w = usize::from(width);

    let pointer = if selected { "▸" } else { " " };
    spans.push(Span::styled(pointer, theme::accent_bold().patch(row_bg)));
    used += 1;

    if !row_meta.tree_prefix.is_empty() {
        let max_prefix = max_w / 3;
        let shown_prefix = linebreak::clip(&row_meta.tree_prefix, max_prefix.max(4) as u16);
        used += shown_prefix.width();
        spans.push(Span::styled(shown_prefix, theme::faint().patch(row_bg)));
    }

    spans.push(Span::styled(marker, marker_style));
    used += marker.width();

    let badge = format!("[{}]", node.kind.badge());
    spans.push(Span::styled(badge.clone(), kind_style));
    used += badge.width();

    if node.id != "root" && used + 10 < max_w {
        let id_str = format!(" {}", node.short_id);
        used += id_str.width();
        spans.push(Span::styled(id_str, theme::faint().patch(row_bg)));
    }

    let mut tail_spans: Vec<Span<'static>> = Vec::new();
    let mut tail_w = 0usize;
    if node.is_active_leaf {
        let tag = crate::i18n::t(lang, " [当前]", " [Head]");
        tail_w += tag.width();
        tail_spans.push(Span::styled(tag, theme::good().patch(row_bg)));
    }
    if node.child_count > 1 {
        let fork_tag = if crate::i18n::is_en(lang) {
            format!(" +{}br", node.child_count)
        } else {
            format!(" +{}支", node.child_count)
        };
        tail_w += fork_tag.width();
        tail_spans.push(Span::styled(fork_tag, theme::warn().patch(row_bg)));
    }

    let room = max_w.saturating_sub(used + tail_w + 1);
    if room >= 3 && !node.summary.is_empty() {
        spans.push(Span::styled(" ", row_bg));
        let clipped = linebreak::clip(&node.summary, room as u16);
        let text_style = if selected {
            theme::text().add_modifier(Modifier::BOLD).patch(row_bg)
        } else if node.on_active_path {
            theme::text().patch(row_bg)
        } else {
            theme::dim().patch(row_bg)
        };
        used += 1 + clipped.width();
        spans.push(Span::styled(clipped, text_style));
    }

    spans.extend(tail_spans);
    used += tail_w;

    if selected && used < max_w {
        spans.push(Span::styled(" ".repeat(max_w - used), row_bg));
    }
    Line::from(spans)
}


pub(super) fn render_tool_group_row(
    nodes: &[SessionTreeNode],
    group: &TreeToolGroup,
    row_meta: &VisibleTreeRow,
    selected: bool,
    width: u16,
    focus_bg: Color,
    lang: UiLang,
) -> Line<'static> {
    let row_bg = if selected {
        Style::new().bg(focus_bg)
    } else {
        Style::new()
    };
    let active_leaf = group.node_indices.iter().any(|&idx| {
        nodes.get(idx).is_some_and(|node| node.is_active_leaf)
    });
    let on_active_path = group.node_indices.iter().any(|&idx| {
        nodes.get(idx).is_some_and(|node| node.on_active_path)
    });
    let marker_style = if active_leaf {
        theme::good().patch(row_bg).add_modifier(Modifier::BOLD)
    } else if on_active_path {
        theme::accent().patch(row_bg)
    } else {
        theme::faint().patch(row_bg)
    };
    let marker = if active_leaf {
        "● "
    } else if on_active_path {
        "• "
    } else {
        "○ "
    };

    let mut spans: Vec<Span<'static>> = Vec::with_capacity(9);
    let mut used = 0usize;
    let max_w = usize::from(width);

    let pointer = if selected { "▸" } else { " " };
    spans.push(Span::styled(pointer, theme::accent_bold().patch(row_bg)));
    used += 1;

    if !row_meta.tree_prefix.is_empty() {
        let max_prefix = max_w / 3;
        let shown_prefix = linebreak::clip(&row_meta.tree_prefix, max_prefix.max(4) as u16);
        used += shown_prefix.width();
        spans.push(Span::styled(shown_prefix, theme::faint().patch(row_bg)));
    }

    spans.push(Span::styled(marker, marker_style));
    used += marker.width();

    let toggle = if group.expanded { "▾ " } else { "▸ " };
    spans.push(Span::styled(toggle, theme::accent().patch(row_bg)));
    used += toggle.width();

    let badge = if i18n::is_en(lang) {
        format!("[Tools×{}]", group.node_indices.len())
    } else {
        format!("[工具×{}]", group.node_indices.len())
    };
    spans.push(Span::styled(
        badge.clone(),
        theme::warn().patch(row_bg),
    ));
    used += badge.width();

    let mut tail_spans: Vec<Span<'static>> = Vec::new();
    let mut tail_w = 0usize;
    if active_leaf {
        let tag = i18n::t(lang, " [当前]", " [Head]");
        tail_w += tag.width();
        tail_spans.push(Span::styled(tag, theme::good().patch(row_bg)));
    }

    let room = max_w.saturating_sub(used + tail_w + 1);
    if room >= 3 {
        spans.push(Span::styled(" ", row_bg));
        let summary = linebreak::clip(&group.summary, room as u16);
        let text_style = if selected {
            theme::text().add_modifier(Modifier::BOLD).patch(row_bg)
        } else if on_active_path {
            theme::text().patch(row_bg)
        } else {
            theme::dim().patch(row_bg)
        };
        used += 1 + summary.width();
        spans.push(Span::styled(summary, text_style));
    }
    spans.extend(tail_spans);
    used += tail_w;
    if selected && used < max_w {
        spans.push(Span::styled(" ".repeat(max_w - used), row_bg));
    }
    Line::from(spans)
}
