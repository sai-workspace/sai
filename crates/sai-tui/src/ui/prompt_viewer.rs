//! 【界面层】【全屏离屏系统提示词阅读器】独立接管整帧画布展示当前载入的系统提示词、
//! 运行期上下文增量与完整工具 JSON Schema，复用 Markdown 渲染与词法着色，支持滚动条点击/拖拽与零污染返回。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::acp::SystemPromptSnapshot;
use crate::app::prompt_viewer::{PromptViewerState, PromptViewerTab};
use crate::kernel::context_budget::format_context_tokens;
use crate::linebreak;
use crate::term_image::{self, ImagePlacement};
use crate::theme;

use super::HoverTarget;
use super::overlay_hits::{PromptViewerAction, PromptViewerHits};
use super::prompt_viewer_doc::md_line_to_ratatui_line;
pub use super::prompt_viewer_doc::{
    RenderedPromptDoc, build_tab_markdown, render_markdown_document, render_prompt_document,
};
use super::pulse_line::draw_scrollbar_styled;

/// 计算全屏离屏阅读器正文区的纯文本可用列宽（供渲染前提前命中缓存与绘制严格对齐）。
///
/// 参数:
/// - `full`: 终端整屏矩形
///
/// 返回:
/// - 正文纯文本列宽（至少 16 列）
pub fn compute_text_width(full: Rect) -> u16 {
    let pad_x: u16 = if full.width >= 60 { 2 } else { 1 };
    let scrollbar_w: u16 = 2;
    full.width
        .saturating_sub(pad_x.saturating_mul(2) + scrollbar_w)
        .max(16)
}

/// 【界面层】【绘制全屏离屏阅读器】完全接管终端整屏，绘制顶栏元信息、可点击页签、Markdown 正文、
/// 可拖拽竖向滚动条与底栏快捷键。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `full`: 终端整屏区域
/// - `viewer`: 离屏阅读器当前状态（含已预热缓存的 `MdLine` 序列）
/// - `hover`: 当前鼠标悬停目标
/// - `toast`: 可选底栏短暂反馈消息
///
/// 返回:
/// - `(鼠标热区与滚动元数据, 搜索模式下的硬件光标坐标, 可见原生图像/公式放置列表)`
pub fn draw(
    frame: &mut Frame,
    full: Rect,
    viewer: &PromptViewerState,
    hover: &HoverTarget,
    toast: Option<(&str, bool)>,
    lang: crate::i18n::UiLang,
) -> (PromptViewerHits, Option<(u16, u16)>, Vec<ImagePlacement>) {
    let p = theme::palette();
    if full.width < 12 || full.height < 5 {
        return (PromptViewerHits::default(), None, Vec::new());
    }

    // 1. 铺设独立离屏背景，完全隔绝下层对话与侧栏
    if p.background != ratatui::style::Color::Reset {
        frame.render_widget(
            Block::default().style(Style::new().bg(p.background).fg(p.text)),
            full,
        );
    }

    let mut actions: Vec<(Rect, PromptViewerAction)> = Vec::new();
    let header_bar = Rect::new(full.x, full.y, full.width, 1);
    let tab_bar = Rect::new(full.x, full.y + 1, full.width, 1);
    let divider_row = Rect::new(full.x, full.y + 2, full.width, 1);
    let footer_row = Rect::new(full.x, full.bottom() - 1, full.width, 1);
    let body_area = Rect::new(
        full.x,
        full.y + 3,
        full.width,
        full.height.saturating_sub(4),
    );

    // 2. 顶栏第 1 行：标题、冻结态标签与固定前缀 Token 分项估算
    draw_header_row(frame, header_bar, &viewer.snapshot, lang);

    // 3. 顶栏第 2 行：交互式页签条 + 右侧快捷开关按钮
    draw_tab_and_controls_row(frame, tab_bar, viewer, hover, &mut actions, lang);

    // 4. 顶栏底部分割细线
    let rule = "─".repeat(usize::from(divider_row.width));
    frame.render_widget(
        Paragraph::new(Line::styled(rule, theme::faint())),
        divider_row,
    );

    // 5. 正文视口：复用已缓存的 Markdown + JSON/XML 语法着色行，O(visible_rows) 零重算切片绘制
    let pad_x: u16 = if body_area.width >= 60 { 2 } else { 1 };
    let text_width = compute_text_width(full);
    let text_area = Rect::new(
        body_area.x.saturating_add(pad_x),
        body_area.y,
        text_width,
        body_area.height,
    );

    let total_lines = viewer.cached_doc.lines.len();
    let visible_rows = usize::from(text_area.height);
    let max_scroll = total_lines.saturating_sub(visible_rows);
    let scroll = viewer.scroll.min(max_scroll);

    let needle = viewer.search_query.trim();
    let active_match_line = viewer.match_lines.get(viewer.current_match).copied();
    let mut rendered: Vec<Line<'static>> = Vec::with_capacity(visible_rows);
    for (idx, md_line) in viewer
        .cached_doc
        .lines
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_rows)
    {
        let plain = viewer
            .cached_doc
            .plain_lines
            .get(idx)
            .map(String::as_str)
            .unwrap_or("");
        let is_current_match = active_match_line == Some(idx);
        rendered.push(md_line_to_ratatui_line(
            md_line,
            plain,
            if viewer.match_lines.binary_search(&idx).is_ok() {
                needle
            } else {
                ""
            },
            is_current_match,
        ));
    }
    let allow_native = term_image::detect_protocol().uses_native_graphics();
    let image_placements = super::zorder::collect_body_image_placements(
        &viewer.cached_doc.images,
        &mut rendered,
        text_area,
        text_width,
        scroll,
        visible_rows,
        None,
        allow_native,
    );
    frame.render_widget(Paragraph::new(rendered), text_area);

    // 6. 右侧常驻可交互滚动条（支持点击跳定位、按住拖拽及悬停高亮，2 列宽热区防误触）
    let mut scrollbar_hit = Rect::default();
    if total_lines > visible_rows && body_area.width >= 4 && body_area.height >= 2 {
        let bar_x = body_area.right().saturating_sub(1);
        let sb_highlighted = matches!(hover, HoverTarget::Scrollbar) || viewer.dragging_scrollbar;
        draw_scrollbar_styled(
            frame,
            Rect::new(bar_x, body_area.y, 1, body_area.height),
            total_lines,
            visible_rows,
            scroll,
            sb_highlighted,
        );
        let hit_x = bar_x.saturating_sub(1).max(body_area.x);
        scrollbar_hit = Rect::new(
            hit_x,
            body_area.y,
            body_area.right().saturating_sub(hit_x),
            body_area.height,
        );
    }

    // 7. 底栏：搜索输入条 / 行号百分比 / 快捷键提示
    let cursor_pos = draw_footer_row(
        frame,
        footer_row,
        viewer,
        scroll,
        total_lines,
        toast,
        hover,
        &mut actions,
        lang,
    );

    let hits = PromptViewerHits {
        actions,
        scrollbar: scrollbar_hit,
        visible_rows,
        max_scroll,
        text_width,
    };
    (hits, cursor_pos, image_placements)
}

