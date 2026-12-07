//! 【Markdown 渲染】【CJK 友好强调边界预处理】修复 CommonMark / `pulldown-cmark` 中
//! 汉字与中英文标点紧邻 `*` / `**` / `***` / `~~` 时因侧翼规则失效而退化为原始星号的问题。
//!
//! 典型场景：
//! - `在平板模式下**手指刚按住状态栏（...窗口内）**就插入`（闭合 `**` 前为全角标点 `）`、后为汉字 `就`）
//! - `在**「核心模块」**里` / `当**\`ACTION_CANCEL\`**被吞掉时`（开闭 `**` 紧贴括号/引号/反引号与汉字）
//! - `~~（旧方案）~~新方案`（闭合 `~~` 前为全角标点、后为汉字）
//!
//! 实现机制：
//! 1. 严格跳过围栏代码块、行内代码、数学公式、链接目标与 HTML 标签，避免误伤源码与 URL；
//! 2. 在段落与表格单元格范围内按 CommonMark 栈规则配对分隔符，仅对“原本无法满足侧翼规则、但在 CJK 语义下
//!    成功配对”的开/闭分隔符外侧注入一个原文中不存在的 Unicode 空白哨兵（如 `U+2008`）；
//! 3. 渲染阶段在 `Event::Text` 中剥离该哨兵，实现零多余空格、零宽度污染与 100% 原文保真。

use std::borrow::Cow;

/// 候选 Unicode `Zs` 空白哨兵池（Rust `char::is_whitespace()` 均为真，且不会触发 ASCII 结构语法）。
const SENTINEL_CANDIDATES: [char; 5] = ['\u{2008}', '\u{200A}', '\u{2006}', '\u{205F}', '\u{2007}'];

/// 预处理结果：可能借用原文（无需改写时零分配）或返回带哨兵的新文本及所用哨兵字符。
pub struct PreparedMarkdown<'a> {
    pub text: Cow<'a, str>,
    pub sentinel: Option<char>,
}

/// 对 Markdown 文本执行 CJK 友好强调边界预处理。
///
/// 参数:
/// - `text`: 已经过基础控制符清洗与公式分隔符转换的 Markdown 原文
///
/// 返回:
/// - [`PreparedMarkdown`]：若无需注入哨兵则直接借用原文且 `sentinel` 为 `None`
pub fn prepare(text: &str) -> PreparedMarkdown<'_> {
    // 1. 快路径：不存在 `*` 或 `~~` 时直接借用原文，零分配
    if !text.contains('*') && !text.contains("~~") {
        return PreparedMarkdown {
            text: Cow::Borrowed(text),
            sentinel: None,
        };
    }

    // 2. 收集全部需要注入哨兵的字节偏移（仅来自成功配对且原生侧翼规则失效的分隔符）
    let mut insertions: Vec<usize> = Vec::new();
    let mut offset = 0usize;
    let mut fence: Option<(char, usize)> = None;
    let mut para_start: Option<usize> = None;

    for line in text.split_inclusive('\n') {
        let line_start = offset;
        let line_end = offset + line.len();
        offset = line_end;

        let mark = fence_mark(line);
        match (fence, mark) {
            (Some((fc, fn_len)), Some((mc, mn_len)))
                if mc == fc && mn_len >= fn_len && is_closing_fence_line(line, mc, mn_len) =>
            {
                fence = None;
                continue;
            }
            (Some(_), _) => continue,
            (None, Some(open)) => {
                if let Some(start) = para_start.take() {
                    collect_paragraph_insertions(text, start, line_start, &mut insertions);
                }
                fence = Some(open);
                continue;
            }
            (None, None) => {}
        }

        if line.trim().is_empty() {
            if let Some(start) = para_start.take() {
                collect_paragraph_insertions(text, start, line_start, &mut insertions);
            }
        } else if para_start.is_none() {
            para_start = Some(line_start);
        }
    }
    if let Some(start) = para_start {
        collect_paragraph_insertions(text, start, text.len(), &mut insertions);
    }

    if insertions.is_empty() {
        return PreparedMarkdown {
            text: Cow::Borrowed(text),
            sentinel: None,
        };
    }

    // 3. 挑选原文中完全不存在的 Unicode 空白哨兵并按字节偏移一次性拼装输出
    let Some(sentinel) = SENTINEL_CANDIDATES
        .iter()
        .copied()
        .find(|&ch| !text.contains(ch))
    else {
        return PreparedMarkdown {
            text: Cow::Borrowed(text),
            sentinel: None,
        };
    };

    insertions.sort_unstable();
    insertions.dedup();
    let mut out = String::with_capacity(text.len() + insertions.len() * sentinel.len_utf8());
    let mut prev = 0usize;
    for pos in insertions {
        out.push_str(&text[prev..pos]);
        out.push(sentinel);
        prev = pos;
    }
    out.push_str(&text[prev..]);

    PreparedMarkdown {
        text: Cow::Owned(out),
        sentinel: Some(sentinel),
    }
}

