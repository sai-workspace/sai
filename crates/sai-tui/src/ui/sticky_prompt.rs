//! 主视图顶部黏性用户消息条、顶部右侧 `more` 消息跳转入口与侧边栏显隐切换按钮。

use std::collections::HashMap;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::theme;
use crate::transcript::{EntryKind, Transcript};

use super::HoverTarget;
use super::rows::ToolLabelStyle;

/// 顶部黏性用户消息条、右侧 `more` 弹窗入口与侧边栏开关按钮的鼠标命中热区。
#[derive(Default, Debug, Clone)]
pub struct StickyPromptHit {
    /// 点击跳转至黏性用户消息的热区（不含右侧 `more` 与侧栏开关按钮）
    pub area: Rect,
    pub entry_id: Option<u64>,
    /// 顶部右侧 `more` / `更多` 按钮热区（点击弹出全部用户消息跳转弹窗）
    pub more_area: Rect,
    /// 顶部最右侧侧边栏显隐切换小按钮热区（`[◂]` 开启 / `[▸]` 收起）
    pub sidebar_toggle_area: Rect,
}

/// 构造顶部右侧 `more` 导航徽标的视觉片段与占用列宽（使用 `picked` 专属导航色与胶囊/方括号形态）。
fn build_more_badge_spans(
    label: String,
    hovered: bool,
    on_sticky_bar: bool,
) -> (Vec<Span<'static>>, usize) {
    let p = theme::palette();
    let transparent = p.surface == Color::Reset;
    if transparent {
        let total = label.width() + 2;
        if hovered {
            return (
                vec![Span::styled(format!("[{label}]"), theme::picked_bar())],
                total,
            );
        }
        return (
            vec![
                Span::styled("[", theme::faint()),
                Span::styled(label, theme::picked()),
                Span::styled("]", theme::faint()),
            ],
            total,
        );
    }
    let padded = format!(" {label} ");
    let total = padded.width();
    let style = if hovered {
        theme::picked_bar()
    } else if on_sticky_bar {
        theme::accent_bold().bg(p.row_focus_bg)
    } else {
        theme::picked().bg(p.surface)
    };
    (vec![Span::styled(padded, style)], total)
}

/// 构造顶部最右侧侧边栏开关小按钮片段（关闭态 `◂` 主色引导开启，开启态 `▸` 柔和收起，悬停反白）。
///
/// 参数:
/// - `is_open`: 当前侧边栏是否处于开启状态
/// - `hovered`: 当前是否悬停在该按钮上
/// - `on_sticky_bar`: 是否位于顶部黏性条内部
///
/// 返回:
/// - `(渲染片段列表, 固定 3 列宽度)`
fn build_sidebar_toggle_spans(
    is_open: bool,
    hovered: bool,
    on_sticky_bar: bool,
) -> (Vec<Span<'static>>, usize) {
    let p = theme::palette();
    let transparent = p.surface == Color::Reset;
    let sym = if is_open { "▸" } else { "◂" };
    let fg_style = if is_open {
        theme::dim()
    } else {
        theme::accent_bold()
    };
    if transparent {
        if hovered {
            return (
                vec![Span::styled(format!("[{sym}]"), theme::picked_bar())],
                3,
            );
        }
        return (
            vec![
                Span::styled("[", theme::faint()),
                Span::styled(sym, fg_style),
                Span::styled("]", theme::faint()),
            ],
            3,
        );
    }
    let style = if hovered {
        theme::picked_bar()
    } else {
        let chip_bg = if on_sticky_bar {
            p.row_focus_bg
        } else {
            p.surface
        };
        fg_style.bg(chip_bg)
    };
    (vec![Span::styled(format!(" {sym} "), style)], 3)
}

/// 解析当前视口上方最近一条已滚出的用户消息（直接按 `entry_start < scroll` 判定，避免回合分隔空行导致闪烁消失）。
pub(super) fn resolve<'a>(
    transcript: &'a Transcript,
    entry_starts: &HashMap<u64, usize>,
    scroll: usize,
) -> Option<(u64, &'a str)> {
    if scroll == 0 {
        return None;
    }
    for entry in transcript.entries.iter().rev() {
        if !matches!(entry.kind, EntryKind::User { .. }) {
            continue;
        }
        let Some(&start) = entry_starts.get(&entry.id) else {
            continue;
        };
        if start < scroll {
            let trimmed = entry.text.trim();
            if !trimmed.is_empty() {
                return Some((entry.id, trimmed));
            }
        }
    }
    None
}

