//! 【供应商接入】【连接表单】每个可见槽位占一行，短屏跟随焦点滚动并保留错误提示。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::app::{EditFormState, FormSlot};
use crate::i18n::{UiLang, t};
use crate::kernel::discovery::ProtocolChoice;
use crate::{linebreak, theme};

use super::connect_modal::{View, highlighted, panel, tail_clip};
use super::{HoverTarget, OverlayFooterAction};

/// 【供应商接入】【绘制表单】按 form 当前槽位、界面语言和终端尺寸绘制，返回可见热区及光标。
pub(super) fn draw_edit_form(
    frame: &mut Frame,
    full: Rect,
    form: &EditFormState,
    hover: &HoverTarget,
    lang: UiLang,
) -> View {
    let slots = form.slots();
    let notices = [
        (form.error.as_deref(), theme::error()),
        (form.warning.as_deref(), theme::warn()),
    ];
    let count = notices.iter().filter(|(text, _)| text.is_some()).count();
    let key_hint = if form.focus == FormSlot::ApiKey {
        if form.show_key {
            t(lang, "Ctrl+R 隐藏 · ", "Ctrl+R Hide · ")
        } else {
            t(lang, "Ctrl+R 显示 · ", "Ctrl+R Show · ")
        }
    } else {
        ""
    };
    let (inner, mut hits) = panel(
        frame,
        full,
        slots.len() + count,
        &form.provider_name,
        hover,
        &[
            (t(lang, "Tab 切换 · ", "Tab Field · "), None),
            (key_hint, None),
            (
                t(lang, "F4 请求 · ", "F4 Request · "),
                Some(OverlayFooterAction::EditRequest),
            ),
            ("Enter", Some(OverlayFooterAction::Confirm)),
            (" · ", None),
            (
                t(lang, "Esc 返回", "Esc Back"),
                Some(OverlayFooterAction::Close),
            ),
        ],
    );
    if inner.is_empty() {
        return (hits, None);
    }

    // 1. 【供应商接入】【保持焦点】为错误和提示预留空间，至少保留一行可操作字段
    let height = inner.height as usize;
    let visible = height.saturating_sub(count).max(1);
    let focus = slots
        .iter()
        .position(|&slot| slot == form.focus)
        .unwrap_or(0);
    let start = (focus + 1).saturating_sub(visible);
    let mut cursor = None;
    for (offset, &slot) in slots.iter().skip(start).take(visible).enumerate() {
        let rect = Rect::new(inner.x, inner.y + offset as u16, inner.width, 1);
        hits.form_slots.push((rect, slot));
        let (line, x) = slot_line(form, slot, rect.width, lang);
        if slot == form.focus {
            cursor = x.map(|col| (rect.x + col.min(rect.width - 1), rect.y));
        }
        frame.render_widget(Paragraph::new(line), rect);
    }
    // 2. 【供应商接入】【恢复提示】极矮终端优先保留错误原因
    for (offset, (text, style)) in notices
        .into_iter()
        .filter_map(|(text, style)| Some((text?, style)))
        .take(height - visible)
        .enumerate()
    {
        let rect = Rect::new(inner.x, inner.y + (visible + offset) as u16, inner.width, 1);
        let message = linebreak::clip(text, inner.width.saturating_sub(2));
        frame.render_widget(
            Paragraph::new(Line::styled(format!("  {message}"), style)),
            rect,
        );
    }
    (hits, cursor)
}

/// 【供应商接入】【渲染槽位】按 slot 返回宽度受限的字段或动作行，文本输入额外返回光标列。
fn slot_line(
    form: &EditFormState,
    slot: FormSlot,
    width: u16,
    lang: UiLang,
) -> (Line<'static>, Option<u16>) {
    let focused = form.focus == slot;
    let mut line = Line::from(Span::styled(
        if focused { " ▸ " } else { "   " },
        theme::accent(),
    ));
    // 1. 【供应商接入】【动作行】仅显示动作名称
    let action = match slot {
        FormSlot::ToggleAdvanced => Some((
            if form.concise {
                t(lang, "展开高级选项", "Show advanced")
            } else {
                t(lang, "收起高级选项", "Hide advanced")
            },
            theme::dim(),
        )),
        FormSlot::ProviderRequest => {
            Some((t(lang, "供应商请求设置", "Provider requests"), theme::dim()))
        }
        FormSlot::ModelRequest => Some((t(lang, "单模型请求设置", "Model requests"), theme::dim())),
        FormSlot::ActionTest => Some((
            if form.needs_model && !form.model_id.trim().is_empty() {
                t(lang, "验证模型", "Test model")
            } else {
                t(lang, "测试连接", "Test connection")
            },
            theme::accent(),
        )),
        FormSlot::ActionSaveAnyway => Some((t(lang, "仍然保存", "Save Anyway"), theme::warn())),
        _ => None,
    };
    if let Some((text, style)) = action {
        line.push_span(Span::styled(
            linebreak::clip(text, width.saturating_sub(3)),
            style,
        ));
        return (highlighted(line, focused, width), None);
    }

    // 2. 【供应商接入】【文本字段】仅显示检测到的环境变量引用，其余密钥默认全部遮罩
    let (label, value, placeholder) = match slot {
        FormSlot::ProviderId => (
            t(lang, "供应商 ID", "Provider ID"),
            form.provider_id.clone(),
            form.auto_id()
                .unwrap_or_else(|| t(lang, "自动", "Auto").into()),
        ),
        FormSlot::Protocol => {
            let protocol = if form.protocol == ProtocolChoice::Auto {
                t(lang, "自动", "Auto")
            } else {
                form.protocol.label()
            };
            (
                t(lang, "协议", "Protocol"),
                format!("‹ {protocol} ›"),
                String::new(),
            )
        }
        FormSlot::BaseUrl => ("Base URL", form.base_url.clone(), "https://…".into()),
        FormSlot::ApiKey => {
            let env = form
                .detected_env
                .as_deref()
                .is_some_and(|name| form.api_key.strip_prefix('$') == Some(name));
            let key = if form.show_key || env {
                form.api_key.clone()
            } else {
                "•".repeat(form.api_key.chars().take(20).count())
            };
            ("API Key", key, t(lang, "密钥或 $ENV", "Key or $ENV").into())
        }
        FormSlot::ModelId => (
            t(lang, "模型 ID", "Model ID"),
            form.model_id.clone(),
            String::new(),
        ),
        _ => unreachable!(),
    };
    let label_width = if form.concise { 8 } else { 11 }.min(width.saturating_sub(6) as usize / 2);
    let label = linebreak::clip(label, label_width as u16);
    let pad = " ".repeat(label_width.saturating_sub(label.width()) + 1);
    line.push_span(Span::styled(format!("{label}{pad}"), theme::dim()));
    let x = line.width();
    let room = usize::from(width).saturating_sub(x + 1);
    let text = tail_clip(&value, room);
    let cursor = (slot != FormSlot::Protocol).then_some((x + text.width()) as u16);
    line.push_span(if value.is_empty() {
        Span::styled(linebreak::clip(&placeholder, room as u16), theme::faint())
    } else {
        Span::styled(text, theme::text())
    });
    (highlighted(line, focused, width), cursor)
}
