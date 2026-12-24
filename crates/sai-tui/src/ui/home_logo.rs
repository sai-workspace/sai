//! 启动首页三色像素块 Logo（参考 pi 的几何块面构成）。

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::theme;

/// 首页像素块 Logo 的列数（由两行半块字符组成的双色块面标识）。
pub(super) const LOGO_COLS: u16 = 5;

/// 【启动首页】【像素标识】按当前主题调色板生成 2 行 5 列三色像素块 Logo。
///
/// 返回:
/// - 长度为 2 的文本行数组，分别对应 Logo 的上下两行
pub(super) fn logo_lines() -> [Line<'static>; 2] {
    let p = theme::palette();
    let resolve = |color: Color| if color == Color::Reset { p.text } else { color };
    let colors = [resolve(p.accent), resolve(p.picked), resolve(p.warn)];
    // 1. 4 行像素 × 5 列：上方主色盖块、中部冷色横条、右下角暖色收尾，形成类似 pi 的三色块面构成
    const PIXELS: [[u8; 5]; 4] = [
        [1, 1, 1, 1, 1],
        [1, 1, 0, 0, 0],
        [0, 2, 2, 2, 2],
        [0, 0, 0, 3, 3],
    ];
    // 2. 将相邻两行像素按上下半块映射为终端字符，同一列双色时用背景色承载下半块
    let build_row = |top_row: &[u8; 5], bottom_row: &[u8; 5]| -> Line<'static> {
        let spans: Vec<Span<'static>> = top_row
            .iter()
            .zip(bottom_row.iter())
            .map(|(&top, &bottom)| match (top, bottom) {
                (0, 0) => Span::raw(" "),
                (t, 0) => Span::styled("▀", Style::new().fg(colors[(t - 1) as usize])),
                (0, b) => Span::styled("▄", Style::new().fg(colors[(b - 1) as usize])),
                (t, b) if t == b => Span::styled("█", Style::new().fg(colors[(t - 1) as usize])),
                (t, b) => Span::styled(
                    "▀",
                    Style::new()
                        .fg(colors[(t - 1) as usize])
                        .bg(colors[(b - 1) as usize]),
                ),
            })
            .collect();
        Line::from(spans)
    };
    [
        build_row(&PIXELS[0], &PIXELS[1]),
        build_row(&PIXELS[2], &PIXELS[3]),
    ]
}
