//! 【供应商接入】【/connect TUI 交互弹窗】渲染三步紧凑圆角向导（选择预设 -> 填写 URL/Key
//! 表单与粘贴 -> 动态拉取旋转动画 -> 自动补全元信息后的模型多选表格），遵循主题体系与零 Emoji 规范。

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::{ConnectModalState, ConnectStep};
use crate::linebreak;
use crate::theme;

use super::connect_modal_models::draw_select_models;

/// 绘制居中的 `/connect` 供应商接入向导弹窗。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `full`: 终端整屏矩形
/// - `modal`: 当前接入向导状态
///
/// 返回:
/// - 处于文本输入焦点时返回硬件光标坐标 `(col, row)`，否则返回 `None`
pub fn draw(
    frame: &mut Frame,
    full: Rect,
    modal: &ConnectModalState,
    lang: crate::i18n::UiLang,
) -> Option<(u16, u16)> {
    match &modal.step {
        ConnectStep::ChoosePreset { presets, selected } => {
            draw_choose_preset(frame, full, presets, *selected, lang);
            None
        }
        ConnectStep::EditForm {
            focused,
            provider_id,
            protocol,
            base_url,
            api_key,
            show_key,
            error,
            manual_mode,
            manual_model_id,
        } => draw_edit_form(
            frame,
            full,
            *focused,
            provider_id,
            *protocol,
            base_url,
            api_key,
            *show_key,
            error.as_deref(),
            *manual_mode,
            manual_model_id,
            lang,
        ),
        ConnectStep::Fetching {
            provider_id,
            base_url,
            started_at,
            status_text,
            ..
        } => {
            draw_fetching(frame, full, provider_id, base_url, *started_at, status_text, lang);
            None
        }
        ConnectStep::SelectModels {
            provider_id,
            base_url,
            api,
            models,
            selected_row,
            filter,
            filtering,
            catalog_enriched_count,
            ..
        } => draw_select_models(
            frame,
            full,
            modal,
            provider_id,
            base_url,
            api.as_str(),
            models,
            *selected_row,
            filter,
            *filtering,
            *catalog_enriched_count,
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

fn draw_choose_preset(
    frame: &mut Frame,
    full: Rect,
    presets: &[crate::app::ConnectPreset],
    selected: usize,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::t;
    let p = theme::palette();
    let visible_rows = presets.len().clamp(4, 12) as u16;
    let popup = centered_popup(full, 80, visible_rows + 6);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![
        Span::styled(t(lang, " 接入模型供应商 ", " Connect Provider "), theme::accent_bold()),
        Span::styled(
            t(lang, "· 1/3 选择预设或已配置供应商 ", "· 1/3 Choose Preset or Configured "),
            theme::dim(),
        ),
    ]);
    let footer = Line::from(Span::styled(
        t(lang, " ↑↓ 选择 · Enter 下一步 · Esc 关闭 ", " ↑↓ Select · Enter Next · Esc Close "),
        theme::faint(),
    ))
    .alignment(Alignment::Right);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(title)
        .title_bottom(footer)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.height < 3 || inner.width < 16 {
        return;
    }

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(usize::from(inner.height));
    lines.push(Line::styled(
        t(
            lang,
            "  选择常用供应商模板或直接自定义 Base URL，接入后将自动拉取并补全模型元信息：",
            "  Pick a provider preset or custom Base URL; models and metadata auto-fetch on connect:",
        ),
        theme::dim(),
    ));
    lines.push(Line::raw(""));

    let max_list = usize::from(inner.height.saturating_sub(2)).max(1);
    let scroll = if selected >= max_list {
        selected + 1 - max_list
    } else {
        0
    };
    let end = (scroll + max_list).min(presets.len());

    let transparent = p.row_focus_bg == ratatui::style::Color::Reset;
    for (idx, item) in presets[scroll..end].iter().enumerate() {
        let abs_idx = scroll + idx;
        let is_sel = abs_idx == selected;
        let row_bg = if is_sel { p.row_focus_bg } else { p.panel_bg };
        let marker = if is_sel { " ▸ " } else { "   " };
        let badge_text = format!(" [{}]", item.badge);
        let badge_w = badge_text.width();
        let avail_left = usize::from(inner.width).saturating_sub(badge_w + 4);
        let label_budget = (avail_left / 2).max(16).min(avail_left).max(4);
        let label_str = linebreak::clip(&item.label, label_budget as u16);
        let remain = avail_left.saturating_sub(label_str.width() + 3);
        let detail_str = if remain >= 8 {
            format!(" · {}", linebreak::clip(&item.detail, remain as u16))
        } else {
            String::new()
        };
        let used_w = 3 + label_str.width() + detail_str.width() + badge_w;
        let pad = " ".repeat(usize::from(inner.width).saturating_sub(used_w));

        let badge_style = if item.is_existing {
            Style::new().fg(p.good).bg(row_bg)
        } else if item.badge == "推荐" || item.badge == "Recommended" {
            Style::new().fg(p.accent).bg(row_bg)
        } else {
            Style::new().fg(p.faint).bg(row_bg)
        };
        let label_style = if is_sel {
            let s = Style::new()
                .fg(p.text)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD);
            if transparent {
                s.add_modifier(Modifier::UNDERLINED)
            } else {
                s
            }
        } else {
            Style::new().fg(p.text).bg(row_bg)
        };
        lines.push(Line::from(vec![
            Span::styled(marker, Style::new().fg(p.accent).bg(row_bg)),
            Span::styled(label_str, label_style),
            Span::styled(detail_str, Style::new().fg(p.dim).bg(row_bg)),
            Span::styled(pad, Style::new().bg(row_bg)),
            Span::styled(badge_text, badge_style),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

#[allow(clippy::too_many_arguments)]
fn draw_edit_form(
    frame: &mut Frame,
    full: Rect,
    focused: usize,
    provider_id: &str,
    protocol: crate::kernel::discovery::ProtocolChoice,
    base_url: &str,
    api_key: &str,
    show_key: bool,
    error: Option<&str>,
    manual_mode: bool,
    manual_model_id: &str,
    lang: crate::i18n::UiLang,
) -> Option<(u16, u16)> {
    use crate::i18n::t;
    let p = theme::palette();
    let extra_err = if error.is_some() { 2 } else { 0 };
    let extra_manual = if manual_mode { 3 } else { 0 };
    let popup = centered_popup(full, 82, 15 + extra_err + extra_manual);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![
        Span::styled(t(lang, " 接入模型供应商 ", " Connect Provider "), theme::accent_bold()),
        Span::styled(t(lang, "· 2/3 填写连接参数 ", "· 2/3 Connection Settings "), theme::dim()),
    ]);
    let hint = if manual_mode {
        t(
            lang,
            " 输入模型 ID 后 Enter 自动补全并继续 · Esc 取消手工模式 ",
            " Enter model ID to auto-enrich & continue · Esc Exit manual ",
        )
    } else {
        t(
            lang,
            " Tab/↑↓ 切项 · ←→ 换协议 · Ctrl+V 粘贴 · Ctrl+R 显隐密钥 · Enter 自动拉取 ",
            " Tab/↑↓ Field · ←→ Protocol · Ctrl+V Paste · Ctrl+R Toggle Key · Enter Fetch ",
        )
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(title)
        .title_bottom(Line::from(Span::styled(hint, theme::faint())).alignment(Alignment::Right))
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.height < 6 || inner.width < 24 {
        return None;
    }

    let masked_key = if show_key || api_key.starts_with('$') {
        api_key.to_string()
    } else {
        mask_secret(api_key)
    };
    let field_defs: [(&str, String, &str); 4] = [
        (
            t(lang, "供应商 ID", "Provider ID"),
            provider_id.to_string(),
            t(lang, "留空则按 Base URL 自动推导", "Leave empty to infer from Base URL"),
        ),
        (
            t(lang, "协议类型", "Protocol"),
            format!(
                "◂ {} ▸",
                if matches!(protocol, crate::kernel::discovery::ProtocolChoice::Auto)
                    && crate::i18n::is_en(lang)
                {
                    "auto (detect)"
                } else {
                    protocol.label()
                }
            ),
            t(lang, "左右键切换", "Use ←→ to switch"),
        ),
        (
            "Base URL",
            base_url.to_string(),
            t(lang, "如 https://api.openai.com/v1", "e.g. https://api.openai.com/v1"),
        ),
        (
            "API Key",
            masked_key,
            t(
                lang,
                "直接粘贴密钥或填 $ENV_VAR（本地可留空）",
                "Paste key or $ENV_VAR (optional for local)",
            ),
        ),
    ];

    let label_col = 12usize;
    let val_room = usize::from(inner.width).saturating_sub(label_col + 5).max(8);
    let transparent = p.row_focus_bg == ratatui::style::Color::Reset;
    // 矮终端（inner.height < 所需完整行数）自动启用紧凑模式，省略空分隔行确保全部字段与错误提示可见
    let full_need = 11 + usize::from(manual_mode) * 2;
    let compact = usize::from(inner.height) < full_need;
    let show_intro = usize::from(inner.height) >= if compact { 7 + usize::from(manual_mode) } else { full_need };
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut cursor_pos: Option<(u16, u16)> = None;

    if show_intro {
        lines.push(Line::styled(
            linebreak::clip(
                t(
                    lang,
                    "  填入 Base URL 与 API Key 后按 Enter，自动拉取 /models 并补全上下文、思考变体与能力：",
                    "  Fill Base URL and API Key then press Enter to fetch /models and enrich metadata:",
                ),
                inner.width.saturating_sub(1),
            ),
            theme::dim(),
        ));
        if !compact {
            lines.push(Line::raw(""));
        }
    }

    for (idx, (label, val, placeholder)) in field_defs.iter().enumerate() {
        let is_active = !manual_mode && idx == focused;
        let bg = if is_active { p.row_focus_bg } else { p.panel_bg };
        let marker = if is_active { " ▸ " } else { "   " };
        let label_pad = " ".repeat(label_col.saturating_sub(label.width()));

        let (display_text, val_style) = if val.is_empty() {
            let mut s = Style::new().fg(p.faint).bg(bg);
            if is_active && transparent {
                s = s.add_modifier(Modifier::UNDERLINED);
            }
            (linebreak::clip(placeholder, val_room as u16), s)
        } else {
            let mut s = Style::new()
                .fg(if idx == 1 { p.accent } else { p.text })
                .bg(bg);
            if is_active {
                s = s.add_modifier(Modifier::BOLD);
                if transparent {
                    s = s.add_modifier(Modifier::UNDERLINED);
                }
            }
            (tail_clip(val, val_room), s)
        };

        let row_y = inner.y.saturating_add(lines.len() as u16);
        if is_active && idx != 1 && row_y < inner.bottom() {
            let cur_x = inner.x
                + 3
                + label_col as u16
                + 2
                + (if val.is_empty() {
                    0
                } else {
                    display_text.width() as u16
                });
            cursor_pos = Some((cur_x.min(inner.right().saturating_sub(1)), row_y));
        }

        let used_w = 3 + label_col + 2 + display_text.width();
        let trail = " ".repeat(usize::from(inner.width).saturating_sub(used_w));
        lines.push(Line::from(vec![
            Span::styled(marker, Style::new().fg(p.accent).bg(bg)),
            Span::styled(
                format!("{label}{label_pad}: "),
                Style::new().fg(if is_active { p.accent } else { p.dim }).bg(bg),
            ),
            Span::styled(display_text, val_style),
            Span::styled(trail, Style::new().bg(bg)),
        ]));
        if !compact {
            lines.push(Line::raw(""));
        }
    }

    if manual_mode {
        let bg = p.row_focus_bg;
        let manual_label = t(lang, "手工模型 ID : ", "Manual Model: ");
        let display_val = if manual_model_id.is_empty() {
            linebreak::clip(
                t(
                    lang,
                    "输入模型 ID（如 claude-sonnet-4-6 或 gpt-5）",
                    "Enter model ID (e.g. claude-sonnet-4-6 or gpt-5)",
                ),
                val_room as u16,
            )
        } else {
            tail_clip(manual_model_id, val_room)
        };
        let row_y = inner.y.saturating_add(lines.len() as u16);
        if row_y < inner.bottom() {
            let cur_x = inner.x
                + 3
                + manual_label.width() as u16
                + (if manual_model_id.is_empty() {
                    0
                } else {
                    display_val.width() as u16
                });
            cursor_pos = Some((cur_x.min(inner.right().saturating_sub(1)), row_y));
        }
        let used_w = 3 + manual_label.width() + display_val.width();
        let trail = " ".repeat(usize::from(inner.width).saturating_sub(used_w));
        let mut m_style = Style::new()
            .fg(if manual_model_id.is_empty() {
                p.faint
            } else {
                p.text
            })
            .bg(bg);
        if transparent {
            m_style = m_style.add_modifier(Modifier::UNDERLINED);
        }
        lines.push(Line::from(vec![
            Span::styled(" ▸ ", Style::new().fg(p.warn).bg(bg)),
            Span::styled(manual_label, Style::new().fg(p.warn).bg(bg)),
            Span::styled(display_val, m_style),
            Span::styled(trail, Style::new().bg(bg)),
        ]));
        if !compact {
            lines.push(Line::raw(""));
        }
    }

    if let Some(err) = error {
        lines.push(Line::from(vec![
            Span::styled("  ✕ ", theme::error()),
            Span::styled(
                linebreak::clip(err, inner.width.saturating_sub(5)),
                theme::error(),
            ),
        ]));
    } else if lines.len() < usize::from(inner.height) {
        lines.push(Line::styled(
            linebreak::clip(
                t(
                    lang,
                    "  提示：若目标中转站关闭了 /models，可随时按 Ctrl+M 手工填写单个模型 ID 并自动补全元信息",
                    "  Tip: if /models is disabled on the relay, press Ctrl+M to enter a single model ID",
                ),
                inner.width.saturating_sub(1),
            ),
            theme::faint(),
        ));
    }

    frame.render_widget(Paragraph::new(lines), inner);
    cursor_pos
}

fn draw_fetching(
    frame: &mut Frame,
    full: Rect,
    provider_id: &str,
    base_url: &str,
    started_at: std::time::Instant,
    status_text: &str,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::{is_en, t};
    let p = theme::palette();
    let popup = centered_popup(full, 74, 10);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![
        Span::styled(t(lang, " 接入模型供应商 ", " Connect Provider "), theme::accent_bold()),
        Span::styled(t(lang, "· 正在自动探测 ", "· Probing… "), theme::warn()),
    ]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(title)
        .title_bottom(
            Line::from(Span::styled(
                t(lang, " Esc 取消并返回修改 ", " Esc Cancel & Back "),
                theme::faint(),
            ))
            .alignment(Alignment::Right),
        )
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
        format!("Provider: {provider_id} · {base_url} · {secs}s")
    } else {
        format!("供应商：{provider_id} · {base_url} · 已耗时 {secs}s")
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
}

fn mask_secret(raw: &str) -> String {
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
