//! 终端控制序列与不可打印控制字符清洗模块。
//!
//! 防止工具输出或外部文本中的 `\r\r\n`、孤立 `\r`、ANSI/VT 转义序列以及 C0/DEL/C1 控制字符
//! 写入 `ratatui` 单元格后触发终端硬件光标回退或跳行，导致 TUI 画面错位与右侧文字残影悬浮。

use std::borrow::Cow;

use ratatui::buffer::Buffer;
use unicode_width::UnicodeWidthChar;

/// 判断字符是否属于会破坏终端单元格排版、移动硬件光标或引起宽窄失配的危险字符
/// （含 `\n`、DEL、C1、软连字符、零宽连接/空格、Emoji 变体选择符与 BiDi 覆盖符）。
#[inline]
fn is_unsafe_cell_char(ch: char) -> bool {
    let cp = ch as u32;
    cp < 0x20
        || cp == 0x7f
        || (0x80..=0x9f).contains(&cp)
        || matches!(
            cp,
            0x00ad
                | 0x200b..=0x200d
                | 0x2028
                | 0x2029
                | 0x202a..=0x202e
                | 0x2066..=0x2069
                | 0xfe0e
                | 0xfe0f
                | 0xfeff
        )
}

/// 判断字符是否属于多行文本中的危险控制字符（保留合法 `\n`，防止 `·`/`×` 等 `0xC2` 字符击穿快路径）。
#[inline]
fn is_unsafe_multiline_char(ch: char) -> bool {
    ch != '\n' && is_unsafe_cell_char(ch)
}

