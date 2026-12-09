//! 【供应商接入】【/connect TUI 交互弹窗】渲染分组供应商选择页、全目录模糊搜索浮层与探测进度页，
//! 并将第 2 步连接参数表单与第 3 步模型多选表委派给独立子模块，保持零 Emoji、主题一致与完整鼠标热区。

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::{ConnectModalState, ConnectRow, ConnectStep};
use crate::i18n::{UiLang, is_en, t};
use crate::linebreak;
use crate::theme;

use super::HoverTarget;
use super::connect_modal_catalog::draw_catalog_overlay;
use super::connect_modal_form::draw_edit_form;
use super::connect_modal_models::draw_select_models;
use super::overlay_hits::{ConnectModalHits, OverlayFooterAction, build_right_hint_line};

/// 绘制居中的 `/connect` 供应商接入向导弹窗并返回鼠标热区与硬件光标位置。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `full`: 终端整屏矩形
/// - `modal`: 当前接入向导状态
/// - `hover`: 当前全局鼠标悬停目标
/// - `lang`: 当前界面语言
///
/// 返回:
/// - `(ConnectModalHits, Option<(col, row)>)`
pub fn draw(
    frame: &mut Frame,
    full: Rect,
    modal: &ConnectModalState,
    hover: &HoverTarget,
    lang: UiLang,
) -> (ConnectModalHits, Option<(u16, u16)>) {
    match &modal.step {
        ConnectStep::ChoosePreset {
            rows,
            selected,
            filter,
            filtering,
            local_probing,
            confirm_delete,
        } => draw_choose_preset(
            frame,
            full,
            modal,
            rows,
            *selected,
            filter,
            *filtering,
            *local_probing,
            confirm_delete.as_deref(),
            hover,
            lang,
        ),
        ConnectStep::CatalogOverlay(overlay) => {
            draw_catalog_overlay(frame, full, overlay, hover, lang)
        }
        ConnectStep::EditForm(form) => draw_edit_form(frame, full, form, hover, lang),
        ConnectStep::Fetching {
            form,
            started_at,
            status_text,
            ..
        } => {
            let hits = draw_fetching(
                frame,
                full,
                &form.provider_name,
                &form.base_url,
                *started_at,
                status_text,
                hover,
                lang,
            );
            (hits, None)
        }
        ConnectStep::SelectModels {
            provider_id,
            base_url,
            api,
            models,
            default_model_id,
            selected_row,
            filter,
            filtering,
            catalog_enriched_count,
            probe_kind,
            ..
        } => draw_select_models(
            frame,
            full,
            modal,
            provider_id,
            base_url,
            api.as_str(),
            models,
            default_model_id.as_deref(),
            *selected_row,
            filter,
            *filtering,
            *catalog_enriched_count,
            probe_kind,
            hover,
            lang,
        ),
    }
}

