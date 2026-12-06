//! 中英文混排与避头尾折行算法（参考 LiteMiyu `linebreak.rs`）。
//! 英文按空格断词，中文任意字间可断，句读与括号严格避头尾，超长词/路径智能断在 `/`、`\`、`.` 等分隔符或硬切。

use std::ops::Range;
use unicode_width::UnicodeWidthStr;

const NO_START: &str = "。，、．：；！？）］｝」』】〕〉》〗〙〛”’…—～ー々ゝゞ,.;:!?)]}%";
const NO_END: &str = "（［｛「『【〔〈《〖〘〚“‘([{";

/// 将不含 `\n` 的一段字素簇按 `width` 列折成多行。空段返回 `[0..0]`。
pub fn lines(cells: &[&str], width: usize) -> Vec<Range<usize>> {
    let width = width.max(1);
    let mut out = Vec::new();
    let mut start = 0;
    let mut used = 0;
    let mut i = 0;
    while i < cells.len() {
        let w = cells[i].width();
        if used + w > width && i > start {
            if blank(cells[i]) {
                out.push(start..i + 1);
                start = i + 1;
                used = 0;
                i += 1;
                continue;
            }
            let cut = (start + 1..=i)
                .rev()
                .find(|&j| breakable(cells, j))
                .or_else(|| {
                    // 长路径或 URL 优先在路径分隔符后断开，避免生硬劈开单词
                    (start + 1..=i)
                        .rev()
                        .find(|&j| path_sep(cells[j - 1]) && !marked(NO_START, cells[j]))
                })
                .unwrap_or_else(|| hard(cells, start, i));
            out.push(start..cut);
            start = cut;
            used = cells[start..i].iter().map(|g| g.width()).sum();
            continue;
        }
        used += w;
        i += 1;
    }
    out.push(start..cells.len());
    out
}

fn breakable(cells: &[&str], j: usize) -> bool {
    let (before, after) = (cells[j - 1], cells[j]);
    if marked(NO_START, after) || marked(NO_END, before) {
        return false;
    }
    blank(before) || before.width() > 1 || after.width() > 1
}

fn path_sep(g: &str) -> bool {
    matches!(g, "/" | "\\" | "-" | "_")
}

fn hard(cells: &[&str], start: usize, at: usize) -> usize {
    if at > start + 1 && marked(NO_START, cells[at]) {
        at - 1
    } else {
        at.max(start + 1)
    }
}

fn blank(g: &str) -> bool {
    // 仅将单个可断空白字符视为行尾空白；多空格组合用于行内公式/图形原子占位，绝不误判为空白；
    // NBSP (\u{00A0}) 属于不换行空格，同样不作为断行空白。
    let mut chars = g.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    chars.next().is_none() && first.is_whitespace() && first != '\u{00A0}'
}

fn marked(set: &str, g: &str) -> bool {
    g.chars().next().is_some_and(|c| set.contains(c))
}

/// 按显示宽度截断字符串并加省略号 `…`。
pub fn clip(text: &str, max_width: u16) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    let room = usize::from(max_width);
    if room == 0 {
        return String::new();
    }
    let clean = crate::sanitize::sanitize_inline(text);
    let text = clean.as_str();
    if text.width() <= room {
        return clean;
    }
    if room == 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for g in text.graphemes(true) {
        let w = g.width();
        if used + w + 1 > room {
            break;
        }
        out.push_str(g);
        used += w;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::lines;
    use unicode_segmentation::UnicodeSegmentation;

    fn fold(text: &str, width: usize) -> Vec<String> {
        let cells: Vec<&str> = text.graphemes(true).collect();
        lines(&cells, width)
            .into_iter()
            .map(|r| cells[r].concat())
            .collect()
    }

    #[test]
    fn mixed_cjk_and_punctuation_rules() {
        assert_eq!(fold("你好世界", 5), ["你好", "世界"]);
        let got = fold("会先睡十五秒再读文件。）", 20);
        assert!(got.iter().all(|l| !l.starts_with('。')));
        assert_eq!(fold("看这里（注释）", 8), ["看这里", "（注释）"]);
    }

    #[test]
    fn multi_space_placeholder_and_nbsp_wrap_instead_of_overflowing() {
        // 1. 模拟行内公式占位的整段多空格 grapheme，超宽时必须换行而不得当成可忽略行尾空白溢出
        let placeholder = " ".repeat(12);
        let cells = vec!["a", "b", " ", placeholder.as_str(), " ", "c"];
        let got: Vec<String> = lines(&cells, 12)
            .into_iter()
            .map(|r| cells[r].concat())
            .collect();
        assert_eq!(got.len(), 3, "multi-space placeholder should wrap onto its own row: {got:?}");
        assert_eq!(got[0].trim_end(), "ab");
        assert!(
            got[1].starts_with(&placeholder),
            "multi-space placeholder must land on row 1 instead of overflowing row 0: {got:?}"
        );
        assert_eq!(got[2], "c");

        // 2. 非断行空格 NBSP 不应被当作可吞掉的普通空格
        let nbsp_lines = fold("A\u{00A0}B", 10);
        assert_eq!(nbsp_lines, ["A\u{00A0}B"]);
    }
}
