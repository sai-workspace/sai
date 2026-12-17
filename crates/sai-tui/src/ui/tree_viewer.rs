//! 【界面层】【`/tree` 全屏离屏交互分支树视图】渲染顶部会话概要栏、过滤/搜索控制条、
//! 左侧树状分支列表（带激活路径高亮、分支点计数与可拖拽滚动条）及右侧 Markdown 详情预览与操作条。

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::acp::{SessionTreeNode, SessionTreeNodeKind};
use crate::app::tree_viewer::{TreeFilterMode, TreeViewerState, VisibleTreeRow};
use crate::linebreak;
use crate::term_image::{self, ImagePlacement};
use crate::theme;
use crate::transcript::short_id;

use super::HoverTarget;
use super::overlay_hits::{TreeViewerAction, TreeViewerHits};
use super::prompt_viewer_doc::md_line_to_ratatui_line;
use super::pulse_line::draw_scrollbar_styled;

/// 宽屏左右双栏布局切换阈值。
const WIDE_SPLIT_THRESHOLD: u16 = 88;

/// 计算右侧详情预览区的实际 Markdown 正文列宽（供渲染前预览缓存复用）。
///
/// 参数:
/// - `full`: 当前终端整帧画布区域
///
/// 返回:
/// - 预览区可用列宽
pub fn compute_preview_text_width(full: Rect) -> u16 {
    if full.width < WIDE_SPLIT_THRESHOLD {
        return full.width.saturating_sub(6).max(16);
    }
    let inner_w = full.width.saturating_sub(2);
    let right_w = inner_w.saturating_sub(inner_w / 2);
    right_w.saturating_sub(5).max(16)
}

/// 【界面层】【绘制 `/tree` 全屏交互分支树视图】独占整帧画布并输出鼠标热区、搜索硬件光标及原生公式/图片放置列表。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `full`: 终端整帧画布区域
/// - `state`: `/tree` 离屏交互状态快照
/// - `hover`: 当前鼠标悬停目标
/// - `toast`: 可选底栏短暂反馈提示
///
/// 返回:
/// - `(鼠标热区与双栏滚动元数据, 搜索模式光标坐标, 可见原生公式/图片放置列表)`
pub fn draw(
    frame: &mut Frame,
    full: Rect,
    state: &TreeViewerState,
    hover: &HoverTarget,
    toast: Option<(&str, bool)>,
    lang: crate::i18n::UiLang,
) -> (TreeViewerHits, Option<(u16, u16)>, Vec<ImagePlacement>) {
    let p = theme::palette();
    if full.width < 18 || full.height < 7 {
        return (TreeViewerHits::default(), None, Vec::new());
    }

    // 1. 铺设独立离屏背景，完全隔绝下层对话与侧边栏
    frame.render_widget(Clear, full);
    frame.render_widget(Block::default().style(Style::new().bg(p.background)), full);

    let outer = Rect::new(
        full.x.saturating_add(1),
        full.y,
        full.width.saturating_sub(2).max(1),
        full.height,
    );
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(outer);

    let mut hits = TreeViewerHits::default();

    // 2. 顶部会话分支树标题行与统计信息
    draw_header_row(frame, rows[0], state, hover, &mut hits, lang);

    // 3. 过滤模式芯片与搜索控制条
    let cursor_pos = draw_control_bar(frame, rows[1], state, hover, &mut hits, lang);

    // 4. 分隔细线
    let sep = "─".repeat(usize::from(rows[2].width));
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(sep, theme::faint()))),
        rows[2],
    );

    // 5. 主体内容区：宽屏左右双栏（左树右详），窄屏单栏树列表 + 顶部快捷操作条
    let mut image_placements = Vec::new();
    if rows[3].width >= WIDE_SPLIT_THRESHOLD {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(rows[3]);
        draw_tree_list_pane(frame, cols[0], state, &mut hits, lang);
        image_placements = draw_preview_pane(frame, cols[1], state, hover, &mut hits, lang);
    } else {
        draw_narrow_body(frame, rows[3], state, hover, &mut hits, lang);
    }

    // 6. 底栏快捷键提示与 Toast 反馈
    draw_footer_bar(frame, rows[4], state, toast, lang);

    (hits, cursor_pos, image_placements)
}

