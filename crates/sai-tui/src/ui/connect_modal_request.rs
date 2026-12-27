//! 【供应商接入】【请求表单】已保存的目标、草稿和编辑态共用弹窗尺寸与点击热区。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use super::connect_modal::{View, highlighted, list, panel, tail_clip};
use super::{HoverTarget, OverlayFooterAction};
use crate::app::{RequestEditor, RequestPanel};
use crate::i18n::{UiLang, t};
use crate::{linebreak, theme};

/// 【模型请求】【选择目标】在 full 中按 state 绘制供应商和模型，direct 区分独立保存和应用草稿，返回热区与光标。
pub(super) fn draw(
    frame: &mut Frame,
    full: Rect,
    state: &RequestPanel,
    direct: bool,
    hover: &HoverTarget,
    lang: UiLang,
) -> View {
    if let Some(editor) = &state.editor {
        return draw_editor(frame, full, &state.provider, editor, direct, hover, lang);
    }
    let title = format!(
        "{} · {}",
        t(lang, "请求设置", "Request settings"),
        state.provider
    );
    let count = state.models.len() + 1;
    let (area, mut hits) = panel(
        frame,
        full,
        count.min(14),
        &title,
        hover,
        &[
            (
                t(lang, "Enter 编辑", "Enter Edit"),
                Some(OverlayFooterAction::Confirm),
            ),
            (" · ", None),
            ("Esc", Some(OverlayFooterAction::Close)),
        ],
    );
    list(
        frame,
        area,
        &mut hits,
        state.selected,
        count,
        lang,
        |idx, focused| {
            let title = if idx == 0 {
                t(lang, "供应商默认值", "Provider defaults")
            } else {
                &state.models[idx - 1]
            };
            let title = linebreak::clip(title, area.width.saturating_sub(3));
            let line = Line::from(vec![
                Span::styled(if focused { " ▸ " } else { "   " }, theme::accent()),
                Span::styled(
                    title,
                    if idx == 0 {
                        theme::accent()
                    } else {
                        theme::text()
                    },
                ),
            ]);
            (highlighted(line, focused, area.width), true)
        },
    );
    (hits, None)
}

/// 【模型请求】【输入行】按 editor 内的字段 index 和宽度 width 返回单行与相对光标列，默认隐藏请求头内容。
fn field_line(
    editor: &RequestEditor,
    index: usize,
    width: u16,
    lang: UiLang,
) -> (Line<'static>, u16) {
    let focused = index == editor.focus;
    let (label, example) = [
        (t(lang, "请求头", "Headers"), r#"{"X-Key":"$TOKEN"}"#),
        (t(lang, "请求体", "Body"), r#"{"temperature":0.7}"#),
        (
            t(lang, "超时(秒)", "Timeout(s)"),
            t(lang, "正整数", "Seconds"),
        ),
        (
            t(lang, "重试次数", "Retries"),
            t(lang, "0 表示不重试", "0 disables retries"),
        ),
    ][index];
    let label_width = 10.min(usize::from(width.saturating_sub(5)) / 2);
    let label = linebreak::clip(label, label_width as u16);
    let pad = " ".repeat(label_width.saturating_sub(label.width()) + 1);
    let mut line = Line::from(vec![
        Span::styled(if focused { " ▸ " } else { "   " }, theme::accent()),
        Span::styled(format!("{label}{pad}"), theme::dim()),
    ]);
    let room = usize::from(width).saturating_sub(line.width() + 1);
    let input = &editor.fields[index];
    let value = input.text();
    let before = input.text_before_cursor();
    let masked = index == 0 && !editor.reveal;
    let prefix = if masked {
        "•".repeat(before.chars().count().min(room))
    } else {
        tail_clip(before, room)
    };
    let cursor = line.width() + prefix.width();
    if value.is_empty() {
        line.push_span(Span::styled(
            linebreak::clip(example, room as u16),
            theme::faint(),
        ));
    } else {
        let after = &value[before.len()..];
        let rest = room.saturating_sub(prefix.width());
        let suffix = if masked {
            "•".repeat(after.chars().count().min(rest))
        } else {
            linebreak::clip(after, rest as u16)
        };
        line.push_span(Span::styled(format!("{prefix}{suffix}"), theme::text()));
    }
    (
        highlighted(line, focused, width),
        (cursor as u16).min(width.saturating_sub(1)),
    )
}

/// 【模型请求】【编辑范围】按 provider、editor、direct 绘制当前级别原始值和校验提示，返回 full 内的鼠标区域与光标。
fn draw_editor(
    frame: &mut Frame,
    full: Rect,
    provider: &str,
    editor: &RequestEditor,
    direct: bool,
    hover: &HoverTarget,
    lang: UiLang,
) -> View {
    let (scope, id, note) = if let Some(id) = &editor.model {
        (
            t(lang, "模型请求", "Model request"),
            id.as_str(),
            t(
                lang,
                "留空继承供应商设置",
                "Blank fields inherit provider defaults",
            ),
        )
    } else {
        (
            t(lang, "供应商请求", "Provider request"),
            provider,
            t(lang, "留空使用默认值", "Blank fields use defaults"),
        )
    };
    let title = format!("{scope} · {id}");
    let save = if direct {
        t(lang, "Enter 保存", "Enter Save")
    } else {
        t(lang, "Enter 应用", "Enter Apply")
    };
    let toggle = if editor.reveal {
        t(lang, "Ctrl+R 隐藏", "Ctrl+R Hide")
    } else {
        t(lang, "Ctrl+R 显示", "Ctrl+R Show")
    };
    let (area, mut hits) = panel(
        frame,
        full,
        5,
        &title,
        hover,
        &[
            (
                t(
                    lang,
                    "Tab 切换 · Ctrl+U 清空 · ",
                    "Tab Next · Ctrl+U Clear · ",
                ),
                None,
            ),
            (toggle, Some(OverlayFooterAction::RevealHeaders)),
            (" · ", None),
            (save, Some(OverlayFooterAction::Confirm)),
            (" · ", None),
            ("Esc", Some(OverlayFooterAction::Close)),
        ],
    );
    if area.is_empty() {
        return (hits, None);
    }
    let visible = usize::from(area.height.saturating_sub(1).max(1));
    let first = (editor.focus + 1).saturating_sub(visible);
    let mut cursor = None;
    for (row, index) in (first..4).take(visible).enumerate() {
        let rect = Rect::new(area.x, area.y + row as u16, area.width, 1);
        let (line, col) = field_line(editor, index, area.width, lang);
        hits.list_items.push((rect, index));
        frame.render_widget(Paragraph::new(line), rect);
        if index == editor.focus {
            cursor = Some((rect.x + col, rect.y));
        }
    }
    if area.height > 1 {
        let (msg, style) = editor
            .error
            .as_deref()
            .map_or((note, theme::dim()), |msg| (msg, theme::error()));
        frame.render_widget(
            Paragraph::new(Line::styled(format!("  {msg}"), style)),
            Rect::new(area.x, area.bottom() - 1, area.width, 1),
        );
    }
    (hits, cursor)
}