/// 单个待配对的强调分隔符连续片段。
#[derive(Debug, Clone)]
struct DelimToken {
    start: usize,
    end: usize,
    ch: u8,
    orig_len: usize,
    rem_len: usize,
    native_open: bool,
    native_close: bool,
    cjk_open: bool,
    cjk_close: bool,
    insert_before: bool,
    insert_after: bool,
}

/// 在单个非代码块段落区间 `text[start..end]` 内扫描、配对分隔符并记录必要的哨兵插入点。
///
/// 参数:
/// - `text`: 完整 Markdown 原文
/// - `start`: 段落起始字节偏移
/// - `end`: 段落结束字节偏移
/// - `out`: 收集到的哨兵插入字节偏移列表
fn collect_paragraph_insertions(text: &str, start: usize, end: usize, out: &mut Vec<usize>) {
    let slice = &text[start..end];
    if !slice.contains('*') && !slice.contains("~~") {
        return;
    }

    // 1. 表格行按未转义 `|` 拆分为独立单元格配对，避免跨列误匹配
    let mut seg_start = 0usize;
    let mut line_start = 0usize;
    for line in slice.split_inclusive('\n') {
        let is_table_row = line.trim_start().starts_with('|');
        if is_table_row {
            if line_start > seg_start {
                match_segment_delimiters(text, start + seg_start, start + line_start, out);
            }
            collect_table_row_insertions(text, start + line_start, line, out);
            seg_start = line_start + line.len();
        }
        line_start += line.len();
    }
    if seg_start < slice.len() {
        match_segment_delimiters(text, start + seg_start, end, out);
    }
}

/// 按单元格边界切分表格行并分别执行分隔符配对（跳过行内代码与转义 `\|`）。
fn collect_table_row_insertions(text: &str, base: usize, line: &str, out: &mut Vec<usize>) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut cell_start = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'`' => {
                let run = count_run(bytes, i, b'`');
                if let Some(close_end) = find_closing_backticks(bytes, i + run, run) {
                    i = close_end;
                } else {
                    i += run;
                }
            }
            b'|' => {
                if i > cell_start {
                    match_segment_delimiters(text, base + cell_start, base + i, out);
                }
                i += 1;
                cell_start = i;
            }
            _ => i += 1,
        }
    }
    if cell_start < bytes.len() {
        match_segment_delimiters(text, base + cell_start, base + bytes.len(), out);
    }
}

