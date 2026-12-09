//! 【供应商接入】【/connect 更多供应商全目录搜索浮层】独立承载 `models.dev` 全目录的实时模糊搜索框、
//! 状态徽章（已配置 / 已找到环境变量 / 模型数）与上下溢出提示渲染。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::CatalogOverlayState;
use crate::i18n::{UiLang, is_en, t};
use crate::kernel::discovery::detect_env_key;
use crate::linebreak;
use crate::theme;

use super::HoverTarget;
use super::connect_modal::{centered_popup, compute_window, focused_text_style, tail_clip};
use super::overlay_hits::{ConnectModalHits, OverlayFooterAction, build_right_hint_line};

/// 绘制「更多供应商…」全目录模糊搜索浮层（打开即处于搜索输入态）。
pub(super) fn draw_catalog_overlay(
    frame: &mut Frame,
    full: Rect,
    overlay: &CatalogOverlayState,
    hover: &HoverTarget,
    lang: UiLang,
) -> (ConnectModalHits, Option<(u16, u16)>) {
    let p = theme::palette();
    let en = is_en(lang);
    let filtered = overlay.filtered_indices();
    let popup = centered_popup(full, 88, (filtered.len().clamp(8, 16) as u16) + 7);
    frame.render_widget(Clear, popup);

    let mut title_spans = vec![
        Span::styled(t(lang, " 更多供应商 ", " More Providers "), theme::accent_bold()),
        Span::styled(
            if en {
                format!("· {} in catalog ", overlay.entries.len())
            } else {
                format!("· 共 {} 家目录 ", overlay.entries.len())
            },
            theme::dim(),
        ),
    ];
    if overlay.loading_remote {
        title_spans.push(Span::styled(
            t(lang, "· 同步 models.dev… ", "· Syncing models.dev… "),
            theme::warn(),
        ));
    }
    let footer_segments: &[(&str, Option<OverlayFooterAction>)] = &[
        (t(lang, "打字模糊搜索 · ↑↓ 移动 · ", "Type to search · ↑↓ Move · "), None),
        (t(lang, "Enter 选择", "Enter Select"), Some(OverlayFooterAction::Confirm)),
        (" · ", None),
        (t(lang, "Esc 返回", "Esc Back"), Some(OverlayFooterAction::Close)),
    ];
    let (footer_line, footer_hits) = build_right_hint_line(
        popup,
        popup.bottom().saturating_sub(1),
        footer_segments,
        hover,
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(Line::from(title_spans))
        .title_bottom(footer_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut hits = ConnectModalHits {
        popup,
        footer_actions: footer_hits,
        ..ConnectModalHits::default()
    };
    if inner.height < 4 || inner.width < 20 {
        return (hits, None);
    }

    let transparent = p.row_focus_bg == ratatui::style::Color::Reset;
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(usize::from(inner.height));

    // 1. 顶部实时搜索框
    let lead = "  / ";
    let room = usize::from(inner.width).saturating_sub(lead.width() + 2).max(6);
    let shown_q = if overlay.query.is_empty() {
        linebreak::clip(
            t(lang, "输入供应商名称、编号或域名…", "Search provider name, ID, or host…"),
            room as u16,
        )
    } else {
        tail_clip(&overlay.query, room)
    };
    let cursor_x = inner.x
        + lead.width() as u16
        + if overlay.query.is_empty() {
            0
        } else {
            shown_q.width() as u16
        };
    let cursor_pos = Some((cursor_x.min(inner.right().saturating_sub(1)), inner.y));
    let q_style = Style::new()
        .fg(if overlay.query.is_empty() { p.faint } else { p.text })
        .bg(p.row_focus_bg);
    let q_trail =
        " ".repeat(usize::from(inner.width).saturating_sub(lead.width() + shown_q.width()));
    lines.push(Line::from(vec![
        Span::styled(lead, Style::new().fg(p.accent).bg(p.row_focus_bg)),
        Span::styled(shown_q, q_style),
        Span::styled(q_trail, Style::new().bg(p.row_focus_bg)),
    ]));
    lines.push(Line::styled("─".repeat(usize::from(inner.width)), theme::faint()));

    // 2. 匹配供应商列表与溢出计数
    let body_budget = usize::from(inner.height).saturating_sub(2).max(1);
    if filtered.is_empty() {
        lines.push(Line::styled(
            t(lang, "  未找到匹配的供应商", "  No matching providers"),
            theme::faint(),
        ));
    } else {
        let clamped_sel = overlay.selected.min(filtered.len().saturating_sub(1));
        let (scroll, visible_cap, above_hint, below_hint) =
            compute_window(filtered.len(), clamped_sel, body_budget);
        if above_hint > 0 {
            lines.push(Line::styled(
                if en {
                    format!("  ↑ {above_hint} more above")
                } else {
                    format!("  ↑ 上方还有 {above_hint} 项")
                },
                theme::faint(),
            ));
        }
        let end = (scroll + visible_cap).min(filtered.len());
        for (offset, &entry_idx) in filtered[scroll..end].iter().enumerate() {
            let view_idx = scroll + offset;
            let Some(entry) = overlay.entries.get(entry_idx) else {
                continue;
            };
            let is_sel = view_idx == clamped_sel;
            let row_bg = if is_sel { p.row_focus_bg } else { p.panel_bg };
            let screen_y = inner.y.saturating_add(lines.len() as u16);
            if screen_y < inner.bottom() {
                hits.list_items
                    .push((Rect::new(inner.x, screen_y, inner.width, 1), view_idx));
            }
            let detected = entry
                .env_var
                .as_deref()
                .and_then(|v| detect_env_key(&[v]));
            let is_saved = overlay
                .configured_ids
                .contains(&entry.id.to_ascii_lowercase());
            let badge = if is_saved {
                format!(" [{}]", t(lang, "已配置", "Saved"))
            } else if let Some(env) = &detected {
                if en {
                    format!(" [Found ${env}]")
                } else {
                    format!(" [已找到 ${env}]")
                }
            } else if entry.model_count > 0 {
                if en {
                    format!(" [{} models]", entry.model_count)
                } else {
                    format!(" [{} 模型]", entry.model_count)
                }
            } else {
                format!(" [{}]", entry.protocol.label())
            };
            let avail_left = usize::from(inner.width).saturating_sub(badge.width() + 4);
            let title_text = if entry.name.eq_ignore_ascii_case(&entry.id) {
                entry.name.clone()
            } else {
                format!("{} ({})", entry.name, entry.id)
            };
            let label_budget = (avail_left * 50 / 100).max(16).min(avail_left).max(4);
            let label_str = linebreak::clip(&title_text, label_budget as u16);
            let remain = avail_left.saturating_sub(label_str.width() + 3);
            let url_str = if remain >= 8 {
                format!(" · {}", linebreak::clip(&entry.base_url, remain as u16))
            } else {
                String::new()
            };
            let used_w = 3 + label_str.width() + url_str.width() + badge.width();
            let pad = " ".repeat(usize::from(inner.width).saturating_sub(used_w));
            let badge_style = if is_saved {
                Style::new().fg(p.good).bg(row_bg)
            } else if detected.is_some() {
                Style::new().fg(p.accent).bg(row_bg)
            } else {
                Style::new().fg(p.faint).bg(row_bg)
            };
            lines.push(Line::from(vec![
                Span::styled(
                    if is_sel { " ▸ " } else { "   " },
                    Style::new().fg(p.accent).bg(row_bg),
                ),
                Span::styled(
                    label_str,
                    focused_text_style(is_sel, transparent, p.text, row_bg),
                ),
                Span::styled(url_str, Style::new().fg(p.dim).bg(row_bg)),
                Span::styled(pad, Style::new().bg(row_bg)),
                Span::styled(badge, badge_style),
            ]));
        }
        if below_hint > 0 {
            lines.push(Line::styled(
                if en {
                    format!("  ↓ {below_hint} more below")
                } else {
                    format!("  ↓ 下方还有 {below_hint} 项")
                },
                theme::faint(),
            ));
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
    (hits, cursor_pos)
}
