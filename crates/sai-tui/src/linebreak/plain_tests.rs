//! 【终端界面】【折行回归】逐行对照原有字素数组算法。

use super::{lines, soft_wrap_tail, wrap_plain};
use unicode_segmentation::UnicodeSegmentation;

/// 【终端界面】【折行对照】校验输入 text 在 width 列时的切片、续行关系和复制元信息，无返回值。
fn compare(text: &str, width: usize) {
    let cells: Vec<_> = text.graphemes(true).collect();
    let expected = lines(&cells, width);
    let mut seen = 0;
    wrap_plain(text, width, |line| {
        let slice = &cells[expected[seen].clone()];
        assert_eq!(
            line.text,
            slice.concat(),
            "{text:?}, width={width}, row={seen}"
        );
        assert_eq!(line.join_previous, seen != 0);
        assert_eq!(
            line.copy_tail(),
            soft_wrap_tail(slice, seen + 1 < expected.len())
        );
        seen += 1;
    });
    assert_eq!(seen, expected.len());
}

/// 【终端界面】【折行对照】无参数，覆盖混排、标点、路径、零宽字符及行尾空白，无返回值。
#[test]
fn plain_wrap_matches_cell_layout_and_copy_metadata() {
    for text in [
        "",
        "  ",
        "a  b \u{3000}c  ",
        "a\u{a0}b \u{301} c",
        "a\u{200b}\u{200b}b。",
        "英文 words，中文（多层《括号》）！",
        "x/y/long_word-and-name.rs, next",
        r"a c:\long_path\very-long-name...abc;",
        "a.  /x/y/z··中文",
        "\u{1f1e8}\u{1f1f3}e\u{301} \u{1f469}\u{200d}\u{1f4bb} ！",
    ] {
        for width in 0..=30 {
            compare(text, width);
        }
    }
}

/// 【终端界面】【断点回退】无参数，校验不同种类的候选断点交错出现时不会丢行，无返回值。
#[test]
fn mixed_boundaries_match_at_narrow_widths() {
    let tokens = ["a", " ", "!", "（", "界", "。", "-", "\u{200b}", "\u{3000}"];
    let mut seed = 17u32;
    for _ in 0..80 {
        let mut line = String::new();
        for _ in 0..60 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            line.push_str(tokens[seed as usize % tokens.len()]);
        }
        for width in 1..=12 {
            compare(&line, width);
        }
    }
}