fn draw_header_row(
    frame: &mut Frame,
    area: Rect,
    state: &TreeViewerState,
    hover: &HoverTarget,
    hits: &mut TreeViewerHits,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::{is_en, t};
    let p = theme::palette();
    let snap = &state.snapshot;
    let active_label = snap
        .active_leaf_id
        .as_deref()
        .map(|id| format!("#{}", short_id(id)))
        .unwrap_or_else(|| "root".into());
    let visible_total = snap.nodes.len();
    let title_snippet = if snap.session_title.is_empty() {
        String::new()
    } else {
        format!(" · {}", linebreak::clip(&snap.session_title, 28))
    };

    let mut spans = vec![
        Span::styled(
            t(lang, " 会话分支树 ", " Session Tree "),
            Style::new()
                .fg(p.on_accent)
                .bg(p.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            format!("#{}", short_id(&snap.session_id)),
            theme::text().add_modifier(Modifier::BOLD),
        ),
        Span::styled(title_snippet, theme::dim()),
        Span::styled(t(lang, "  当前: ", "  Head: "), theme::faint()),
        Span::styled(active_label, theme::good()),
        Span::styled(
            if is_en(lang) {
                format!(" · {visible_total} nodes · {} branches", snap.branch_count)
            } else {
                format!(" · {visible_total} 节点 · {} 分支", snap.branch_count)
            },
            theme::dim(),
        ),
    ];

    // 右侧动作按钮：[r 刷新] [× 关闭]
    let close_text = t(lang, "[× 关闭]", "[× Close]");
    let refresh_text = t(lang, "[r 刷新]", "[r Refresh]");
    let right_w = refresh_text.width() + 1 + close_text.width();
    let left_w: usize = spans.iter().map(|s| s.content.width()).sum();
    let avail = usize::from(area.width);
    if left_w + right_w + 2 <= avail {
        let pad = avail - left_w - right_w;
        spans.push(Span::raw(" ".repeat(pad)));
        let refresh_x = area.x + (left_w + pad) as u16;
        let close_x = refresh_x + refresh_text.width() as u16 + 1;
        spans.push(action_span(
            refresh_text,
            TreeViewerAction::Refresh,
            hover,
            theme::dim(),
        ));
        spans.push(Span::raw(" "));
        spans.push(action_span(
            close_text,
            TreeViewerAction::Close,
            hover,
            theme::dim(),
        ));
        hits.actions.push((
            Rect::new(refresh_x, area.y, refresh_text.width() as u16, 1),
            TreeViewerAction::Refresh,
        ));
        hits.actions.push((
            Rect::new(close_x, area.y, close_text.width() as u16, 1),
            TreeViewerAction::Close,
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_control_bar(
    frame: &mut Frame,
    area: Rect,
    state: &TreeViewerState,
    hover: &HoverTarget,
    hits: &mut TreeViewerHits,
    lang: crate::i18n::UiLang,
) -> Option<(u16, u16)> {
    use crate::i18n::{is_en, t};
    let p = theme::palette();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cursor_x = area.x;

    for (idx, mode) in TreeFilterMode::ALL.iter().enumerate() {
        let active = state.filter == *mode;
        let label = format!(" {} {} ", idx + 1, mode.label_styled(lang));
        let w = label.width() as u16;
        let is_hover = matches!(
            hover,
            HoverTarget::TreeAction(TreeViewerAction::SelectFilter(m)) if *m == *mode
        );
        let style = if active {
            Style::new()
                .fg(p.on_accent)
                .bg(p.accent)
                .add_modifier(Modifier::BOLD)
        } else if is_hover {
            theme::accent().bg(p.row_focus_bg)
        } else {
            theme::dim()
        };
        if cursor_x + w <= area.right() {
            spans.push(Span::styled(label, style));
            hits.actions.push((
                Rect::new(cursor_x, area.y, w, 1),
                TreeViewerAction::SelectFilter(*mode),
            ));
            cursor_x = cursor_x.saturating_add(w);
            if cursor_x < area.right() {
                spans.push(Span::raw(" "));
                cursor_x = cursor_x.saturating_add(1);
            }
        }
    }

    // 定位当前激活叶快捷芯片
    let focus_label = t(lang, "[a 定位当前]", "[a Focus Active]");
    let focus_w = focus_label.width() as u16;
    if cursor_x + focus_w < area.right() {
        spans.push(action_span(
            focus_label,
            TreeViewerAction::FocusActive,
            hover,
            theme::accent(),
        ));
        hits.actions.push((
            Rect::new(cursor_x, area.y, focus_w, 1),
            TreeViewerAction::FocusActive,
        ));
        cursor_x = cursor_x.saturating_add(focus_w);
        spans.push(Span::raw("  "));
        cursor_x = cursor_x.saturating_add(2);
    }

    // 搜索框芯片与实时硬件光标定位
    let mut hardware_cursor = None;
    let search_prefix = if state.search_mode {
        t(lang, "搜索: ", "Search: ")
    } else if !state.search_query.is_empty() {
        t(lang, "筛选: ", "Filter: ")
    } else {
        t(lang, "[/ 搜索]", "[/ Search]")
    };
    let search_start_x = cursor_x;
    if state.search_mode || !state.search_query.is_empty() {
        let max_q = area
            .right()
            .saturating_sub(cursor_x + search_prefix.width() as u16 + 10);
        let shown_q = linebreak::clip(&state.search_query, max_q.max(4));
        let style = if state.search_mode {
            theme::accent_bold()
        } else {
            theme::text()
        };
        spans.push(Span::styled(search_prefix, theme::accent()));
        spans.push(Span::styled(shown_q.clone(), style));
        let end_x = cursor_x + (search_prefix.width() + shown_q.width()) as u16;
        if state.search_mode && end_x < area.right() {
            hardware_cursor = Some((end_x, area.y));
        }
        let match_info = if is_en(lang) {
            format!(" ({})", state.visible_rows.len())
        } else {
            format!(" ({} 项)", state.visible_rows.len())
        };
        spans.push(Span::styled(match_info, theme::faint()));
        let hit_w = area.right().saturating_sub(search_start_x);
        if hit_w > 0 {
            hits.actions.push((
                Rect::new(search_start_x, area.y, hit_w, 1),
                TreeViewerAction::ToggleSearch,
            ));
        }
    } else if cursor_x + search_prefix.width() as u16 <= area.right() {
        let w = search_prefix.width() as u16;
        spans.push(action_span(
            search_prefix,
            TreeViewerAction::ToggleSearch,
            hover,
            theme::dim(),
        ));
        hits.actions.push((
            Rect::new(cursor_x, area.y, w, 1),
            TreeViewerAction::ToggleSearch,
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    hardware_cursor
}

fn draw_tree_list_pane(
    frame: &mut Frame,
    area: Rect,
    state: &TreeViewerState,
    hits: &mut TreeViewerHits,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::{is_en, t};
    let p = theme::palette();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::faint())
        .title(Span::styled(
            if is_en(lang) {
                format!(" Branches ({}) ", state.visible_rows.len())
            } else {
                format!(" 分支树 ({}) ", state.visible_rows.len())
            },
            theme::dim(),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 4 || inner.height == 0 {
        return;
    }

    let visible_rows = usize::from(inner.height);
    let total = state.visible_rows.len();
    let max_scroll = total.saturating_sub(visible_rows);
    let scroll = state.list_scroll.min(max_scroll);

    let show_bar = max_scroll > 0 && inner.width > 4;
    let content_w = if show_bar {
        inner.width.saturating_sub(2)
    } else {
        inner.width
    };
    let list_area = Rect::new(inner.x, inner.y, content_w, inner.height);
    hits.list_area = list_area;
    hits.list_visible_rows = visible_rows;
    hits.list_max_scroll = max_scroll;

    if state.visible_rows.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                t(lang, "  未匹配任何分支节点", "  No matching tree nodes"),
                theme::dim(),
            ))),
            list_area,
        );
        return;
    }

    let mut lines = Vec::with_capacity(visible_rows);
    for (offset, vis_idx) in (scroll..(scroll + visible_rows).min(total)).enumerate() {
        let row_meta = &state.visible_rows[vis_idx];
        let Some(node) = state.visible_node_for_row(row_meta) else {
            continue;
        };
        let selected = vis_idx == state.selected_idx;
        let row_rect = Rect::new(list_area.x, list_area.y + offset as u16, list_area.width, 1);
        hits.items.push((row_rect, vis_idx));
        lines.push(render_tree_row(
            node,
            row_meta,
            selected,
            content_w,
            p.row_focus_bg,
            lang,
        ));
    }
    frame.render_widget(Paragraph::new(lines), list_area);

    if show_bar {
        let bar_rect = Rect::new(inner.right().saturating_sub(1), inner.y, 1, inner.height);
        let hit_rect = Rect::new(inner.right().saturating_sub(2), inner.y, 2, inner.height);
        hits.list_scrollbar = hit_rect;
        draw_scrollbar_styled(
            frame,
            bar_rect,
            total,
            visible_rows,
            scroll,
            state.dragging_list_scrollbar,
        );
    }
}

fn render_tree_row(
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

fn draw_preview_pane(
    frame: &mut Frame,
    area: Rect,
    state: &TreeViewerState,
    hover: &HoverTarget,
    hits: &mut TreeViewerHits,
    lang: crate::i18n::UiLang,
) -> Vec<ImagePlacement> {
    let title = state
        .selected_node()
        .map(|n| {
            if crate::i18n::is_en(lang) {
                format!(" Node Details · {} ", n.short_id)
            } else {
                format!(" 节点详情 · {} ", n.short_id)
            }
        })
        .unwrap_or_else(|| crate::i18n::t(lang, " 节点详情 ", " Node Details ").into());
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::faint())
        .title(Span::styled(title, theme::dim()));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 6 || inner.height < 2 {
        return Vec::new();
    }

    // 1. 顶部操作栏（跳转分支 + 从此分叉）
    let action_rect = Rect::new(inner.x, inner.y, inner.width, 1);
    draw_node_action_bar(frame, action_rect, state.selected_node(), hover, hits, lang);

    if inner.height < 3 {
        return Vec::new();
    }
    let sep_rect = Rect::new(inner.x, inner.y + 1, inner.width, 1);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(usize::from(sep_rect.width)),
            theme::faint(),
        ))),
        sep_rect,
    );

    // 2. 下方 Markdown 渲染正文与可拖拽右侧滚动条
    let body_outer = Rect::new(inner.x, inner.y + 2, inner.width, inner.height - 2);
    let total = state.cached_preview.lines.len();
    let visible = usize::from(body_outer.height);
    let max_scroll = total.saturating_sub(visible);
    let scroll = state.preview_scroll.min(max_scroll);

    let show_bar = max_scroll > 0 && body_outer.width > 4;
    let text_w = if show_bar {
        body_outer.width.saturating_sub(2)
    } else {
        body_outer.width
    };
    let text_area = Rect::new(body_outer.x, body_outer.y, text_w, body_outer.height);
    hits.preview_area = text_area;
    hits.preview_visible_rows = visible;
    hits.preview_max_scroll = max_scroll;

    let mut rendered: Vec<Line<'static>> = state
        .cached_preview
        .lines
        .iter()
        .skip(scroll)
        .take(visible)
        .map(|ml| md_line_to_ratatui_line(ml, "", "", false))
        .collect();
    let allow_native = term_image::detect_protocol().uses_native_graphics();
    let image_placements = super::zorder::collect_body_image_placements(
        &state.cached_preview.images,
        &mut rendered,
        text_area,
        text_w,
        scroll,
        visible,
        None,
        allow_native,
    );
    frame.render_widget(Paragraph::new(rendered), text_area);

    if show_bar {
        let bar_rect = Rect::new(
            body_outer.right().saturating_sub(1),
            body_outer.y,
            1,
            body_outer.height,
        );
        let hit_rect = Rect::new(
            body_outer.right().saturating_sub(2),
            body_outer.y,
            2,
            body_outer.height,
        );
        hits.preview_scrollbar = hit_rect;
        draw_scrollbar_styled(
            frame,
            bar_rect,
            total,
            visible,
            scroll,
            state.dragging_preview_scrollbar,
        );
    }
    image_placements
}

