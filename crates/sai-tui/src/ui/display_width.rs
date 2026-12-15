//! 【终端】【显示宽度】正文、输入区和抽屉共享列边界。

use ratatui::layout::Rect;
use sai_core::prefs::DisplayWidth;

/// 【终端】【显示宽度】根据主栏 main、档位 width 和速览开关 overview 返回起始列与宽度。
pub(super) fn column(main: Rect, width: DisplayWidth, overview: bool) -> (u16, u16) {
    let cols = main.width;
    let padded = cols.saturating_sub(2).max(cols.min(16));
    let scaled = |percent| (u32::from(cols) * percent / 100u32) as u16;
    let desired = match width {
        DisplayWidth::Narrow if cols >= 64 => scaled(82).min(84),
        DisplayWidth::Wide if cols >= 86 => scaled(92).min(116),
        DisplayWidth::Full => cols,
        _ => padded,
    };
    // 1. 速览使用右侧四列，优先利用现有留白
    if overview && cols >= 32 {
        let w = desired.min(cols - 5);
        return (main.x + ((cols - w) / 2).min(cols - w - 4), w);
    }
    (main.x + (cols - desired) / 2, desired)
}
