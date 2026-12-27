//! 【本地终端】【按键编码】将宿主按键转换为伪终端输入，兼容传统控制字节和增强键盘协议。

use alacritty_terminal::term::TermMode;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// 【本地终端】【切换快捷键】判断 key 是否为 Ctrl+/，包括传统终端 0x1f 在 crossterm 中对应的 Ctrl+7。
pub(super) fn is_toggle(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('/' | '7' | '_')) && key.modifiers == KeyModifiers::CONTROL
        || key.code == KeyCode::Char('\x1f') && (key.modifiers - KeyModifiers::CONTROL).is_empty()
}

/// 【本地终端】【粘贴编码】按 mode 中的括号粘贴开关转换 text，返回不含嵌套终止序列的字节。
pub(super) fn paste(text: &str, mode: TermMode) -> Vec<u8> {
    let text = text.replace(['\x00', '\x1b', '\u{9b}'], "");
    if text.is_empty() {
        return Vec::new();
    }
    if mode.contains(TermMode::BRACKETED_PASTE) {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// 【本地终端】【控制字符】将组合键字符 ch 还原为 ASCII 控制字节，无法映射时返回空值。
fn control(ch: char) -> Option<u8> {
    match ch.to_ascii_uppercase() {
        ' ' | '2' => Some(0),
        '3'..='7' => Some(ch as u8 - b'3' + 27),
        '8' | '?' => Some(127),
        '@'..='_' => Some(ch as u8 & 31),
        _ if ch.is_ascii_control() => Some(ch as u8),
        _ => None,
    }
}

/// 【本地终端】【按键转换】根据终端 mode 编码 key，返回 UTF-8 文本、控制字节或功能键序列。
pub(super) fn encode(key: KeyEvent, mode: TermMode) -> Vec<u8> {
    use KeyCode::*;
    let mods = key.modifiers;
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let alt = mods.contains(KeyModifiers::ALT);
    let shift = mods.contains(KeyModifiers::SHIFT);
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    // 1. 按应用光标模式和修饰键选择 xterm 功能键格式
    let special = |suffix: char, application: bool| {
        if modifier != 1 {
            format!("\x1b[1;{modifier}{suffix}")
        } else if application {
            format!("\x1bO{suffix}")
        } else {
            format!("\x1b[{suffix}")
        }
    };
    let tilde = |number: u8| {
        if modifier == 1 {
            format!("\x1b[{number}~")
        } else {
            format!("\x1b[{number};{modifier}~")
        }
    };
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let sequence = match key.code {
        Up => special('A', app_cursor),
        Down => special('B', app_cursor),
        Right => special('C', app_cursor),
        Left => special('D', app_cursor),
        Home => special('H', app_cursor),
        End => special('F', app_cursor),
        Insert => tilde(2),
        Delete => tilde(3),
        PageUp => tilde(5),
        PageDown => tilde(6),
        F(n @ 1..=4) => special(char::from(b'P' + n - 1), true),
        F(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)]),
        BackTab => "\x1b[Z".into(),
        Tab if shift => "\x1b[Z".into(),
        // 2. Alt 作为转义前缀，普通字符保留完整 UTF-8 编码
        code => {
            let mut bytes = Vec::with_capacity(5);
            if alt {
                bytes.push(0x1b);
            }
            match code {
                Char(ch) if ctrl => match control(ch) {
                    Some(byte) => bytes.push(byte),
                    None => return Vec::new(),
                },
                Char(ch) => bytes.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes()),
                Enter => bytes.push(b'\r'),
                Backspace => bytes.push(if ctrl { 8 } else { 127 }),
                Tab => bytes.push(b'\t'),
                Esc => bytes.push(0x1b),
                Null => bytes.push(0),
                _ => return Vec::new(),
            }
            return bytes;
        }
    };
    sequence.into_bytes()
}