fn draw_narrow_body(
    frame: &mut Frame,
    area: Rect,
    state: &TreeViewerState,
    hover: &HoverTarget,
    hits: &mut TreeViewerHits,
    lang: crate::i18n::UiLang,
) {
    if area.height < 3 {
        draw_tree_list_pane(frame, area, state, hits, lang);
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(2)])
        .split(area);
    if let (Some(action_row), Some(list_area)) = (chunks.first(), chunks.get(1)) {
        draw_node_action_bar(frame, *action_row, state.selected_node(), hover, hits, lang);
        draw_tree_list_pane(frame, *list_area, state, hits, lang);
    }
}

fn draw_node_action_bar(
    frame: &mut Frame,
    area: Rect,
    selected: Option<&SessionTreeNode>,
    hover: &HoverTarget,
    hits: &mut TreeViewerHits,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::t;
    let Some(node) = selected else {
        return;
    };
    let mut spans = Vec::new();
    let mut x = area.x;

    let jump_text = if node.is_active_leaf {
        t(lang, "[当前所在分支]", "[Current Branch]")
    } else {
        t(lang, "[Enter 跳转至此分支]", "[Enter Switch Branch]")
    };
    let jump_style = if node.is_active_leaf {
        theme::good()
    } else {
        theme::accent_bold()
    };
    let jw = jump_text.width() as u16;
    if x + jw <= area.right() {
        spans.push(action_span(
            jump_text,
            TreeViewerAction::JumpBranch,
            hover,
            jump_style,
        ));
        hits.actions
            .push((Rect::new(x, area.y, jw, 1), TreeViewerAction::JumpBranch));
        x = x.saturating_add(jw);
    }

    let fork_text = t(lang, "[f 从此处分叉]", "[f Fork Here]");
    let fw = fork_text.width() as u16;
    if x + 2 + fw <= area.right() {
        spans.push(Span::raw("  "));
        x = x.saturating_add(2);
        spans.push(action_span(
            fork_text,
            TreeViewerAction::ForkBranch,
            hover,
            theme::dim(),
        ));
        hits.actions
            .push((Rect::new(x, area.y, fw, 1), TreeViewerAction::ForkBranch));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_footer_bar(
    frame: &mut Frame,
    area: Rect,
    state: &TreeViewerState,
    toast: Option<(&str, bool)>,
    lang: crate::i18n::UiLang,
) {
    if let Some((msg, is_err)) = toast {
        let style = if is_err {
            theme::error()
        } else {
            theme::good()
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                linebreak::clip(msg, area.width),
                style,
            ))),
            area,
        );
        return;
    }
    let hint = if state.search_mode {
        crate::i18n::t(
            lang,
            "输入关键词筛选节点 · ↑↓ 移动 · Enter 锁定结果 · Esc 清除搜索",
            "Type to filter nodes · ↑↓ Move · Enter Lock · Esc Clear",
        )
    } else {
        crate::i18n::t(
            lang,
            "↑↓/jk 选节点 · Enter/双击 跳转分支 · f 从此分叉 · 1/2/3/Tab 过滤 · a 定位当前 · / 搜索 · J/K 滚详情 · Esc 关闭",
            "↑↓/jk Select · Enter Switch · f Fork · 1/2/3/Tab Filter · a Head · / Search · J/K Scroll · Esc Close",
        )
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            linebreak::clip(hint, area.width),
            theme::faint(),
        ))),
        area,
    );
}

fn action_span(
    text: &str,
    action: TreeViewerAction,
    hover: &HoverTarget,
    base: Style,
) -> Span<'static> {
    let p = theme::palette();
    let hovered = matches!(hover, HoverTarget::TreeAction(a) if *a == action);
    let style = if hovered {
        base.bg(p.row_focus_bg).add_modifier(Modifier::UNDERLINED)
    } else {
        base
    };
    Span::styled(text.to_string(), style)
}