/// 【主视图】【顶部黏性用户条】在主栏顶部单行渲染滚出视口的上条用户消息，并在最右侧附带 `↑ Jump`、`more` 与侧栏开关按钮。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `area`: 黏性条所在矩形（单行）
/// - `entry_id`: 关联用户消息条目 ID
/// - `raw_text`: 用户消息原始文本
/// - `user_prompt_count`: 当前会话的用户消息总数
/// - `sidebar_toggle`: 宽屏可切换侧边栏时传入 `Some(当前是否开启)`，窄屏不支持侧栏时传 `None`
/// - `tool_labels`: 当前语义语言风格
/// - `hover`: 当前鼠标悬停目标
///
/// 返回:
/// - 包含跳转热区、`more` 按钮热区与侧栏开关热区的 `StickyPromptHit`
#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    frame: &mut Frame,
    area: Rect,
    entry_id: u64,
    raw_text: &str,
    user_prompt_count: usize,
    sidebar_toggle: Option<bool>,
    tool_labels: ToolLabelStyle,
    hover: &HoverTarget,
) -> StickyPromptHit {
    if area.width < 12 || area.height == 0 {
        return StickyPromptHit::default();
    }

    // 1. 压缩多行用户消息为紧凑单行摘要
    let one_line: String = raw_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if one_line.is_empty() {
        return StickyPromptHit::default();
    }

    let p = theme::palette();
    let transparent = p.surface == Color::Reset;
    let is_prompt_hover = matches!(hover, HoverTarget::StickyUserPrompt(id) if *id == entry_id);
    let is_more_hover = matches!(hover, HoverTarget::TopMore);
    let is_toggle_hover = matches!(hover, HoverTarget::SidebarToggle);
    let base_bg = if transparent {
        Style::new()
    } else {
        Style::new().bg(p.surface)
    };
    let prompt_bg = if is_prompt_hover {
        Style::new().bg(p.row_focus_bg)
    } else {
        base_bg
    };
    let bar_style = if is_prompt_hover {
        theme::accent_bold().patch(prompt_bg)
    } else {
        theme::user_bar().patch(base_bg)
    };
    let text_style = if is_prompt_hover {
        theme::text().patch(prompt_bg)
    } else {
        theme::dim().patch(base_bg)
    };
    let jump_style = if is_prompt_hover {
        theme::picked_bar()
    } else {
        theme::accent().patch(base_bg)
    };

    // 2. 右侧控件组合：`↑ Jump [more (N) ▾] [◂]`，按宽度逐级退化优先保住侧栏开关与 `more`
    let total_w = usize::from(area.width);
    let toggle_part = sidebar_toggle
        .filter(|_| total_w >= 16)
        .map(|is_open| build_sidebar_toggle_spans(is_open, is_toggle_hover, true));
    let toggle_w = toggle_part.as_ref().map_or(0, |(_, w)| *w);

    let compact_more = total_w < 54;
    let more_label = tool_labels.top_more_label(user_prompt_count, compact_more);
    let (more_spans, more_w) = build_more_badge_spans(more_label, is_more_hover, true);
    let more_need = more_w + usize::from(toggle_w > 0);
    let show_more = user_prompt_count > 0 && total_w >= toggle_w + more_need + 10;

    let jump_text = if transparent {
        tool_labels.sticky_jump_hint().to_string()
    } else {
        format!(" {} ", tool_labels.sticky_jump_hint())
    };
    let jump_w = jump_text.width();
    let right_tail_w = if show_more && toggle_w > 0 {
        more_w + 1 + toggle_w
    } else if show_more {
        more_w
    } else {
        toggle_w
    };
    let show_jump = total_w >= jump_w + usize::from(right_tail_w > 0) + right_tail_w + 16;

    let right_content_w = if show_jump && right_tail_w > 0 {
        jump_w + 1 + right_tail_w
    } else if show_jump {
        jump_w
    } else {
        right_tail_w
    };
    let right_reserved = if right_content_w > 0 {
        right_content_w + 2
    } else {
        0
    };
    let text_room = total_w.saturating_sub(2 + right_reserved).max(4);
    let clipped = linebreak::clip(&one_line, text_room as u16);

    let mut spans = vec![
        Span::styled("┃ ", bar_style),
        Span::styled(clipped.clone(), text_style),
    ];
    let left_used = 2 + clipped.width();
    let gap = total_w.saturating_sub(left_used + right_content_w);
    if gap > 0 {
        spans.push(Span::styled(" ".repeat(gap), prompt_bg));
    }
    if show_jump {
        spans.push(Span::styled(jump_text, jump_style));
        if right_tail_w > 0 {
            spans.push(Span::styled(" ", base_bg));
        }
    }
    if show_more {
        spans.extend(more_spans);
        if toggle_w > 0 {
            spans.push(Span::styled(" ", base_bg));
        }
    }
    if let Some((toggle_spans, _)) = toggle_part {
        spans.extend(toggle_spans);
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);

    // 3. 精确切分三个不重叠热区：侧栏开关（最右） <- more 按钮 <- 黏性条跳转（左侧）
    let mut cursor_right = area.right();
    let sidebar_toggle_area = if toggle_w > 0 {
        let tw = u16::try_from(toggle_w).unwrap_or(0).min(area.width);
        cursor_right = cursor_right.saturating_sub(tw);
        Rect::new(cursor_right, area.y, tw, 1)
    } else {
        Rect::default()
    };
    let more_area = if show_more {
        if toggle_w > 0 {
            cursor_right = cursor_right.saturating_sub(1);
        }
        let mw = u16::try_from(more_w)
            .unwrap_or(0)
            .min(cursor_right.saturating_sub(area.x));
        cursor_right = cursor_right.saturating_sub(mw);
        Rect::new(cursor_right, area.y, mw, 1)
    } else {
        Rect::default()
    };
    let prompt_w = cursor_right.saturating_sub(area.x);
    StickyPromptHit {
        area: Rect::new(area.x, area.y, prompt_w, 1),
        entry_id: Some(entry_id),
        more_area,
        sidebar_toggle_area,
    }
}

