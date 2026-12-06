//! 【供应商接入】【/connect 模型勾选表格】独立承载接入向导第 3/3 步的模型筛选、勾选与元信息展示。

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::ConnectModalState;
use crate::i18n::{UiLang, is_en, t};
use crate::linebreak;
use crate::theme;

use super::connect_modal::{centered_popup, tail_clip};

/// 渲染 `/connect` 3/3 步的模型多选确认表格，处于筛选输入态时返回硬件光标位置。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_select_models(
    frame: &mut Frame,
    full: Rect,
    modal: &ConnectModalState,
    provider_id: &str,
    base_url: &str,
    api_label: &str,
    models: &[crate::kernel::discovery::DiscoveredModel],
    selected_row: usize,
    filter: &str,
    filtering: bool,
    catalog_enriched_count: usize,
    lang: UiLang,
) -> Option<(u16, u16)> {
    let p = theme::palette();
    let filtered = modal.filtered_model_indices();
    let want_h = (filtered.len().clamp(6, 16) as u16) + 8;
    let popup = centered_popup(full, 96, want_h);
    frame.render_widget(Clear, popup);

    let checked_count = models.iter().filter(|m| m.selected).count();
    let title = Line::from(vec![
        Span::styled(
            if is_en(lang) {
                format!(" Connect {provider_id} ")
            } else {
                format!(" 接入 {provider_id} ")
            },
            theme::accent_bold(),
        ),
        Span::styled(
            if is_en(lang) {
                format!("· 3/3 Select Models ({checked_count}/{}) ", models.len())
            } else {
                format!("· 3/3 确认模型（已选 {checked_count}/{}） ", models.len())
            },
            theme::good(),
        ),
    ]);
    let footer = if filtering {
        t(lang, " 输入关键词实时筛选 · Enter/Esc 结束筛选 ", " Type to filter live · Enter/Esc Done ")
    } else {
        t(
            lang,
            " Space 勾选 · A 全选对话 · C 调上下文 · T 调思考 · / 筛选 · Enter 保存启用 ",
            " Space Toggle · A Select Chat · C Context · T Effort · / Filter · Enter Save ",
        )
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(title)
        .title_bottom(Line::from(Span::styled(footer, theme::faint())).alignment(Alignment::Right))
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.height < 5 || inner.width < 28 {
        return None;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    // 1. 头部摘要：连接地址、协议与自动补全统计
    let enriched_line = if is_en(lang) {
        format!("  {base_url}  [{api_label}]  ·  Enriched {catalog_enriched_count} models from catalog")
    } else {
        format!("  {base_url}  [{api_label}]  ·  公开目录自动补全 {catalog_enriched_count} 个模型")
    };
    lines.push(Line::styled(
        linebreak::clip(&enriched_line, inner.width.saturating_sub(2)),
        theme::dim(),
    ));

    // 2. 筛选栏
    let transparent = p.row_focus_bg == ratatui::style::Color::Reset;
    let filter_bg = if filtering { p.row_focus_bg } else { p.panel_bg };
    let filter_y = inner.y + 1;
    let filter_label = t(lang, "  筛选: ", "  Filter: ");
    let filter_label_w = filter_label.width();
    let filter_room = usize::from(inner.width).saturating_sub(filter_label_w + 2).max(6);
    let filter_display = if filter.is_empty() && !filtering {
        linebreak::clip(
            t(lang, "按 / 键输入关键词筛选模型…", "Press / to filter models…"),
            filter_room as u16,
        )
    } else {
        tail_clip(filter, filter_room)
    };
    let cursor_pos = filtering.then(|| {
        (
            (inner.x + filter_label_w as u16 + filter_display.width() as u16)
                .min(inner.right().saturating_sub(1)),
            filter_y,
        )
    });
    let mut filter_text_style = Style::new()
        .fg(if filter.is_empty() && !filtering { p.faint } else { p.text })
        .bg(filter_bg);
    if filtering && transparent {
        filter_text_style = filter_text_style.add_modifier(Modifier::UNDERLINED);
    }
    let filter_trail = " ".repeat(
        usize::from(inner.width).saturating_sub(filter_label_w + filter_display.width()),
    );
    lines.push(Line::from(vec![
        Span::styled(filter_label, Style::new().fg(p.accent).bg(filter_bg)),
        Span::styled(filter_display, filter_text_style),
        Span::styled(filter_trail, Style::new().bg(filter_bg)),
    ]));
    lines.push(Line::styled("─".repeat(usize::from(inner.width)), theme::faint()));

    // 3. 模型勾选清单与自动补全元信息列（头部占 3 行，剩余行全用于列表）
    let list_rows = usize::from(inner.height.saturating_sub(3)).max(1);
    if filtered.is_empty() {
        lines.push(Line::styled(
            t(lang, "  未找到匹配模型，请清空筛选关键词", "  No matching models; clear filter keyword"),
            theme::faint(),
        ));
    } else {
        let clamped_sel = selected_row.min(filtered.len().saturating_sub(1));
        let scroll = if clamped_sel >= list_rows { clamped_sel + 1 - list_rows } else { 0 };
        let end = (scroll + list_rows).min(filtered.len());
        let id_col_w = (usize::from(inner.width) * 42 / 100).clamp(18, 38);

        for (offset, &model_idx) in filtered[scroll..end].iter().enumerate() {
            let row_idx = scroll + offset;
            let Some(m) = models.get(model_idx) else {
                continue;
            };
            let is_sel = row_idx == clamped_sel;
            let bg = if is_sel { p.row_focus_bg } else { p.panel_bg };
            let marker = if is_sel { "▸" } else { " " };
            let check = if m.selected { "[x]" } else { "[ ]" };
            let id_clipped = linebreak::clip(&m.id, id_col_w as u16);
            let id_pad = " ".repeat(id_col_w.saturating_sub(id_clipped.width()));
            let badge_room = usize::from(inner.width).saturating_sub(id_col_w + 9);
            let badge = linebreak::clip(&m.metadata_badge(), badge_room as u16);
            let used = 7 + id_clipped.width() + id_pad.width() + badge.width();
            let trail = " ".repeat(usize::from(inner.width).saturating_sub(used));

            let check_style = Style::new().fg(if m.selected { p.good } else { p.faint }).bg(bg);
            let mut id_style = Style::new()
                .fg(if m.is_non_chat { p.faint } else { p.text })
                .bg(bg)
                .add_modifier(if is_sel { Modifier::BOLD } else { Modifier::empty() });
            if is_sel && transparent {
                id_style = id_style.add_modifier(Modifier::UNDERLINED);
            }
            let badge_style = Style::new().fg(if m.reasoning { p.accent } else { p.dim }).bg(bg);

            lines.push(Line::from(vec![
                Span::styled(format!(" {marker} "), Style::new().fg(p.accent).bg(bg)),
                Span::styled(format!("{check} "), check_style),
                Span::styled(id_clipped, id_style),
                Span::styled(id_pad, Style::new().bg(bg)),
                Span::styled(badge, badge_style),
                Span::styled(trail, Style::new().bg(bg)),
            ]));
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
    cursor_pos
}