/// 判断字节切片是否可能包含危险控制字符或零宽/变体排版字符（精确到 UTF-8 第二字节，跳过安全盒线与中文标点）。
#[inline]
fn bytes_may_contain_unsafe(bytes: &[u8], allow_newline: bool) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x20 {
            if !(allow_newline && b == b'\n') {
                return true;
            }
        } else if b == 0x7f {
            return true;
        } else if b == 0xc2 && i + 1 < bytes.len() {
            let b1 = bytes[i + 1];
            if (0x80..=0x9f).contains(&b1) || b1 == 0xad {
                return true;
            }
        } else if b == 0xe2 && i + 1 < bytes.len() {
            let b1 = bytes[i + 1];
            if b1 == 0x80 || b1 == 0x81 {
                return true;
            }
        } else if b == 0xef && i + 1 < bytes.len() {
            let b1 = bytes[i + 1];
            if b1 == 0xb8 || b1 == 0xbb {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// 快速检测字符串是否包含需要清洗的回车、制表、ESC、C0/DEL/C1 或零宽/变体排版字符。
#[inline]
fn needs_multiline_sanitize(text: &str) -> bool {
    bytes_may_contain_unsafe(text.as_bytes(), true) && text.chars().any(is_unsafe_multiline_char)
}

/// 剥离常见 7-bit 与 8-bit C1 ANSI/VT 终端转义序列（CSI / OSC / DCS / SOS / PM / APC / 双字节 ESC）。
///
/// 参数:
/// - `text`: 可能包含终端着色或光标控制转义码的原始文本
///
/// 返回:
/// - 不含转义码的借用或新分配文本
pub fn strip_ansi(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let has_c1_esc = bytes
        .windows(2)
        .any(|w| w[0] == 0xc2 && matches!(w[1], 0x90 | 0x98 | 0x9b | 0x9d | 0x9e | 0x9f));
    if !bytes.contains(&0x1b) && !has_c1_esc {
        return Cow::Borrowed(text);
    }

    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let mut seg_start = 0usize;

    while i < bytes.len() {
        // 0. 处理 8-bit C1 控制序列（UTF-8 编码：0xC2 0x9B=CSI, 0x9D=OSC, 0x90/98/9E/9F=DCS/SOS/PM/APC）
        if bytes[i] == 0xc2 && i + 1 < bytes.len() {
            match bytes[i + 1] {
                0x9b => {
                    out.push_str(&text[seg_start..i]);
                    i += 2;
                    while i < bytes.len() && (0x20..=0x3f).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() && (0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    seg_start = i;
                    continue;
                }
                0x9d => {
                    out.push_str(&text[seg_start..i]);
                    i += 2;
                    i = skip_string_seq(bytes, i, true);
                    seg_start = i;
                    continue;
                }
                0x90 | 0x98 | 0x9e | 0x9f => {
                    out.push_str(&text[seg_start..i]);
                    i += 2;
                    i = skip_string_seq(bytes, i, false);
                    seg_start = i;
                    continue;
                }
                _ => {}
            }
        }
        if bytes[i] != 0x1b {
            i += 1;
            continue;
        }
        out.push_str(&text[seg_start..i]);
        i += 1;
        if i >= bytes.len() {
            seg_start = i;
            break;
        }
        match bytes[i] {
            // 1. CSI 序列：ESC [ <参数字节 0x30..=0x3F>* <中间字节 0x20..=0x2F>* <终结字节 0x40..=0x7E>
            b'[' => {
                i += 1;
                while i < bytes.len() && (0x20..=0x3f).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() && (0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
            }
            // 2. OSC 序列：ESC ] ... (BEL | 7-bit ST | 8-bit ST)，遇未闭合换行停止以避免吞噬后续正文
            b']' => {
                i = skip_string_seq(bytes, i + 1, true);
            }
            // 3. DCS / SOS / PM / APC 字符串序列：ESC P/X/^/_ ... (7-bit ST | 8-bit ST)
            b'P' | b'X' | b'^' | b'_' => {
                i = skip_string_seq(bytes, i + 1, false);
            }
            // 4. nF 多字节转义序列（如字符集切换 ESC ( B）
            0x20..=0x2f => {
                while i < bytes.len() && (0x20..=0x2f).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() && (0x30..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
            }
            // 5. 双字节 Fe/Fp/Fs 转义序列（如 ESC M / ESC 7）
            0x30..=0x7e => {
                i += 1;
            }
            // 6. 孤立 ESC 后紧跟控制符或非 ASCII 字节，仅丢弃 ESC 本身
            _ => {}
        }
        seg_start = i;
    }

    if seg_start < text.len() {
        out.push_str(&text[seg_start..]);
    }
    Cow::Owned(out)
}

/// 跳过 OSC / DCS / SOS / PM / APC 字符串转义序列体，遇 BEL（可选）、7-bit ST (`ESC \`)、
/// 8-bit ST (`0xC2 0x9C`) 或换行/回车即停止，避免未闭合序列吞噬后续正文。
fn skip_string_seq(bytes: &[u8], mut i: usize, allow_bel: bool) -> usize {
    while i < bytes.len() {
        if allow_bel && bytes[i] == 0x07 {
            return i + 1;
        }
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
            return i + 2;
        }
        if bytes[i] == 0xc2 && i + 1 < bytes.len() && bytes[i + 1] == 0x9c {
            return i + 2;
        }
        if bytes[i] == b'\n' || bytes[i] == b'\r' {
            return i;
        }
        i += 1;
    }
    i
}

/// 规范化文本换行符：将任意 `\r+\n`（含 PTY 二次转义产生的 `\r\r\n`）折叠为 `\n`，
/// 丢弃末尾孤立 `\r+`，并将行中孤立 `\r+` 转为 `\n`，保留原始制表符不变。
///
/// 参数:
/// - `text`: 原始文本
///
/// 返回:
/// - 不含 `\r` 的规范化文本
pub fn normalize_line_endings(text: &str) -> Cow<'_, str> {
    if !text.contains('\r') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            // 1. 吞掉连续的 \r（例如 GitHub CRLF 经过 PTY ONLCR 后变成 \r\r\n）
            while chars.peek() == Some(&'\r') {
                chars.next();
            }
            // 2. 若后接 \n 则整体折叠为单个 \n；若在文本末尾则直接忽略；否则转为换行防回写错位
            match chars.peek() {
                Some(&'\n') => {
                    chars.next();
                    out.push('\n');
                }
                None => {}
                Some(_) => out.push('\n'),
            }
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

/// 清洗多行终端展示文本：剥离 ANSI 转义码、规范化 `\r\r\n`/`\r`、按列展开 Tab 并剔除 C0/DEL/C1 控制符。
///
/// 参数:
/// - `text`: 待渲染的多行文本（工具输出、命令正文、Markdown、思考块等）
/// - `tab_width`: 制表符对齐列宽
///
/// 返回:
/// - 可安全送入折行与 `ratatui` 渲染的纯多行文本
pub fn sanitize_multiline(text: &str, tab_width: usize) -> String {
    sanitize_multiline_cow(text, tab_width).into_owned()
}

/// 【终端界面】【清洗正文】按 tab_width 处理 text 的制表符和控制字符，无需清洗时返回借用的原文。
pub fn sanitize_multiline_cow(text: &str, tab_width: usize) -> Cow<'_, str> {
    if !needs_multiline_sanitize(text) {
        return Cow::Borrowed(text);
    }
    let stripped = strip_ansi(text);
    let normalized = normalize_line_endings(&stripped);
    let tab = tab_width.max(1);

    let mut out = String::with_capacity(normalized.len());
    let mut col = 0usize;
    for ch in normalized.chars() {
        match ch {
            '\n' | '\u{0085}' => {
                out.push('\n');
                col = 0;
            }
            '\t' => {
                let spaces = tab - (col % tab);
                for _ in 0..spaces {
                    out.push(' ');
                }
                col += spaces;
            }
            c if is_unsafe_cell_char(c) => {}
            c => {
                out.push(c);
                col += c.width().unwrap_or(0);
            }
        }
    }
    Cow::Owned(out)
}

/// 清洗单行代码或明细行文本：剥离 ANSI 转义码、按列展开 Tab 并剔除换行与一切 C0/DEL/C1 控制符。
///
/// 参数:
/// - `line`: 已按行切分出的单行源码或 Diff 文本
/// - `tab_width`: 制表符对齐列宽
///
/// 返回:
/// - 不含换行与控制字符的安全单行文本
pub fn sanitize_code_line(line: &str, tab_width: usize) -> String {
    if !needs_multiline_sanitize(line) && !line.contains('\n') {
        return line.to_string();
    }
    let stripped = strip_ansi(line);
    let tab = tab_width.max(1);
    let mut out = String::with_capacity(stripped.len());
    let mut col = 0usize;
    for ch in stripped.chars() {
        if ch == '\t' {
            let spaces = tab - (col % tab);
            for _ in 0..spaces {
                out.push(' ');
            }
            col += spaces;
        } else if !is_unsafe_cell_char(ch) {
            out.push(ch);
            col += ch.width().unwrap_or(0);
        }
    }
    out
}

/// 清洗单行标题/标签文本：剥离 ANSI 转义码，将换行/回车/制表折叠为空格，并剔除其余控制符。
///
/// 参数:
/// - `text`: 单行展示的标题、摘要或标签文本
///
/// 返回:
/// - 可安全单行截断与渲染的纯文本
pub fn sanitize_inline(text: &str) -> String {
    if !needs_multiline_sanitize(text) && !text.contains('\n') {
        return text.to_string();
    }
    let stripped = strip_ansi(text);
    let mut out = String::with_capacity(stripped.len());
    let mut prev_space = false;
    for ch in stripped.chars() {
        match ch {
            '\r' | '\n' | '\t' | '\u{0085}' => {
                if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
            }
            c if is_unsafe_cell_char(c) => {}
            c => {
                out.push(c);
                prev_space = false;
            }
        }
    }
    out
}

/// 帧缓冲兜底清洗：在 `ratatui` 冲刷到终端前扫描整帧单元格，确保绝无控制符或零宽/变体选择符漏出。
///
/// 参数:
/// - `buf`: 本帧待提交的 `ratatui` 屏幕缓冲区
pub fn sanitize_buffer(buf: &mut Buffer) {
    for cell in &mut buf.content {
        if cell.skip {
            continue;
        }
        let sym = cell.symbol();
        let bytes = sym.as_bytes();
        // 单字节可打印 ASCII 快路径，覆盖绝大多数空白与英文字符格
        if bytes.len() == 1 && (0x20..0x7f).contains(&bytes[0]) {
            continue;
        }
        let has_unsafe =
            bytes_may_contain_unsafe(bytes, false) && sym.chars().any(is_unsafe_cell_char);
        if has_unsafe {
            let cleaned: String = sym.chars().filter(|&c| !is_unsafe_cell_char(c)).collect();
            if cleaned.is_empty() {
                cell.set_symbol(" ");
            } else {
                cell.set_symbol(&cleaned);
            }
        }
    }
}

/// 在同步帧内物理擦拭正文右侧 1~2 列空白缓冲槽，彻底消除终端字体宽窄差异导致的孤立残影（如溢出 `▸`），
/// 并在擦拭完成后精确恢复硬件光标位置。
///
/// 参数:
/// - `out`: 终端输出流（位于 `BeginSynchronizedUpdate .. EndSynchronizedUpdate` 之间）
/// - `rect`: 待擦拭的右侧缓冲槽矩形（已排除弹窗、补全菜单与可见滚动条）
/// - `bg`: 当前主题背景色（透明模式为 `Color::Reset`）
/// - `cursor_pos`: 本帧应恢复的硬件光标位置
///
/// 返回:
/// - 写入成功返回 `Ok(())`
pub fn scrub_gutter_spaces<W: std::io::Write>(
    out: &mut W,
    rect: ratatui::layout::Rect,
    bg: ratatui::style::Color,
    cursor_pos: Option<(u16, u16)>,
) -> std::io::Result<()> {
    use crossterm::style::{Color as CtColor, ResetColor, SetBackgroundColor};
    use crossterm::{cursor, queue};

    if rect.width == 0 || rect.height == 0 {
        return Ok(());
    }
    let blanks = " ".repeat(usize::from(rect.width));
    queue!(out, cursor::Hide)?;
    match bg {
        ratatui::style::Color::Rgb(r, g, b) => {
            queue!(out, SetBackgroundColor(CtColor::Rgb { r, g, b }))?;
        }
        ratatui::style::Color::Indexed(i) => {
            queue!(out, SetBackgroundColor(CtColor::AnsiValue(i)))?;
        }
        _ => {
            queue!(out, ResetColor)?;
        }
    }
    for y in rect.y..rect.bottom() {
        queue!(out, cursor::MoveTo(rect.x, y))?;
        out.write_all(blanks.as_bytes())?;
    }
    queue!(out, ResetColor)?;
    if let Some((cx, cy)) = cursor_pos {
        queue!(out, cursor::MoveTo(cx, cy), cursor::Show)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use super::{
        normalize_line_endings, sanitize_buffer, sanitize_code_line, sanitize_inline,
        sanitize_multiline, strip_ansi,
    };

    #[test]
    fn collapses_double_cr_lf_from_pty_github_release() {
        let raw = "=== WINC v0.2.0 RELEASE ===\r\nWinc Apache-2.0\r\r\n\r\r\n### ✨ Feature\r\r\n- Shape complex scripts\r\r\n";
        let clean = sanitize_multiline(raw, 4);
        assert!(!clean.contains('\r'), "must not retain CR: {clean:?}");
        assert_eq!(
            clean.lines().collect::<Vec<_>>(),
            vec![
                "=== WINC v0.2.0 RELEASE ===",
                "Winc Apache-2.0",
                "",
                "### ✨ Feature",
                "- Shape complex scripts",
            ]
        );
    }

    /// 【终端界面】【清洗正文】无参数，验证普通文本不复制且特殊字符仍按列清洗，无返回值。
    #[test]
    fn multiline_borrows_unchanged_input() {
        let text = "abc\n中文";
        assert!(
            matches!(super::sanitize_multiline_cow(text, 4), std::borrow::Cow::Borrowed(s) if std::ptr::eq(s, text))
        );
        assert_eq!(
            super::sanitize_multiline_cow("中\tA\r\n\x1b[31mB", 4),
            "中  A\nB"
        );
    }

    #[test]
    fn strips_ansi_csi_osc_and_control_chars_preserving_unicode() {
        let raw = "\x1b[1;32mOK\x1b[0m \x1b]8;;https://example.com\x07link\x1b]8;;\x1b\\ \x07\x08\x7f\u{009b}中文✨\tX";
        assert_eq!(strip_ansi(raw), "OK link \x07\x08\x7f中文✨\tX");
        assert_eq!(strip_ansi("\u{009b}31mRED\u{009b}0m"), "RED");
        assert_eq!(sanitize_multiline("a\u{202e}b\u{2028}c", 4), "abc");
        assert!(!super::needs_multiline_sanitize("640×320 · 正常\n第二行"));
        // "OK link 中文✨" 宽度 8 + 2 + 2 + 2 = 14，对齐到 4 列制表位 16 需补 2 个空格
        assert_eq!(sanitize_multiline(raw, 4), "OK link 中文✨  X");
        assert_eq!(sanitize_code_line("a\tb\r\x1b[31m!\x1b[0m", 4), "a   b!");
        assert_eq!(
            sanitize_inline("hello\r\r\n\tworld\x1b[31m!\x1b[0m"),
            "hello world!"
        );
    }

    #[test]
    fn normalize_line_endings_handles_bare_cr_and_trailing_cr() {
        assert_eq!(normalize_line_endings("10%\r100%\r"), "10%\n100%");
        assert_eq!(normalize_line_endings("a\r\r\nb\r\nc"), "a\nb\nc");
    }

    #[test]
    fn sanitize_buffer_strips_injected_cr_from_cells() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 4, 1));
        buf[(0, 0)].set_symbol("s\r");
        buf[(1, 0)].set_symbol("\r");
        buf[(2, 0)].set_symbol("\u{009b}");
        buf[(3, 0)].set_symbol("✨");
        sanitize_buffer(&mut buf);
        assert_eq!(buf[(0, 0)].symbol(), "s");
        assert_eq!(buf[(1, 0)].symbol(), " ");
        assert_eq!(buf[(2, 0)].symbol(), " ");
        assert_eq!(buf[(3, 0)].symbol(), "✨");
    }

    #[test]
    fn expanded_tool_output_with_double_cr_lf_and_ansi_never_leaks_control_chars_to_buffer() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        use crate::app::App;
        use crate::theme::{self, ThemePreset};

        theme::init(ThemePreset::CatppuccinMocha, true);
        let mut app = App::new(None, "/tmp/agy-tui".into(), None, false, false);
        app.connecting = false;
        app.transcript.push_user("看看 release".into(), Vec::new());

        let raw_output = concat!(
            "Created At: 2026-11-30T04:24:06+09:00\n",
            "Command output:\n",
            "=== WINC v0.2.0 RELEASE ===\r\n",
            "https://github.com/DEEIX-AI/Winc/releases/tag/v0.2.0\r\n",
            "Winc is licensed under GPL-3.0-or-later from this version; earlier versions remain under Apache-2.0\r\r\n",
            "\r\r\n",
            "### ✨ Feature\r\r\n",
            "\r\r\n",
            "- Shape complex scripts in the editor and terminal, each cluster drawn in the cells of its own characters\r\r\n",
            "- Set the editor font weight apart from the interface (`editor.fontWeight`) (#539)\r\r\n",
            "\x1b[32m- ANSI colored line\x1b[0m\rprogress\x07\r\r\n",
        );
        let tid = app.transcript.upsert_tool(
            "cmd-1".into(),
            Some("run_command".into()),
            Some("python3 fetch_release.py".into()),
            Some("execute".into()),
            Some("completed".into()),
            Some(serde_json::json!({ "CommandLine": "python3 fetch_release.py" })),
            Some(raw_output.into()),
            Vec::new(),
        );
        app.transcript.toggle_entry(tid);

        let mut term = Terminal::new(TestBackend::new(100, 32)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let buf = term.backend().buffer();
        use unicode_width::UnicodeWidthStr;

        let mut rendered = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let sym = buf[(x, y)].symbol();
                assert!(
                    !sym.chars().any(super::is_unsafe_cell_char),
                    "unsafe control char leaked into buffer cell ({x},{y}): {sym:?}"
                );
            }
            let mut x = 0u16;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                rendered.push_str(sym);
                x += u16::try_from(sym.width()).unwrap_or(1).max(1);
            }
            rendered.push('\n');
        }
        assert!(
            rendered.contains("WINC v0.2.0 RELEASE"),
            "missing header:\n{rendered}"
        );
        assert!(
            rendered.contains("### ✨ Feature"),
            "missing feature heading:\n{rendered}"
        );
        assert!(
            rendered.contains("ANSI colored line"),
            "missing ANSI-stripped line:\n{rendered}"
        );
        assert!(
            rendered.contains("progress"),
            "missing bare-CR split line:\n{rendered}"
        );
    }

    #[test]
    fn strips_variation_selectors_zwj_and_scrubs_right_gutter_with_cursor_restore() {
        let dirty = "hello\u{fe0f}\u{200d}\u{200b}\u{feff}\u{00ad}world";
        assert_eq!(sanitize_inline(dirty), "helloworld");
        assert_eq!(sanitize_multiline(dirty, 4), "helloworld");

        let mut out = Vec::new();
        super::scrub_gutter_spaces(
            &mut out,
            ratatui::layout::Rect::new(80, 2, 2, 3),
            ratatui::style::Color::Reset,
            Some((10, 20)),
        )
        .unwrap();
        let seq = String::from_utf8_lossy(&out);
        assert!(seq.contains("  "), "expected gutter blank spaces: {seq:?}");
        assert!(
            seq.contains("\x1b[21;11H"),
            "expected cursor restore: {seq:?}"
        );
    }
}