/// 在单个连续正文区间 `text[seg_start..seg_end]` 内扫描分隔符并按 CommonMark 栈规则配对。
fn match_segment_delimiters(text: &str, seg_start: usize, seg_end: usize, out: &mut Vec<usize>) {
    let seg = &text[seg_start..seg_end];
    if !seg.contains('*') && !seg.contains("~~") {
        return;
    }

    // 1. 词法扫描：跳过转义、行内代码、数学公式、链接目标与 HTML 标签，提取 `*` 与 `~~` 片段
    let bytes = seg.as_bytes();
    let mut tokens: Vec<DelimToken> = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'\\' if i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() => {
                i += 2;
            }
            b'`' => {
                let run = count_run(bytes, i, b'`');
                if let Some(close_end) = find_closing_backticks(bytes, i + run, run) {
                    i = close_end;
                } else {
                    i += run;
                }
            }
            b'$' => {
                if let Some(next_i) = skip_math_span(seg, i) {
                    i = next_i;
                } else {
                    i += 1;
                }
            }
            b']' if i + 1 < bytes.len() && bytes[i + 1] == b'(' => {
                if let Some(close_paren) = find_link_dest_end(bytes, i + 2) {
                    i = close_paren;
                } else {
                    i += 2;
                }
            }
            b'<' => {
                if let Some(tag_end) = skip_angle_tag(bytes, i) {
                    i = tag_end;
                } else {
                    i += 1;
                }
            }
            b'*' | b'~' => {
                let run = count_run(bytes, i, b);
                let token_end = i + run;
                // 单 `~` 在 pulldown-cmark 中不触发删除线，仅处理 `*` 与双波浪 `~~`
                if b == b'*' || run == 2 {
                    let prev = seg[..i].chars().next_back();
                    let next = seg[token_end..].chars().next();
                    let (native_open, native_close, cjk_open, cjk_close) =
                        classify_flanking(b, run, prev, next);
                    if cjk_open || cjk_close {
                        tokens.push(DelimToken {
                            start: seg_start + i,
                            end: seg_start + token_end,
                            ch: b,
                            orig_len: run,
                            rem_len: run,
                            native_open,
                            native_close,
                            cjk_open,
                            cjk_close,
                            insert_before: false,
                            insert_after: false,
                        });
                    }
                }
                i = token_end;
            }
            _ => {
                let ch_len = seg[i..].chars().next().map_or(1, char::len_utf8);
                i += ch_len;
            }
        }
    }

    if tokens.is_empty() {
        return;
    }

    // 2. 栈配对：从左到右为每个可闭合片段回溯寻找匹配开分隔符，仅在原生侧翼失效时标记哨兵
    let mut stack: Vec<usize> = Vec::new();
    for cur in 0..tokens.len() {
        while tokens[cur].cjk_close && tokens[cur].rem_len > 0 {
            let cur_ch = tokens[cur].ch;
            let cur_orig = tokens[cur].orig_len;
            let cur_both = tokens[cur].cjk_open && tokens[cur].cjk_close;

            let mut matched_pos = None;
            for pos in (0..stack.len()).rev() {
                let oi = stack[pos];
                let opener = &tokens[oi];
                if opener.ch != cur_ch || opener.rem_len == 0 {
                    continue;
                }
                // `~~` 要求双字符精确配对
                if cur_ch == b'~' && (opener.orig_len != 2 || cur_orig != 2) {
                    continue;
                }
                // CommonMark Rule of 3：仅在无需注入单向哨兵且任一端兼具开闭能力时校验
                let opener_both = opener.cjk_open && opener.cjk_close;
                let opener_fixed_open = !opener.native_open;
                let cur_fixed_close = !tokens[cur].native_close;
                if cur_ch == b'*'
                    && ((opener_both && !opener_fixed_open) || (cur_both && !cur_fixed_close))
                    && (opener.orig_len + cur_orig).is_multiple_of(3)
                    && (!opener.orig_len.is_multiple_of(3) || !cur_orig.is_multiple_of(3))
                {
                    continue;
                }
                matched_pos = Some(pos);
                break;
            }

            let Some(pos) = matched_pos else {
                break;
            };
            let oi = stack[pos];
            let use_len = if tokens[oi].rem_len >= 2 && tokens[cur].rem_len >= 2 {
                2
            } else {
                1
            };

            if !tokens[oi].native_open && !tokens[oi].insert_after {
                tokens[oi].insert_before = true;
            }
            if !tokens[cur].native_close && !tokens[cur].insert_before {
                tokens[cur].insert_after = true;
            }

            tokens[oi].rem_len -= use_len;
            tokens[cur].rem_len -= use_len;
            // 丢弃两者之间未闭合的内层分隔符，与 CommonMark 规范一致
            stack.truncate(pos + 1);
            if tokens[oi].rem_len == 0 {
                stack.pop();
            }
        }

        if tokens[cur].rem_len > 0 && tokens[cur].cjk_open && !tokens[cur].insert_after {
            stack.push(cur);
        }
    }

    // 3. 导出所有需要注入哨兵的字节偏移
    for tok in &tokens {
        if tok.insert_before {
            out.push(tok.start);
        }
        if tok.insert_after {
            out.push(tok.end);
        }
    }
}

/// 分别计算 CommonMark 原生与 CJK 友好规则下的开/闭侧翼资格。
fn classify_flanking(
    delim: u8,
    run_len: usize,
    prev: Option<char>,
    next: Option<char>,
) -> (bool, bool, bool, bool) {
    let prev_ws = prev.is_none_or(char::is_whitespace);
    let next_ws = next.is_none_or(char::is_whitespace);
    let prev_punct = prev.is_some_and(is_cmark_punct);
    let next_punct = next.is_some_and(is_cmark_punct);

    let native_open = if next_ws {
        false
    } else if delim == b'~' && run_len > 1 {
        true
    } else {
        !next_punct || prev_ws || prev_punct
    };

    let native_close = if prev_ws {
        false
    } else {
        !prev_punct || next_ws || next_punct
    };

    let cjk_open = if next_ws {
        false
    } else {
        native_open
            || (next_punct && prev.is_some_and(is_cjk_char))
            || next.is_some_and(is_cjk_punct)
    };

    let cjk_close = if prev_ws {
        false
    } else {
        native_close
            || (prev_punct && next.is_some_and(is_cjk_char))
            || prev.is_some_and(is_cjk_punct)
    };

    (native_open, native_close, cjk_open, cjk_close)
}