fn draw_header_row(
    frame: &mut Frame,
    area: Rect,
    snap: &SystemPromptSnapshot,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::t;
    let p = theme::palette();
    let bg_style = if p.panel_bg != ratatui::style::Color::Reset {
        Style::new().bg(p.panel_bg).fg(p.text)
    } else {
        Style::new().fg(p.text)
    };
    frame.render_widget(Block::default().style(bg_style), area);

    let status_badge = if snap.frozen {
        (t(lang, " [已冻结]", " [Frozen]"), theme::good())
    } else {
        (
            t(lang, " [首轮前预览]", " [Pre-turn Preview]"),
            theme::warn(),
        )
    };
    let left_title = t(
        lang,
        " 系统提示词与工具定义 (/system-prompt)",
        " System Prompt & Tools (/system-prompt)",
    );
    let right_meta = format!(
        "{} · {} · ~{} tok (SP ~{} + Tools ~{}) ",
        snap.model_label,
        snap.execution_mode,
        format_context_tokens(snap.total_prefix_tokens()),
        format_context_tokens(snap.system_prompt_tokens),
        format_context_tokens(snap.direct_tools_tokens),
    );
    let left_w = left_title.width() + status_badge.0.width();
    let avail_right = usize::from(area.width).saturating_sub(left_w + 1);
    let clipped_right = if right_meta.width() <= avail_right {
        right_meta
    } else {
        linebreak::clip(&right_meta, avail_right as u16)
    };
    let pad = usize::from(area.width).saturating_sub(left_w + clipped_right.width());
    let line = Line::from(vec![
        Span::styled(left_title, theme::accent_bold()),
        Span::styled(status_badge.0, status_badge.1),
        Span::raw(" ".repeat(pad)),
        Span::styled(clipped_right, theme::dim()),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn draw_tab_and_controls_row(
    frame: &mut Frame,
    area: Rect,
    viewer: &PromptViewerState,
    hover: &HoverTarget,
    actions: &mut Vec<(Rect, PromptViewerAction)>,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::{is_en, t};
    let p = theme::palette();
    let bg_style = if p.panel_bg != ratatui::style::Color::Reset {
        Style::new().bg(p.panel_bg).fg(p.text)
    } else {
        Style::new().fg(p.text)
    };
    frame.render_widget(Block::default().style(bg_style), area);

    let snap = &viewer.snapshot;
    let tab_specs = [
        (
            PromptViewerTab::All,
            t(lang, "[1] 全部", "[1] All").to_string(),
        ),
        (
            PromptViewerTab::SystemPrompt,
            t(lang, "[2] 系统提示词", "[2] System Prompt").to_string(),
        ),
        (
            PromptViewerTab::DirectTools,
            if is_en(lang) {
                format!("[3] Direct Tools({})", snap.direct_tools.len())
            } else {
                format!("[3] 工具定义({})", snap.direct_tools.len())
            },
        ),
        (
            PromptViewerTab::DeferredTools,
            if is_en(lang) {
                format!("[4] Deferred({})", snap.deferred_tools.len())
            } else {
                format!("[4] 延迟工具({})", snap.deferred_tools.len())
            },
        ),
    ];

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cursor_x = area.x;
    spans.push(Span::raw(" "));
    cursor_x = cursor_x.saturating_add(1);

    for (idx, (tab, label)) in tab_specs.into_iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled("  ", theme::faint()));
            cursor_x = cursor_x.saturating_add(2);
        }
        let w = u16::try_from(label.width()).unwrap_or(0);
        if cursor_x.saturating_add(w) >= area.right() {
            break;
        }
        let act = PromptViewerAction::SelectTab(tab);
        let active = viewer.active_tab == tab;
        let hovered = matches!(hover, HoverTarget::PromptAction(a) if *a == act);
        let style = if active {
            theme::accent_bold().add_modifier(Modifier::UNDERLINED)
        } else if hovered {
            theme::accent()
        } else {
            theme::dim()
        };
        actions.push((Rect::new(cursor_x, area.y, w, 1), act));
        spans.push(Span::styled(label, style));
        cursor_x = cursor_x.saturating_add(w);
    }

    let schema_label = if viewer.expand_schemas {
        t(lang, "[s] Schema:展开", "[s] Schema:Full")
    } else {
        t(lang, "[s] Schema:折叠", "[s] Schema:Fold")
    };
    let wrap_label = if viewer.wrap_lines {
        t(lang, "[w] 换行:开", "[w] Wrap:On")
    } else {
        t(lang, "[w] 换行:关", "[w] Wrap:Off")
    };
    let right_buttons = [
        (schema_label, PromptViewerAction::ToggleSchemas),
        (wrap_label, PromptViewerAction::ToggleWrap),
        (
            t(lang, "[r] 刷新", "[r] Refresh"),
            PromptViewerAction::Refresh,
        ),
        (t(lang, "[y] 复制", "[y] Copy"), PromptViewerAction::Copy),
        (t(lang, "[q] 返回", "[q] Back"), PromptViewerAction::Close),
    ];
    let right_total: u16 = right_buttons
        .iter()
        .map(|(l, _)| u16::try_from(l.width()).unwrap_or(0))
        .sum::<u16>()
        + (right_buttons.len().saturating_sub(1) as u16) * 2
        + 1;

    if cursor_x.saturating_add(right_total).saturating_add(1) <= area.right() {
        let gap = area
            .right()
            .saturating_sub(right_total)
            .saturating_sub(cursor_x);
        spans.push(Span::raw(" ".repeat(usize::from(gap))));
        cursor_x = cursor_x.saturating_add(gap);
        for (idx, (label, act)) in right_buttons.into_iter().enumerate() {
            if idx > 0 {
                spans.push(Span::styled("  ", theme::faint()));
                cursor_x = cursor_x.saturating_add(2);
            }
            let w = u16::try_from(label.width()).unwrap_or(0);
            let hovered = matches!(hover, HoverTarget::PromptAction(a) if *a == act);
            let style = if hovered {
                theme::accent_bold()
            } else {
                theme::dim()
            };
            actions.push((Rect::new(cursor_x, area.y, w, 1), act));
            spans.push(Span::styled(label.to_string(), style));
            cursor_x = cursor_x.saturating_add(w);
        }
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

#[allow(clippy::too_many_arguments)]
fn draw_footer_row(
    frame: &mut Frame,
    area: Rect,
    viewer: &PromptViewerState,
    scroll: usize,
    total_lines: usize,
    toast: Option<(&str, bool)>,
    hover: &HoverTarget,
    actions: &mut Vec<(Rect, PromptViewerAction)>,
    lang: crate::i18n::UiLang,
) -> Option<(u16, u16)> {
    use crate::i18n::{is_en, t};
    let p = theme::palette();
    let bg_style = if p.panel_bg != ratatui::style::Color::Reset {
        Style::new().bg(p.panel_bg).fg(p.text)
    } else {
        Style::new().fg(p.text)
    };
    frame.render_widget(Block::default().style(bg_style), area);

    if viewer.search_mode {
        let prefix = t(lang, " 搜索 /", " Search /");
        let match_info = if viewer.search_query.trim().is_empty() {
            t(
                lang,
                "  (输入关键词，Enter 确认，Esc 取消)",
                "  (Type keyword, Enter confirm, Esc cancel)",
            )
            .to_string()
        } else if viewer.match_lines.is_empty() {
            t(lang, "  [无匹配]", "  [No match]").to_string()
        } else {
            format!(
                "  [{}/{}]",
                viewer.current_match + 1,
                viewer.match_lines.len()
            )
        };
        let query_clip = linebreak::clip(
            &viewer.search_query,
            area.width
                .saturating_sub((prefix.width() + match_info.width() + 2) as u16)
                .max(8),
        );
        let cursor_x = area
            .x
            .saturating_add(u16::try_from(prefix.width() + query_clip.width()).unwrap_or(0))
            .min(area.right().saturating_sub(1));
        let line = Line::from(vec![
            Span::styled(prefix, theme::accent_bold()),
            Span::styled(query_clip, theme::text()),
            Span::styled(match_info, theme::dim()),
        ]);
        frame.render_widget(Paragraph::new(line), area);
        return Some((cursor_x, area.y));
    }

    let left_span = if let Some((msg, is_err)) = toast {
        let style = if is_err {
            theme::error()
        } else {
            theme::good()
        };
        Span::styled(format!(" {msg}"), style)
    } else if !viewer.search_query.trim().is_empty() {
        let counter = if viewer.match_lines.is_empty() {
            "0/0".to_string()
        } else {
            format!("{}/{}", viewer.current_match + 1, viewer.match_lines.len())
        };
        Span::styled(
            if is_en(lang) {
                format!(
                    " Search \"{}\" [{counter}] · n/N Next/Prev · Esc Clear",
                    viewer.search_query.trim()
                )
            } else {
                format!(
                    " 搜索 \"{}\" [{counter}] · n/N 跳转 · Esc 清除",
                    viewer.search_query.trim()
                )
            },
            theme::accent(),
        )
    } else {
        let pct = if total_lines <= 1 {
            100
        } else {
            let max_s = total_lines.saturating_sub(viewer.visible_rows).max(1);
            ((scroll.min(max_s) * 100) / max_s).min(100)
        };
        let line_no = (scroll + 1).min(total_lines.max(1));
        let skills_meta = crate::i18n::localize_prompt_meta(&viewer.snapshot.skills_summary, lang);
        Span::styled(
            if is_en(lang) {
                format!(
                    " Line {line_no}/{total_lines} ({pct}%) · Tools:{} · {skills_meta}",
                    viewer.snapshot.tool_mode
                )
            } else {
                format!(
                    " 行 {line_no}/{total_lines} ({pct}%) · 工具模式:{} · {skills_meta}",
                    viewer.snapshot.tool_mode
                )
            },
            theme::dim(),
        )
    };

    let right_hint = t(
        lang,
        "↑↓/jk/滚轮/拖滚动条 · PgUp/Dn · / 搜索 · Tab 切页 · q/Esc 返回 ",
        "↑↓/jk/Wheel/Bar · PgUp/Dn · / Search · Tab Tabs · q/Esc Back ",
    );
    let left_w = left_span.content.width();
    let right_w = right_hint.width();
    let mut spans = vec![left_span];
    if left_w + right_w + 2 <= usize::from(area.width) {
        let gap = usize::from(area.width) - left_w - right_w;
        spans.push(Span::raw(" ".repeat(gap)));
        let close_txt = t(lang, "q/Esc 返回 ", "q/Esc Back ");
        let prefix_hint = &right_hint[..right_hint.len() - close_txt.len()];
        spans.push(Span::styled(prefix_hint.to_string(), theme::faint()));
        let close_x = area
            .right()
            .saturating_sub(u16::try_from(close_txt.width()).unwrap_or(0));
        let hovered = matches!(hover, HoverTarget::PromptAction(PromptViewerAction::Close));
        actions.push((
            Rect::new(
                close_x,
                area.y,
                u16::try_from(close_txt.width()).unwrap_or(0),
                1,
            ),
            PromptViewerAction::Close,
        ));
        spans.push(Span::styled(
            close_txt.to_string(),
            if hovered {
                theme::accent_bold()
            } else {
                theme::dim()
            },
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    None
}
