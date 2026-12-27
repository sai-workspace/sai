//! 【终端】【浮层避让】检查左右裁切、邻接字符和多帧输出。

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::Widget;

use super::ClearOverlay;
use crate::app::UsageModalState;
use crate::i18n::UiLang;
use crate::ui::{HoverTarget, usage_modal};

/// 【终端】【跨列清理】无参数，检查双侧截断和宽字符占位列下的旧文字，保留底色，无返回值。
#[test]
fn clears_only_split_characters_in_the_covered_rows() {
    let mut buf = Buffer::empty(Rect::new(10, 3, 12, 4));
    let style = Style::new().fg(Color::White).bg(Color::Blue);
    for y in 3..7 {
        buf.set_string(10, y, "中文abcd全角", style);
        // 1. 模拟上一层文字被双列字符覆盖后留下的占位格
        buf[(19, y)].set_symbol("X").set_style(style);
    }
    let mut expected = buf.clone();
    for y in 4..6 {
        expected[(12, y)].set_symbol(" ");
        expected[(19, y)].set_symbol(" ");
        for x in 13..19 {
            expected[(x, y)] = Cell::EMPTY;
        }
    }
    // 2. 仅清除相交的“文”和“全”，相邻的“中”和“角”保留
    ClearOverlay.render(Rect::new(13, 4, 6, 2), &mut buf);
    assert_eq!(buf, expected);
}

/// 【终端】【边界裁切】无参数，覆盖紧贴浮层的整字、组合字符、空区域及超出缓冲区的矩形，无返回值。
#[test]
fn preserves_adjacent_graphemes_and_clips_to_the_buffer() {
    let mut buf = Buffer::empty(Rect::new(3, 4, 10, 2));
    buf.set_string(3, 4, "中文xx全角", Style::default());
    buf.set_string(3, 5, "abce\u{301}xxdefg", Style::default());
    let mut expected = buf.clone();
    ClearOverlay.render(Rect::new(4, 4, 0, 1), &mut buf);
    ClearOverlay.render(Rect::new(0, 0, 2, 1), &mut buf);
    assert_eq!(buf, expected);
    for y in 4..6 {
        expected[(7, y)] = Cell::EMPTY;
        expected[(8, y)] = Cell::EMPTY;
    }
    ClearOverlay.render(Rect::new(7, 4, 2, 2), &mut buf);
    assert_eq!(buf, expected);
    ClearOverlay.render(Rect::new(0, 0, 40, 20), &mut buf);
    assert_eq!(buf, Buffer::empty(buf.area));
}

/// 【终端】【额度边框】无参数，覆盖中英文浮层两侧分别与宽字相交的情况，检查真实终端差分，无返回值。
#[test]
fn quota_border_survives_alternating_wide_backgrounds() {
    crate::theme::init(crate::theme::ThemePreset::MiyuLavender, true);
    let mut term = Terminal::new(TestBackend::new(112, 24)).unwrap();
    let mut popup = Rect::default();
    for (lang, prefix) in [(UiLang::Zh, " "), (UiLang::Semantic, ""), (UiLang::Zh, " ")] {
        term.draw(|frame| {
            let area = frame.area();
            let text = format!("{prefix}{}", "背景".repeat(28));
            for y in area.top()..area.bottom() {
                frame.buffer_mut().set_string(0, y, &text, Style::default());
            }
            popup = usage_modal::draw(
                frame,
                area,
                &UsageModalState::default(),
                &Default::default(),
                std::time::Instant::now(),
                &HoverTarget::None,
                lang,
            )
            .popup;
        })
        .unwrap();
        let output = term.backend().buffer();
        for y in popup.top()..popup.bottom() {
            let (left, right) = match y - popup.top() {
                0 => ("╭", "╮"),
                row if row + 1 == popup.height => ("╰", "╯"),
                _ => ("│", "│"),
            };
            assert_eq!(output[(popup.left(), y)].symbol(), left);
            assert_eq!(output[(popup.right() - 1, y)].symbol(), right);
        }
    }
}
