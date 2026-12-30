//! 【供应商接入】【终端测试】复用真实按键分发和终端缓冲区，按显示列宽读取中文字符。

use super::App;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};

/// 【供应商接入】【按键】将 code 作为普通按键发送给 app，无返回值。
pub(super) fn key(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

/// 【供应商接入】【渲染】按宽度 width 和高度 height 绘制 app，返回可见文本并更新鼠标命中区域。
pub(in crate::app) fn draw(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    use unicode_width::UnicodeWidthStr;
    let buffer = term.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        let mut x = 0;
        while x < width {
            let symbol = buffer[(x, y)].symbol();
            out.push_str(symbol);
            x += symbol.width().max(1) as u16;
        }
        out.push('\n');
    }
    out
}