pub(super) fn centered_popup(full: Rect, want_w: u16, want_h: u16) -> Rect {
    let max_w = full.width.max(1);
    let max_h = full.height.max(1);
    let w = want_w
        .min(full.width.saturating_sub(4).max(1))
        .max(36.min(max_w))
        .min(max_w);
    let h = want_h
        .min(full.height.saturating_sub(2).max(1))
        .max(10.min(max_h))
        .min(max_h);
    let x = full.x + full.width.saturating_sub(w) / 2;
    let y = full.y + full.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

#[allow(clippy::too_many_arguments)]
fn draw_choose_preset(
    frame: &mut Frame,
    full: Rect,
    modal: &ConnectModalState,
    rows: &[ConnectRow],
    selected: usize,
    filter: &str,
    filtering: bool,
    local_probing: bool,
    confirm_delete: Option<&str>,
    hover: &HoverTarget,
    lang: UiLang,
) -> (ConnectModalHits, Option<(u16, u16)>) {
    let p = theme::palette();
    let en = is_en(lang);
    let is_filtered = !filter.trim().is_empty();
    let filtered = modal.filtered_preset_row_indices();
    let total_rows = if is_filtered { filtered.len() } else { rows.len() };
    let extra_confirm = if confirm_delete.is_some() { 2 } else { 0 };
    let popup = centered_popup(full, 88, (total_rows.clamp(8, 16) as u16) + 7 + extra_confirm);
    frame.render_widget(Clear, popup);

    let mut title_spans = vec![
        Span::styled(t(lang, " 接入模型供应商 ", " Connect Provider "), theme::accent_bold()),
        Span::styled(
            t(lang, "· 1/3 选择供应商 ", "· 1/3 Choose Provider "),
            theme::dim(),
        ),
    ];
    if local_probing {
        title_spans.push(Span::styled(
            t(lang, "· 正在探测本机服务… ", "· Detecting local… "),
            theme::faint(),
        ));
    }

    let footer_segments: &[(&str, Option<OverlayFooterAction>)] = if filtering {
        &[
            (t(lang, "输入筛选 · ↑↓ 移动 · ", "Type filter · ↑↓ Move · "), None),
            (t(lang, "Enter 完成", "Enter Done"), Some(OverlayFooterAction::Confirm)),
            (" · ", None),
            (t(lang, "Esc 清空", "Esc Clear"), Some(OverlayFooterAction::Close)),
        ]
    } else if confirm_delete.is_some() {
        &[
            (t(lang, "Y/Enter 确认删除", "Y/Enter Delete"), Some(OverlayFooterAction::Confirm)),
            (" · ", None),
            (t(lang, "N/Esc 取消", "N/Esc Cancel"), Some(OverlayFooterAction::Close)),
        ]
    } else {
        &[
            (
                t(lang, "↑↓ 选择 · / 筛选 · R 快测 · D 删除 · ", "↑↓ Select · / Filter · R Test · D Delete · "),
                None,
            ),
            (t(lang, "Enter 下一步", "Enter Next"), Some(OverlayFooterAction::Confirm)),
            (" · ", None),
            (t(lang, "Esc 关闭", "Esc Close"), Some(OverlayFooterAction::Close)),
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

    // 1. 顶部固定筛选栏
    let filter_bg = if filtering { p.row_focus_bg } else { p.panel_bg };
    let filter_label = t(lang, "  筛选: ", "  Filter: ");
    let filter_label_w = filter_label.width();
    let filter_room = usize::from(inner.width).saturating_sub(filter_label_w + 2).max(6);
    let filter_display = if filter.is_empty() && !filtering {
        linebreak::clip(
            t(
                lang,
                "按 / 搜索供应商（支持已配置、常用模板与本机服务）…",
                "Press / to filter configured, featured, or local providers…",
            ),
            filter_room as u16,
        )
    } else {
        tail_clip(filter, filter_room)
    };
    let cursor_pos = filtering.then(|| {
        (
            (inner.x + filter_label_w as u16 + filter_display.width() as u16)
                .min(inner.right().saturating_sub(1)),
            inner.y,
        )
    });
    let mut f_style = Style::new()
        .fg(if filter.is_empty() && !filtering { p.faint } else { p.text })
        .bg(filter_bg);
    if filtering && transparent {
        f_style = f_style.add_modifier(Modifier::UNDERLINED);
    }
    let filter_trail = " ".repeat(
        usize::from(inner.width).saturating_sub(filter_label_w + filter_display.width()),
    );
    lines.push(Line::from(vec![
        Span::styled(filter_label, Style::new().fg(p.accent).bg(filter_bg)),
        Span::styled(filter_display, f_style),
        Span::styled(filter_trail, Style::new().bg(filter_bg)),
    ]));
    lines.push(Line::styled("─".repeat(usize::from(inner.width)), theme::faint()));

    // 2. 可滚供应商列表区域（含上下溢出计数提示）
    let confirm_rows = usize::from(confirm_delete.is_some()) * 2;
    let body_budget = usize::from(inner.height).saturating_sub(2 + confirm_rows).max(1);
    if total_rows == 0 {
        lines.push(Line::styled(
            t(
                lang,
                "  未找到匹配的供应商，按 Esc 清空筛选或打开「更多供应商…」",
                "  No matching providers; press Esc to clear filter",
            ),
            theme::faint(),
        ));
    } else {
        let clamped_sel = selected.min(total_rows.saturating_sub(1));
        let (scroll, visible_cap, above_hint, below_hint) =
            compute_window(total_rows, clamped_sel, body_budget);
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
        let end = (scroll + visible_cap).min(total_rows);
        let slice_indices: Vec<(usize, usize)> = if is_filtered {
            filtered[scroll..end]
                .iter()
                .enumerate()
                .map(|(off, &ri)| (scroll + off, ri))
                .collect()
        } else {
            (scroll..end).map(|i| (i, i)).collect()
        };
        for (view_idx, row_idx) in slice_indices {
            let Some(row) = rows.get(row_idx) else {
                continue;
            };
            let screen_y = inner.y.saturating_add(lines.len() as u16);
            let is_sel = view_idx == clamped_sel && row.selectable();
            if row.selectable() && screen_y < inner.bottom() {
                hits.list_items
                    .push((Rect::new(inner.x, screen_y, inner.width, 1), view_idx));
            }
            lines.push(render_connect_row(row, is_sel, inner.width, transparent, lang));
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

    // 3. 删除确认内联提示条
    if let Some(target_id) = confirm_delete {
        lines.push(Line::styled("─".repeat(usize::from(inner.width)), theme::faint()));
        let msg = if en {
            format!("  ✕ Remove configured provider `{target_id}`? Press Y/Enter to confirm, N/Esc to cancel")
        } else {
            format!("  ✕ 确认删除已配置供应商「{target_id}」？按 Y/Enter 确认，N/Esc 取消")
        };
        lines.push(Line::styled(
            linebreak::clip(&msg, inner.width.saturating_sub(1)),
            theme::error(),
        ));
    }

    frame.render_widget(Paragraph::new(lines), inner);
    (hits, cursor_pos)
}

fn render_connect_row(
    row: &ConnectRow,
    is_sel: bool,
    inner_w: u16,
    transparent: bool,
    lang: UiLang,
) -> Line<'static> {
    let p = theme::palette();
    match row {
        ConnectRow::Section(sec) => Line::styled(
            format!("  {}", sec.label(lang)),
            Style::new().fg(p.dim).add_modifier(Modifier::BOLD),
        ),
        ConnectRow::Provider(item) => {
            let row_bg = if is_sel { p.row_focus_bg } else { p.panel_bg };
            let marker = if is_sel { " ▸ " } else { "   " };
            let badge_text = format!(" [{}]", item.badge);
            let badge_w = badge_text.width();
            let avail_left = usize::from(inner_w).saturating_sub(badge_w + 4);
            let label_budget = (avail_left * 48 / 100).max(16).min(avail_left).max(4);
            let label_str = linebreak::clip(&item.label, label_budget as u16);
            let remain = avail_left.saturating_sub(label_str.width() + 3);
            let detail_str = if remain >= 8 {
                format!(" · {}", linebreak::clip(&item.detail, remain as u16))
            } else {
                String::new()
            };
            let used_w = 3 + label_str.width() + detail_str.width() + badge_w;
            let pad = " ".repeat(usize::from(inner_w).saturating_sub(used_w));

            let badge_style = if item.is_existing || item.is_active_provider {
                Style::new().fg(p.good).bg(row_bg)
            } else if item.detected_env.is_some() || item.is_local {
                Style::new().fg(p.accent).bg(row_bg)
            } else {
                Style::new().fg(p.faint).bg(row_bg)
            };
            let label_style = focused_text_style(is_sel, transparent, p.text, row_bg);
            Line::from(vec![
                Span::styled(marker, Style::new().fg(p.accent).bg(row_bg)),
                Span::styled(label_str, label_style),
                Span::styled(detail_str, Style::new().fg(p.dim).bg(row_bg)),
                Span::styled(pad, Style::new().bg(row_bg)),
                Span::styled(badge_text, badge_style),
            ])
        }
        ConnectRow::MoreCatalog => render_action_entry_row(
            t(lang, "更多供应商…", "More Providers…"),
            t(
                lang,
                "搜索 models.dev 全目录并一键预填",
                "Search full models.dev catalog & prefill",
            ),
            t(lang, "目录", "Catalog"),
            is_sel,
            inner_w,
            transparent,
        ),
        ConnectRow::Custom => render_action_entry_row(
            t(lang, "自定义 OpenAI 兼容 / 中转站…", "Custom OpenAI-Compatible / Relay…"),
            t(
                lang,
                "填写任意 Base URL、协议与 API Key",
                "Enter any Base URL, protocol & API Key",
            ),
            t(lang, "自定义", "Custom"),
            is_sel,
            inner_w,
            transparent,
        ),
    }
}

fn render_action_entry_row(
    label: &str,
    detail: &str,
    badge: &str,
    is_sel: bool,
    inner_w: u16,
    transparent: bool,
) -> Line<'static> {
    let p = theme::palette();
    let row_bg = if is_sel { p.row_focus_bg } else { p.panel_bg };
    let marker = if is_sel { " ▸ " } else { "   " };
    let badge_text = format!(" [{badge}]");
    let badge_w = badge_text.width();
    let avail_left = usize::from(inner_w).saturating_sub(badge_w + 4);
    let label_budget = (avail_left * 55 / 100).max(16).min(avail_left).max(4);
    let label_str = linebreak::clip(label, label_budget as u16);
    let remain = avail_left.saturating_sub(label_str.width() + 3);
    let detail_str = if remain >= 8 {
        format!(" · {}", linebreak::clip(detail, remain as u16))
    } else {
        String::new()
    };
    let used_w = 3 + label_str.width() + detail_str.width() + badge_w;
    let pad = " ".repeat(usize::from(inner_w).saturating_sub(used_w));
    Line::from(vec![
        Span::styled(marker, Style::new().fg(p.accent).bg(row_bg)),
        Span::styled(label_str, focused_text_style(is_sel, transparent, p.text, row_bg)),
        Span::styled(detail_str, Style::new().fg(p.dim).bg(row_bg)),
        Span::styled(pad, Style::new().bg(row_bg)),
        Span::styled(badge_text, Style::new().fg(p.accent).bg(row_bg)),
    ])
}

#[allow(clippy::too_many_arguments)]
fn draw_fetching(
    frame: &mut Frame,
    full: Rect,
    provider_label: &str,
    base_url: &str,
    started_at: std::time::Instant,
    status_text: &str,
    hover: &HoverTarget,
    lang: UiLang,
) -> ConnectModalHits {
    let p = theme::palette();
    let popup = centered_popup(full, 76, 10);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![
        Span::styled(t(lang, " 接入模型供应商 ", " Connect Provider "), theme::accent_bold()),
        Span::styled(t(lang, "· 正在自动探测 ", "· Probing… "), theme::warn()),
    ]);
    let footer_segments: &[(&str, Option<OverlayFooterAction>)] = &[
        (
            t(lang, "Esc 取消并返回修改", "Esc Cancel & Back"),
            Some(OverlayFooterAction::Close),
        ),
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
        .title_top(title)
        .title_bottom(footer_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let elapsed = started_at.elapsed();
    let secs = elapsed.as_secs();
    let mut status_spans = super::motion::probe_spans(super::motion::elapsed_ms(elapsed));
    status_spans.push(Span::raw("  "));
    let text_budget = inner
        .width
        .saturating_sub((super::motion::PROBE_WIDTH as u16) + 6)
        .max(6);
    status_spans.push(Span::styled(
        linebreak::clip(status_text, text_budget),
        Style::new().fg(p.text),
    ));
    let summary_line = if is_en(lang) {
        format!("Provider: {provider_label} · {base_url} · {secs}s")
    } else {
        format!("供应商：{provider_label} · {base_url} · 已耗时 {secs}s")
    };
    let lines = vec![
        Line::raw(""),
        Line::from(status_spans).alignment(Alignment::Center),
        Line::raw(""),
        Line::styled(
            linebreak::clip(&summary_line, inner.width.saturating_sub(4)),
            theme::dim(),
        )
        .alignment(Alignment::Center),
        Line::styled(
            t(
                lang,
                "正并发匹配 models.dev / OpenRouter / LiteLLM 目录补全上下文、最大输出与思考变体",
                "Enriching context window, max output, and reasoning variants via models.dev / OpenRouter / LiteLLM",
            ),
            theme::faint(),
        )
        .alignment(Alignment::Center),
    ];
    frame.render_widget(Paragraph::new(lines), inner);

    ConnectModalHits {
        popup,
        footer_actions: footer_hits,
        ..ConnectModalHits::default()
    }
}

/// 计算带上下溢出提示行的列表视口 `(scroll, visible_items, above_count, below_count)`。
pub(super) fn compute_window(
    total: usize,
    selected: usize,
    budget_rows: usize,
) -> (usize, usize, usize, usize) {
    if total <= budget_rows || budget_rows <= 2 {
        let cap = budget_rows.max(1);
        let scroll = if selected >= cap { selected + 1 - cap } else { 0 };
        return (scroll, cap, 0, 0);
    }
    let mut cap = budget_rows.saturating_sub(2).max(1);
    let mut scroll = if selected >= cap {
        selected + 1 - cap
    } else {
        0
    };
    let max_scroll = total.saturating_sub(cap);
    scroll = scroll.min(max_scroll);
    let mut above = scroll;
    let mut below = total.saturating_sub(scroll + cap);
    if above == 0 && below > 0 {
        cap = (cap + 1).min(total);
        below = total.saturating_sub(scroll + cap);
    } else if below == 0 && above > 0 {
        cap = (cap + 1).min(total);
        scroll = total.saturating_sub(cap);
        above = scroll;
    }
    (scroll, cap, above, below)
}

pub(super) fn focused_text_style(
    is_sel: bool,
    transparent: bool,
    fg: ratatui::style::Color,
    bg: ratatui::style::Color,
) -> Style {
    let mut s = Style::new().fg(fg).bg(bg);
    if is_sel {
        s = s.add_modifier(Modifier::BOLD);
        if transparent {
            s = s.add_modifier(Modifier::UNDERLINED);
        }
    }
    s
}

pub(super) fn mask_secret(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    if chars.len() <= 8 {
        return "•".repeat(chars.len());
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}{}{tail}", "•".repeat((chars.len() - 8).min(16)))
}

pub(super) fn tail_clip(raw: &str, max_width: usize) -> String {
    if raw.width() <= max_width {
        return raw.to_string();
    }
    let chars: Vec<char> = raw.chars().collect();
    let mut acc = Vec::new();
    let mut w = 1usize;
    for &ch in chars.iter().rev() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
        if w + cw > max_width {
            break;
        }
        w += cw;
        acc.push(ch);
    }
    acc.reverse();
    let tail: String = acc.into_iter().collect();
    format!("…{tail}")
}
