//! 【供应商接入】【/connect 模型勾选表格】独立承载接入向导第 3/3 步的模型模糊筛选、
//! 勾选、默认模型固定、上下溢出提示、双语元信息列与鼠标点击热区。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::{ConnectModalState, ProbeSuccessKind};
use crate::i18n::{UiLang, is_en, t};
use crate::linebreak;
use crate::theme;

use super::HoverTarget;
use super::connect_modal::{centered_popup, compute_window, tail_clip};
use super::overlay_hits::{ConnectModalHits, OverlayFooterAction, build_right_hint_line};

/// 渲染 `/connect` 3/3 步的模型多选确认表格，返回鼠标热区与筛选输入态硬件光标位置。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_select_models(
    frame: &mut Frame,
    full: Rect,
    modal: &ConnectModalState,
    provider_id: &str,
    base_url: &str,
    api_label: &str,
    models: &[crate::kernel::discovery::DiscoveredModel],
    default_model_id: Option<&str>,
    selected_row: usize,
    filter: &str,
    filtering: bool,
    catalog_enriched_count: usize,
    probe_kind: &ProbeSuccessKind,
    hover: &HoverTarget,
    lang: UiLang,
) -> (ConnectModalHits, Option<(u16, u16)>) {
    let p = theme::palette();
    let en = is_en(lang);
    let filtered = modal.filtered_model_indices();
    let want_h = (filtered.len().clamp(6, 16) as u16) + 9;
    let popup = centered_popup(full, 98, want_h);
    frame.render_widget(Clear, popup);

    let checked_count = models.iter().filter(|m| m.selected).count();
    let title = Line::from(vec![
        Span::styled(
            if en {
                format!(" Connect {provider_id} ")
            } else {
                format!(" 接入 {provider_id} ")
            },
            theme::accent_bold(),
        ),
        Span::styled(
            if en {
                format!("· 3/3 Select Models ({checked_count}/{}) ", models.len())
            } else {
                format!("· 3/3 确认模型（已选 {checked_count}/{}） ", models.len())
            },
            theme::good(),
        ),
    ]);
    let footer_segments: &[(&str, Option<OverlayFooterAction>)] = if filtering {
        &[
            (t(lang, "输入模糊筛选 · ↑↓ 移动 · ", "Type fuzzy filter · ↑↓ Move · "), None),
            (t(lang, "Enter/Esc 结束筛选", "Enter/Esc Done"), Some(OverlayFooterAction::Confirm)),
        ]
    } else {
        &[
            (
                t(
                    lang,
                    "Space 勾选 · D 设默认 · A 全选 · C 上下文 · T 思考 · / 筛选 · ",
                    "Space Toggle · D Default · A Chat · C Ctx · T Effort · / Filter · ",
                ),
                None,
            ),
            (t(lang, "Enter 保存", "Enter Save"), Some(OverlayFooterAction::Confirm)),
            (" · ", None),
            (t(lang, "Esc 返回", "Esc Back"), Some(OverlayFooterAction::Close)),
        ]
    };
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
        .title_top(title)
        .title_bottom(footer_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut hits = ConnectModalHits {
        popup,
        footer_actions: footer_hits,
        ..ConnectModalHits::default()
    };
    if inner.height < 6 || inner.width < 28 {
        return (hits, None);
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    // 1. 顶部连接成功绿字摘要 + 接口地址与目录补全统计
    let status_banner = match probe_kind {
        ProbeSuccessKind::Listed { total } => {
            if en {
                format!("  ✓ Connected · {total} model(s) listed · {catalog_enriched_count} enriched")
            } else {
                format!("  ✓ 连接成功 · 发现 {total} 个模型（公开目录补全 {catalog_enriched_count} 个）")
            }
        }
        ProbeSuccessKind::SingleRequest { latency_ms } => {
            if en {
                format!("  ✓ Probe passed · latency {latency_ms}ms · metadata enriched")
            } else {
                format!("  ✓ 单模型连通性验证通过 · 延迟 {latency_ms}ms · 已自动补全元信息")
            }
        }
        ProbeSuccessKind::SavedAnyway => {
            t(
                lang,
                "  ✓ 已跳过在线探测（仍然保存），确认后写入 models.json",
                "  ✓ Skipped live probe (Save Anyway); press Enter to write models.json",
            )
            .to_string()
        }
    };
    lines.push(Line::styled(
        linebreak::clip(&status_banner, inner.width.saturating_sub(1)),
        theme::good(),
    ));
    let endpoint_line = format!("  {base_url}  [{api_label}]");
    lines.push(Line::styled(
        linebreak::clip(&endpoint_line, inner.width.saturating_sub(1)),
        theme::dim(),
    ));

    // 2. 顶部固定筛选栏
    let transparent = p.row_focus_bg == ratatui::style::Color::Reset;
    let filter_bg = if filtering { p.row_focus_bg } else { p.panel_bg };
    let filter_y = inner.y.saturating_add(lines.len() as u16);
    let filter_label = t(lang, "  筛选: ", "  Filter: ");
    let filter_label_w = filter_label.width();
    let filter_room = usize::from(inner.width).saturating_sub(filter_label_w + 2).max(6);
    let filter_display = if filter.is_empty() && !filtering {
        linebreak::clip(
            t(lang, "按 / 模糊搜索模型…", "Press / to fuzzy-filter models…"),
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

    // 3. 模型勾选清单、默认标签、双语元信息列与上下溢出计数
    let list_budget = usize::from(inner.height).saturating_sub(4).max(1);
    if filtered.is_empty() {
        lines.push(Line::styled(
            t(
                lang,
                "  未找到匹配模型，按 Esc 清空筛选关键词",
                "  No matching models; press Esc to clear filter",
            ),
            theme::faint(),
        ));
    } else {
        let clamped_sel = selected_row.min(filtered.len().saturating_sub(1));
        let (scroll, visible_cap, above_hint, below_hint) =
            compute_window(filtered.len(), clamped_sel, list_budget);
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
        let id_col_w = (usize::from(inner.width) * 40 / 100).clamp(18, 36);

        for (offset, &model_idx) in filtered[scroll..end].iter().enumerate() {
            let row_idx = scroll + offset;
            let Some(m) = models.get(model_idx) else {
                continue;
            };
            let is_sel = row_idx == clamped_sel;
            let bg = if is_sel { p.row_focus_bg } else { p.panel_bg };
            let screen_y = inner.y.saturating_add(lines.len() as u16);
            if screen_y < inner.bottom() {
                hits.list_items
                    .push((Rect::new(inner.x, screen_y, inner.width, 1), row_idx));
            }
            let marker = if is_sel { "▸" } else { " " };
            let check = if m.selected { "[x]" } else { "[ ]" };
            let is_default = default_model_id.is_some_and(|d| d == m.id);
            let default_tag = if is_default {
                if en { " [Default]" } else { " [默认]" }
            } else {
                ""
            };
            let id_budget = id_col_w.saturating_sub(default_tag.width()).max(8);
            let id_clipped = linebreak::clip(&m.id, id_budget as u16);
            let id_pad =
                " ".repeat(id_col_w.saturating_sub(id_clipped.width() + default_tag.width()));
            let badge_room = usize::from(inner.width).saturating_sub(id_col_w + 9);
            let badge = linebreak::clip(&m.metadata_badge_for_lang(en), badge_room as u16);
            let used = 7 + id_clipped.width() + default_tag.width() + id_pad.width() + badge.width();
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
                Span::styled(default_tag, Style::new().fg(p.good).bg(bg)),
                Span::styled(id_pad, Style::new().bg(bg)),
                Span::styled(badge, badge_style),
                Span::styled(trail, Style::new().bg(bg)),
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
