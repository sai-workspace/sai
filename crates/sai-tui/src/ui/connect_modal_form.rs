//! 【供应商接入】【/connect 第 2 步连接参数表单】独立承载简洁预设表单、完整自定义表单、
//! 动态模型 ID 展开、显式「测试连接 →」与「仍然保存」动作按钮以及极矮终端自适应排版。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::{EditFormState, FormSlot};
use crate::i18n::{UiLang, is_en, t};
use crate::kernel::discovery::ProtocolChoice;
use crate::linebreak;
use crate::theme;

use super::HoverTarget;
use super::connect_modal::{centered_popup, focused_text_style, mask_secret, tail_clip};
use super::overlay_hits::{ConnectModalHits, OverlayFooterAction, build_right_hint_line};

/// 渲染 `/connect` 2/3 步连接参数表单并返回鼠标热区与文本光标位置。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `full`: 终端整屏矩形
/// - `form`: 当前表单状态
/// - `hover`: 当前全局鼠标悬停目标
/// - `lang`: 当前界面语言
///
/// 返回:
/// - `(ConnectModalHits, Option<(col, row)>)`
pub(super) fn draw_edit_form(
    frame: &mut Frame,
    full: Rect,
    form: &EditFormState,
    hover: &HoverTarget,
    lang: UiLang,
) -> (ConnectModalHits, Option<(u16, u16)>) {
    let p = theme::palette();
    let en = is_en(lang);
    let slots = form.slots();
    let extra_warn = usize::from(form.warning.is_some()) * 2;
    let extra_err = usize::from(form.error.is_some()) * 2;
    let extra_header = if form.concise { 3 } else { 2 };
    let want_h = ((slots.len() * 2) + extra_header + extra_warn + extra_err + 4).clamp(11, 24) as u16;
    let popup = centered_popup(full, 84, want_h);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![
        Span::styled(
            if en {
                format!(" Connect {} ", form.provider_name)
            } else {
                format!(" 接入 {} ", form.provider_name)
            },
            theme::accent_bold(),
        ),
        Span::styled(
            t(lang, "· 2/3 连接参数 ", "· 2/3 Connection Settings "),
            theme::dim(),
        ),
    ]);
    let footer_segments: &[(&str, Option<OverlayFooterAction>)] = &[
        (
            t(
                lang,
                "Tab/↑↓ 切项 · Ctrl+E 高级 · Ctrl+R 显隐 · Ctrl+V 粘贴 · ",
                "Tab/↑↓ Field · Ctrl+E Adv · Ctrl+R Key · Ctrl+V Paste · ",
            ),
            None,
        ),
        (t(lang, "Enter 执行", "Enter Go"), Some(OverlayFooterAction::Confirm)),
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
    if inner.height < 5 || inner.width < 24 {
        return (hits, None);
    }

    let label_col = 12usize;
    let val_room = usize::from(inner.width).saturating_sub(label_col + 6).max(8);
    let transparent = p.row_focus_bg == ratatui::style::Color::Reset;
    let full_need = slots.len() * 2 + usize::from(form.concise) * 2 + usize::from(form.warning.is_some()) + usize::from(form.error.is_some()) + 2;
    let compact = usize::from(inner.height) < full_need;
    let show_intro = usize::from(inner.height) >= slots.len() + usize::from(form.error.is_some()) + 2;

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut cursor_pos: Option<(u16, u16)> = None;

    // 1. 顶部说明或简洁模式只读供应商摘要
    if show_intro {
        if form.concise {
            let proto_text = protocol_display(form.protocol, lang);
            let summary = if en {
                format!("  Endpoint: {}  [{}]", form.base_url, proto_text)
            } else {
                format!("  地址：{}  [{}]", form.base_url, proto_text)
            };
            lines.push(Line::styled(
                linebreak::clip(&summary, inner.width.saturating_sub(1)),
                theme::dim(),
            ));
            if let Some(env) = &form.detected_env {
                let env_note = if en {
                    format!("  ✓ Detected environment key ${env} (prefilled; press Enter to test)")
                } else {
                    format!("  ✓ 已检测到环境变量 ${env}（已自动引用，直接按 Enter 即可测试）")
                };
                lines.push(Line::styled(
                    linebreak::clip(&env_note, inner.width.saturating_sub(1)),
                    theme::good(),
                ));
            } else if form.is_local {
                lines.push(Line::styled(
                    linebreak::clip(
                        t(
                            lang,
                            "  ✓ 本机服务无需 API Key，按 Enter 立即拉取已加载模型",
                            "  ✓ Local service requires no API Key; press Enter to fetch loaded models",
                        ),
                        inner.width.saturating_sub(1),
                    ),
                    theme::good(),
                ));
            }
            if !compact {
                lines.push(Line::raw(""));
            }
        } else {
            lines.push(Line::styled(
                linebreak::clip(
                    t(
                        lang,
                        "  填写 Base URL 与密钥后测试连接，将自动拉取 /models 并补全上下文、思考变体与能力：",
                        "  Fill Base URL and API Key then test to fetch /models and enrich metadata:",
                    ),
                    inner.width.saturating_sub(1),
                ),
                theme::dim(),
            ));
            if !compact {
                lines.push(Line::raw(""));
            }
        }
    }

    let auto_id_hint = form.auto_id();
    let masked_key = if form.show_key || form.api_key.starts_with('$') {
        form.api_key.clone()
    } else {
        mask_secret(&form.api_key)
    };

    // 2. 逐槽位渲染文本字段、协议选择器与显式动作行
    for &slot in &slots {
        let is_active = slot == form.focus;
        let bg = if is_active { p.row_focus_bg } else { p.panel_bg };
        let row_y = inner.y.saturating_add(lines.len() as u16);
        if row_y < inner.bottom() {
            hits.form_slots
                .push((Rect::new(inner.x, row_y, inner.width, 1), slot));
        }

        match slot {
            FormSlot::ProviderId | FormSlot::Protocol | FormSlot::BaseUrl | FormSlot::ApiKey | FormSlot::ModelId => {
                let (label, val, placeholder, is_text_input, is_accent_val) = match slot {
                    FormSlot::ProviderId => {
                        let ph = auto_id_hint.as_deref().unwrap_or_else(|| {
                            t(lang, "留空则按 Base URL 自动推导", "Leave empty to infer from Base URL")
                        });
                        (t(lang, "供应商 ID", "Provider ID"), form.provider_id.as_str(), ph, true, false)
                    }
                    FormSlot::Protocol => (
                        t(lang, "协议类型", "Protocol"),
                        "",
                        t(lang, "左右键切换", "Use ←→ to switch"),
                        false,
                        true,
                    ),
                    FormSlot::BaseUrl => (
                        "Base URL",
                        form.base_url.as_str(),
                        t(lang, "如 https://api.openai.com/v1", "e.g. https://api.openai.com/v1"),
                        true,
                        false,
                    ),
                    FormSlot::ApiKey => (
                        "API Key",
                        masked_key.as_str(),
                        t(
                            lang,
                            "粘贴密钥或填 $ENV_VAR（本机可留空）",
                            "Paste key or $ENV_VAR (optional for local)",
                        ),
                        true,
                        false,
                    ),
                    FormSlot::ModelId => (
                        t(lang, "模型 ID", "Model ID"),
                        form.model_id.as_str(),
                        t(
                            lang,
                            "如 claude-sonnet-4-6 或 gpt-5",
                            "e.g. claude-sonnet-4-6 or gpt-5",
                        ),
                        true,
                        false,
                    ),
                    _ => unreachable!(),
                };

                let owned_proto = (slot == FormSlot::Protocol)
                    .then(|| format!("◂ {} ▸", protocol_display(form.protocol, lang)));
                let effective_val = owned_proto.as_deref().unwrap_or(val);
                let marker = if is_active { " ▸ " } else { "   " };
                let label_pad = " ".repeat(label_col.saturating_sub(label.width()));
                let (display_text, val_style) = if effective_val.is_empty() {
                    let mut s = Style::new().fg(p.faint).bg(bg);
                    if is_active && transparent {
                        s = s.add_modifier(Modifier::UNDERLINED);
                    }
                    (linebreak::clip(placeholder, val_room as u16), s)
                } else {
                    let fg = if is_accent_val { p.accent } else { p.text };
                    (
                        tail_clip(effective_val, val_room),
                        focused_text_style(is_active, transparent, fg, bg),
                    )
                };

                if is_active && is_text_input && row_y < inner.bottom() {
                    let cur_x = inner.x
                        + 3
                        + label_col as u16
                        + 2
                        + if effective_val.is_empty() {
                            0
                        } else {
                            display_text.width() as u16
                        };
                    cursor_pos = Some((cur_x.min(inner.right().saturating_sub(1)), row_y));
                }

                let used_w = 3 + label_col + 2 + display_text.width();
                let trail = " ".repeat(usize::from(inner.width).saturating_sub(used_w));
                let label_fg = if slot == FormSlot::ModelId {
                    p.warn
                } else if is_active {
                    p.accent
                } else {
                    p.dim
                };
                lines.push(Line::from(vec![
                    Span::styled(marker, Style::new().fg(label_fg).bg(bg)),
                    Span::styled(
                        format!("{label}{label_pad}: "),
                        Style::new().fg(label_fg).bg(bg),
                    ),
                    Span::styled(display_text, val_style),
                    Span::styled(trail, Style::new().bg(bg)),
                ]));
                if slot == FormSlot::ModelId && !compact {
                    lines.push(Line::styled(
                        linebreak::clip(
                            t(
                                lang,
                                "     填写模型 ID 后按 Enter 测试将发送一次极短探测请求（或选「仍然保存」跳过探测）",
                                "     Testing with a Model ID sends one minimal probe request (or use Save Anyway)",
                            ),
                            inner.width.saturating_sub(1),
                        ),
                        theme::faint(),
                    ));
                }
            }
            FormSlot::ToggleAdvanced => {
                let text = if form.concise {
                    t(
                        lang,
                        "▸ 展开高级选项（修改供应商 ID / 协议 / Base URL）· Ctrl+E",
                        "▸ Show advanced fields (Provider ID / Protocol / Base URL) · Ctrl+E",
                    )
                } else {
                    t(lang, "▾ 收起高级选项 · Ctrl+E", "▾ Hide advanced fields · Ctrl+E")
                };
                let shown = linebreak::clip(text, inner.width.saturating_sub(4));
                let used = 3 + shown.width();
                let trail = " ".repeat(usize::from(inner.width).saturating_sub(used));
                lines.push(Line::from(vec![
                    Span::styled(
                        if is_active { " ▸ " } else { "   " },
                        Style::new().fg(p.accent).bg(bg),
                    ),
                    Span::styled(
                        shown,
                        focused_text_style(is_active, transparent, p.dim, bg),
                    ),
                    Span::styled(trail, Style::new().bg(bg)),
                ]));
            }
            FormSlot::ActionTest => {
                let text = if form.needs_model && !form.model_id.trim().is_empty() {
                    t(lang, "验证模型并继续 →", "Probe Model & Continue →")
                } else {
                    t(lang, "测试连接并拉取模型 →", "Test Connection & Fetch Models →")
                };
                let shown = linebreak::clip(text, inner.width.saturating_sub(4));
                let used = 3 + shown.width();
                let trail = " ".repeat(usize::from(inner.width).saturating_sub(used));
                lines.push(Line::from(vec![
                    Span::styled(
                        if is_active { " ▸ " } else { "   " },
                        Style::new().fg(p.accent).bg(bg),
                    ),
                    Span::styled(
                        shown,
                        focused_text_style(is_active, transparent, p.accent, bg),
                    ),
                    Span::styled(trail, Style::new().bg(bg)),
                ]));
            }
            FormSlot::ActionSaveAnyway => {
                let text = t(
                    lang,
                    "仍然保存（跳过在线探测直接写入配置）",
                    "Save Anyway (skip live probe and write config)",
                );
                let shown = linebreak::clip(text, inner.width.saturating_sub(4));
                let used = 3 + shown.width();
                let trail = " ".repeat(usize::from(inner.width).saturating_sub(used));
                lines.push(Line::from(vec![
                    Span::styled(
                        if is_active { " ▸ " } else { "   " },
                        Style::new().fg(p.warn).bg(bg),
                    ),
                    Span::styled(
                        shown,
                        focused_text_style(is_active, transparent, p.warn, bg),
                    ),
                    Span::styled(trail, Style::new().bg(bg)),
                ]));
            }
        }
        if !compact {
            lines.push(Line::raw(""));
        }
    }

    // 3. 黄色引导告警与红色阶段错误
    if let Some(warn) = &form.warning
        && lines.len() < usize::from(inner.height)
    {
        lines.push(Line::from(vec![
            Span::styled("  ! ", theme::warn()),
            Span::styled(
                linebreak::clip(warn, inner.width.saturating_sub(5)),
                theme::warn(),
            ),
        ]));
    }
    if let Some(err) = &form.error
        && lines.len() < usize::from(inner.height)
    {
        lines.push(Line::from(vec![
            Span::styled("  ✕ ", theme::error()),
            Span::styled(
                linebreak::clip(err, inner.width.saturating_sub(5)),
                theme::error(),
            ),
        ]));
    } else if form.warning.is_none() && lines.len() < usize::from(inner.height) {
        lines.push(Line::styled(
            linebreak::clip(
                t(
                    lang,
                    "  提示：优先调用免费 /models 接口验证；若中转站禁用 /models，可按 Ctrl+M 填写模型 ID",
                    "  Tip: probes free /models first; if disabled on relay, press Ctrl+M to enter a Model ID",
                ),
                inner.width.saturating_sub(1),
            ),
            theme::faint(),
        ));
    }

    frame.render_widget(Paragraph::new(lines), inner);
    (hits, cursor_pos)
}

fn protocol_display(protocol: ProtocolChoice, lang: UiLang) -> &'static str {
    if matches!(protocol, ProtocolChoice::Auto) && is_en(lang) {
        "auto (detect)"
    } else {
        protocol.label()
    }
}