/// 【主视图】【顶部右侧工具组】未展示黏性条时，在主栏顶部最右侧渲染独立 `more` 胶囊与侧边栏开关按钮。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `area`: 顶部行矩形（单行）
/// - `user_prompt_count`: 当前会话用户消息总数
/// - `sidebar_toggle`: 宽屏可切换侧边栏时传入 `Some(当前是否开启)`，否则 `None`
/// - `tool_labels`: 当前语义语言风格
/// - `hover`: 当前鼠标悬停目标
///
/// 返回:
/// - 包含 `more_area` 与 `sidebar_toggle_area` 的 `StickyPromptHit`
pub(super) fn draw_top_controls(
    frame: &mut Frame,
    area: Rect,
    user_prompt_count: usize,
    sidebar_toggle: Option<bool>,
    tool_labels: ToolLabelStyle,
    hover: &HoverTarget,
) -> StickyPromptHit {
    if area.width < 6 || area.height == 0 {
        return StickyPromptHit::default();
    }
    let total_w = usize::from(area.width);
    let is_more_hover = matches!(hover, HoverTarget::TopMore);
    let is_toggle_hover = matches!(hover, HoverTarget::SidebarToggle);

    let toggle_part =
        sidebar_toggle.map(|is_open| build_sidebar_toggle_spans(is_open, is_toggle_hover, false));
    let toggle_w = toggle_part.as_ref().map_or(0, |(_, w)| *w);

    let compact = total_w < 30;
    let more_part = if user_prompt_count > 0 {
        let label = tool_labels.top_more_label(user_prompt_count, compact);
        let (spans, w) = build_more_badge_spans(label, is_more_hover, false);
        let need = w + toggle_w + usize::from(toggle_w > 0);
        (need <= total_w).then_some((spans, w))
    } else {
        None
    };

    let mut spans = Vec::new();
    let mut group_w = 0usize;
    let more_w = more_part.as_ref().map_or(0, |(_, w)| *w);
    if let Some((more_spans, w)) = more_part {
        spans.extend(more_spans);
        group_w += w;
        if toggle_w > 0 {
            spans.push(Span::raw(" "));
            group_w += 1;
        }
    }
    if let Some((toggle_spans, w)) = toggle_part
        && group_w + w <= total_w
    {
        spans.extend(toggle_spans);
        group_w += w;
    }
    if group_w == 0 {
        return StickyPromptHit::default();
    }

    let gw = u16::try_from(group_w).unwrap_or(0).min(area.width);
    let group_rect = Rect::new(area.right().saturating_sub(gw), area.y, gw, 1);
    frame.render_widget(Paragraph::new(Line::from(spans)), group_rect);

    let mut cursor_right = group_rect.right();
    let sidebar_toggle_area = if toggle_w > 0 {
        let tw = u16::try_from(toggle_w).unwrap_or(0).min(gw);
        cursor_right = cursor_right.saturating_sub(tw);
        Rect::new(cursor_right, area.y, tw, 1)
    } else {
        Rect::default()
    };
    let more_area = if more_w > 0 {
        if toggle_w > 0 {
            cursor_right = cursor_right.saturating_sub(1);
        }
        let mw = u16::try_from(more_w)
            .unwrap_or(0)
            .min(cursor_right.saturating_sub(group_rect.x));
        cursor_right = cursor_right.saturating_sub(mw);
        Rect::new(cursor_right, area.y, mw, 1)
    } else {
        Rect::default()
    };

    StickyPromptHit {
        area: Rect::default(),
        entry_id: None,
        more_area,
        sidebar_toggle_area,
    }
}
