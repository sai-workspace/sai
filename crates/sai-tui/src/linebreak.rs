//! 中英文混排与避头尾折行算法（参考 LiteMiyu `linebreak.rs`）。
//! 英文按空格断词，中文任意字间可断，句读与括号严格避头尾，超长词/路径智能断在 `/`、`\`、`.` 等分隔符或硬切。

mod plain;
#[cfg(test)]
mod plain_tests;

pub(crate) use plain::wrap_plain;
use std::ops::Range;
use unicode_width::UnicodeWidthStr;

const NO_START: &str = "。，、．：；！？）］｝」』】〕〉》〗〙〛”’…—～ー々ゝゞ,.;:!?)]}%";
const NO_END: &str = "（［｛「『【〔〈《〖〘〚“‘([{";

/// 软折行行尾精确空白载体：空串与单空格零堆分配，多空格或非 ASCII 空白按需保留原文。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SoftWrapSpace {
    #[default]
    None,
    SingleAsciiSpace,
    Custom(String),
}

impl SoftWrapSpace {
    /// 按行尾空白文本构造轻量表示。
    ///
    /// 参数:
    /// - `ws`: 行尾连续空白子串
    ///
    /// 返回:
    /// - 对应的 `SoftWrapSpace` 变体
    pub fn from_trailing(ws: &str) -> Self {
        match ws {
            "" => Self::None,
            " " => Self::SingleAsciiSpace,
            other => Self::Custom(other.to_string()),
        }
    }

    /// 返回对应的原始空白字符串切片。
    pub fn as_str(&self) -> &str {
        match self {
            Self::None => "",
            Self::SingleAsciiSpace => " ",
            Self::Custom(s) => s.as_str(),
        }
    }
}

/// 判断单个字素簇是否全部由 `str::trim_end()` 会剥离的空白字符组成。
pub fn is_all_whitespace_cell(g: &str) -> bool {
    !g.is_empty() && g.chars().all(char::is_whitespace)
}

/// 【折行复制】【行尾空白提取】计算单条折行片段去除行尾空白后的显示宽度与精确行尾空白串，
/// 供划词复制在拼接软折行时 100% 还原源文本（含单空格、多空格、全角空格、行尾越界空格及无空格硬折行）。
///
/// 参数:
/// - `slice`: 当前视觉行对应的字素切片
/// - `has_next_wrapped_row`: 紧随其后是否还有同一逻辑行的软折行续行
///
/// 返回:
/// - `(core_width, trailing_ws)`；当无后续软折行或行尾无空白时返回 `(0, SoftWrapSpace::None)`
pub fn soft_wrap_tail(slice: &[&str], has_next_wrapped_row: bool) -> (u16, SoftWrapSpace) {
    if !has_next_wrapped_row {
        return (0, SoftWrapSpace::None);
    }
    // 1. 从尾部向前回溯所有会被 `trim_end()` 清除的纯空白字素
    let mut split = slice.len();
    while split > 0 && is_all_whitespace_cell(slice[split - 1]) {
        split -= 1;
    }
    if split == slice.len() {
        return (0, SoftWrapSpace::None);
    }
    // 2. 分别汇总主体列宽与精确行尾空白文本
    let core_w: usize = slice[..split].iter().map(|g| g.width()).sum();
    let ws = if split + 1 == slice.len() && slice[split] == " " {
        SoftWrapSpace::SingleAsciiSpace
    } else {
        let mut buf = String::new();
        for g in &slice[split..] {
            buf.push_str(g);
        }
        SoftWrapSpace::from_trailing(&buf)
    };
    (u16::try_from(core_w).unwrap_or(u16::MAX), ws)
}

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
                .find(|&j| breakable(cells[j - 1], cells[j]))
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

/// 【终端界面】【自然断点】判断相邻的 before 和 after 之间是否允许按词或宽字素断行。
fn breakable(before: &str, after: &str) -> bool {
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
        assert_eq!(
            got.len(),
            3,
            "multi-space placeholder should wrap onto its own row: {got:?}"
        );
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
