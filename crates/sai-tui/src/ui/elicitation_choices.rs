//! 【代理提问】【选项行】统一单选、多选和布尔题的编号、说明与焦点样式。

use ratatui::style::Modifier;
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use super::elicitation_layout::{OptionSpan, push_prefixed_wrapped};
use crate::theme;

/// 【终端】【选项标记】根据焦点 focused、选中状态 selected 和多选模式 multiple 返回标记及其颜色。
pub(super) fn choice_mark(
    focused: bool,
    selected: bool,
    multiple: bool,
) -> (&'static str, ratatui::style::Style) {
    let glyph = match (multiple, selected) {
        (false, false) => "○",
        (false, true) => "◉",
        (true, false) => "□",
        (true, true) => "▣",
    };
    let style = if selected {
        theme::good()
    } else if focused {
        theme::accent_bold()
    } else {
        theme::dim()
    };
    (glyph, style)
}

/// 【代理提问】【选项排版】将第 idx 项的标题 label 与说明 description 按 width 折行写入 lines，返回完整点击范围。
/// focused 表示当前焦点，selected 表示已有选择，multiple 决定使用方形或圆形标记。
#[allow(clippy::too_many_arguments)]
pub(super) fn push_choice(
    lines: &mut Vec<Line<'static>>,
    idx: usize,
    label: &str,
    description: &str,
    focused: bool,
    selected: bool,
    multiple: bool,
    width: usize,
) -> OptionSpan {
    let start = lines.len();
    let (glyph, mark) = choice_mark(focused, selected, multiple);
    let cursor = if focused { "▸" } else { " " };
    let prefix = if width >= 14 {
        format!("{cursor} {glyph} {}. ", idx + 1)
    } else {
        format!("{cursor}{glyph} ")
    };
    let text = if focused {
        theme::text().add_modifier(Modifier::BOLD)
    } else {
        theme::text()
    };
    // 1. 说明另起一行，与标题左端对齐，整条选项共用点击区域
    push_prefixed_wrapped(lines, &prefix, mark, label, text, width);
    if !description.trim().is_empty() {
        let indent = " ".repeat(prefix.width());
        push_prefixed_wrapped(
            lines,
            &indent,
            theme::dim(),
            description,
            theme::dim(),
            width,
        );
    }
    // 2. 只给焦点行使用主题表面色，保留已选标记和说明各自的前景色
    if focused {
        let surface = theme::palette().surface;
        for line in &mut lines[start..] {
            line.style = line.style.bg(surface);
        }
    }
    OptionSpan {
        line_start: start,
        line_end: lines.len(),
        opt_idx: idx,
        is_other: false,
    }
}