/// 判断字符是否属于 CommonMark 侧翼规则认定的标点或符号集合（含全角标点与 ASCII 标点）。
#[inline]
fn is_cmark_punct(c: char) -> bool {
    c.is_ascii_punctuation() || (!c.is_alphanumeric() && !c.is_whitespace() && !c.is_control())
}

/// 判断字符是否属于中日韩文字（汉字、假名、谚文、注音）。
#[inline]
fn is_cjk_char(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x3040..=0x30FF
            | 0x3100..=0x312F
            | 0x3130..=0x318F
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF66..=0xFF9F
            | 0x20000..=0x2FA1F
    )
}

/// 判断字符是否属于常见 CJK 全角标点、引号或破折号。
#[inline]
fn is_cjk_punct(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x2014
            | 0x2018..=0x201F
            | 0x2026
            | 0x00B7
            | 0x3001..=0x303F
            | 0xFE10..=0xFE1F
            | 0xFE30..=0xFE6B
            | 0xFF01..=0xFF0F
            | 0xFF1A..=0xFF20
            | 0xFF3B..=0xFF40
            | 0xFF5B..=0xFF65
            | 0xFFE0..=0xFFEE
    )
}

/// 统计从 `start` 起连续相同字节 `target` 的长度。
#[inline]
fn count_run(bytes: &[u8], start: usize, target: u8) -> usize {
    let mut n = 0usize;
    while start + n < bytes.len() && bytes[start + n] == target {
        n += 1;
    }
    n
}

/// 查找与 `run` 个反引号精确匹配的行内代码闭合位置（返回闭合后的下一字节偏移）。
fn find_closing_backticks(bytes: &[u8], mut i: usize, run: usize) -> Option<usize> {
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let n = count_run(bytes, i, b'`');
            if n == run {
                return Some(i + n);
            }
            i += n;
        } else {
            i += 1;
        }
    }
    None
}

/// 尝试跳过行内 `$...$` 或块级 `$$...$$` 数学公式片段。
fn skip_math_span(seg: &str, start: usize) -> Option<usize> {
    let bytes = seg.as_bytes();
    let run = count_run(bytes, start, b'$');
    if run > 2 {
        return None;
    }
    if run == 2 {
        let mut i = start + 2;
        while i + 1 < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'$' && bytes[i + 1] == b'$' {
                return Some(i + 2);
            }
            i += 1;
        }
        return None;
    }
    // 单 `$` 公式：开 `$` 后不得为空白，闭 `$` 前不得为空白且后不得为数字
    let next_ch = seg[start + 1..].chars().next()?;
    if next_ch.is_whitespace() || next_ch == '$' {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'$' {
            let prev_ch = seg[..i].chars().next_back();
            let after_ch = seg[i + 1..].chars().next();
            if prev_ch.is_some_and(|c| !c.is_whitespace())
                && !after_ch.is_some_and(|c| c.is_ascii_digit())
            {
                return Some(i + 1);
            }
        }
        i += 1;
    }
    None
}

/// 跳过 Markdown 链接目标 `(...)`（支持一层嵌套括号与反斜杠转义），返回闭括号后的偏移。
fn find_link_dest_end(bytes: &[u8], mut i: usize) -> Option<usize> {
    let mut depth = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'\n' => return None,
            _ => i += 1,
        }
    }
    None
}

/// 跳过尖括号 HTML 标签或自动链接 `<...>`，避免误改标签属性与自动链接中的 `*`。
fn skip_angle_tag(bytes: &[u8], start: usize) -> Option<usize> {
    let first = *bytes.get(start + 1)?;
    if !(first.is_ascii_alphabetic() || matches!(first, b'/' | b'!' | b'?')) {
        return None;
    }
    let mut i = start + 2;
    while i < bytes.len() {
        match bytes[i] {
            b'>' => return Some(i + 1),
            b'<' | b'\n' => return None,
            _ => i += 1,
        }
    }
    None
}

/// 识别围栏代码块起止标记（兼容引用块 `>` 前缀与前导缩进）。
fn fence_mark(line: &str) -> Option<(char, usize)> {
    let mut t = line.trim_start();
    while let Some(rest) = t.strip_prefix('>') {
        t = rest.trim_start();
    }
    let c = t.chars().next().filter(|&ch| ch == '`' || ch == '~')?;
    let n = t.chars().take_while(|&ch| ch == c).count();
    (n >= 3).then_some((c, n))
}

/// 校验围栏闭合行除起止围栏字符与引用前缀外不再含其他非空字符。
fn is_closing_fence_line(line: &str, ch: char, count: usize) -> bool {
    let mut t = line.trim_start();
    while let Some(rest) = t.strip_prefix('>') {
        t = rest.trim_start();
    }
    let rest = t.trim_end();
    rest.len() == count && rest.chars().all(|c| c == ch)
}
