//! 【终端界面】【本地 Shell】在原输入区绘制终端网格，按窗口大小同步伪终端。

use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{Color as AnsiColor, CursorShape, NamedColor};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Borders};
use unicode_width::UnicodeWidthStr;

use super::input_box::{InputBoxLayout, draw_input_scrollbar};
use super::zorder::OverlayMask;
use super::{HoverTarget, ViewState};
use crate::app::shell::Shell;
use crate::i18n::{UiLang, t};
use crate::theme;

/// 【本地终端】【模式入口】在 frame 的状态行 row 右端绘制目标模式，按 view 和 mask 排除不可操作的场景。
/// 返回文字实际占用的热区，并将 row 收窄至其余状态信息可用的范围。
pub(super) fn draw_toggle(
    frame: &mut Frame,
    row: &mut Rect,
    view: &ViewState<'_>,
    mask: OverlayMask,
) -> Rect {
    if mask.has_blocking_modal
        || view.permission.is_some()
        || view.elicitation.is_some()
        || view.child_tabs.active.is_some()
        || view
            .completion_menu
            .is_some_and(|menu| menu.loading || !menu.items.is_empty())
    {
        return Rect::default();
    }
    // 1. 【本地终端】【对齐入口】按终端显示列计算宽度，右端位置不随生成、上滚和提示变化
    let label = if view.shell.is_some() {
        t(view.tool_labels, "对话", "Chat")
    } else {
        "Shell"
    };
    let width = label.width() as u16;
    if row.width < width || row.is_empty() || row.bottom() >= frame.area().bottom() {
        return Rect::default();
    }
    let hit = Rect::new(row.right() - width, row.y, width, 1);
    row.width = row.width.saturating_sub(width + 2);
    // 2. 【本地终端】【悬停反馈】仅文字可点击，分隔留白不参与命中
    let style = if !view.terminal_focused {
        theme::dim().add_modifier(Modifier::DIM)
    } else if matches!(view.hover, HoverTarget::ShellToggle) {
        theme::accent_bold()
            .bg(theme::palette().row_focus_bg)
            .add_modifier(Modifier::UNDERLINED)
    } else {
        theme::accent().add_modifier(Modifier::UNDERLINED)
    };
    frame.render_widget(Line::styled(label, style), hit);
    hit
}

/// 【本地终端】【颜色映射】将 ANSI 颜色 value 转换为终端颜色，缺省色使用主题 fallback。
fn color(value: AnsiColor, fallback: Color) -> Color {
    match value {
        AnsiColor::Named(n) if (n as usize) <= NamedColor::BrightWhite as usize => {
            Color::Indexed(n as u8)
        }
        AnsiColor::Indexed(index) => Color::Indexed(index),
        AnsiColor::Spec(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
        _ => fallback,
    }
}

/// 【本地终端】【文字样式】按 cell 的 ANSI 属性和主题 palette 返回前景、背景与字形样式。
fn style(cell: &Cell, palette: &theme::Palette) -> Style {
    let mut style = Style::new()
        .fg(color(cell.fg, palette.text))
        .bg(color(cell.bg, palette.background));
    for (flag, modifier) in [
        (Flags::BOLD, Modifier::BOLD),
        (Flags::ITALIC, Modifier::ITALIC),
        (Flags::DIM, Modifier::DIM),
        (Flags::INVERSE, Modifier::REVERSED),
        (Flags::ALL_UNDERLINES, Modifier::UNDERLINED),
        (Flags::STRIKEOUT, Modifier::CROSSED_OUT),
    ] {
        if cell.flags.intersects(flag) {
            style = style.add_modifier(modifier);
        }
    }
    style
}

/// 【本地终端】【画面绘制】在 frame 的 area 内绘制 shell，按 focused 和 lang 控制光标与提示，返回输入区命中信息。
pub(super) fn draw(
    frame: &mut Frame,
    area: Rect,
    shell: &Shell,
    focused: bool,
    lang: UiLang,
) -> InputBoxLayout {
    // 1. 标题保持当前模式可见，窄窗口优先显示返回快捷键
    let title = if focused {
        theme::accent_bold()
    } else {
        theme::dim()
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::faint())
        .title_top(Line::styled(" Shell ", title));
    let hint = t(
        lang,
        " Ctrl+C 中断 · Ctrl+/ 返回对话 ",
        " Ctrl+C Stop · Ctrl+/ Chat ",
    );
    let short = t(lang, " Ctrl+/ 对话 ", " Ctrl+/ Chat ");
    let available = usize::from(area.width.saturating_sub(10));
    if let Some(label) = [hint, short, " Ctrl+/ "]
        .into_iter()
        .find(|s| s.width() <= available)
    {
        block = block.title_top(Line::styled(label, theme::dim()).right_aligned());
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 2 || inner.height == 0 {
        return InputBoxLayout::default();
    }
    let pad = u16::from(inner.width >= 4);
    let text = Rect::new(inner.x + pad, inner.y, inner.width - pad * 2, inner.height);
    // 2. 只绘制可见行，宽字符的后半格交给 Ratatui，组合字符与主字符一起写入
    let (cursor_pos, scrollbar) = shell.with_screen(text.width, text.height, |screen, history| {
        let offset = screen.display_offset;
        let buffer = frame.buffer_mut();
        let palette = theme::palette();
        for item in screen.display_iter {
            let cell = item.cell;
            if cell.flags.intersects(
                Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN,
            ) {
                continue;
            }
            let y = text.y + (item.point.line.0 + offset as i32) as u16;
            let x = text.x + item.point.column.0 as u16;
            let target = &mut buffer[(x, y)];
            if let Some(marks) = cell.zerowidth() {
                let mut symbol = cell.c.to_string();
                symbol.extend(marks);
                target.set_symbol(&symbol);
            } else {
                target.set_char(cell.c);
            }
            target.set_style(style(cell, &palette));
        }
        // 3. 【本地终端】【回滚位置】终端从底部计数，输入框滑块从顶部计数
        let scrollbar = draw_input_scrollbar(
            frame,
            inner,
            text,
            history + usize::from(text.height),
            history.saturating_sub(offset),
            focused,
        );
        // 4. 浏览历史时隐藏光标并在下边框标注回滚行数
        if offset != 0 {
            let label = if crate::i18n::is_en(lang) {
                format!(" {offset} lines back ")
            } else {
                format!(" 回看 {offset} 行 ")
            };
            if label.width() <= usize::from(text.width) {
                frame
                    .buffer_mut()
                    .set_string(text.x, area.bottom() - 1, label, theme::dim());
            }
            return (None, scrollbar);
        }
        if !focused || screen.cursor.shape == CursorShape::Hidden {
            return (None, scrollbar);
        }
        let point = screen.cursor.point;
        let pos = (text.x + point.column.0 as u16, text.y + point.line.0 as u16);
        frame.set_cursor_position(pos);
        (Some(pos), scrollbar)
    });
    InputBoxLayout {
        text_area: text,
        scrollbar,
        cursor_pos,
        ..Default::default()
    }
}
