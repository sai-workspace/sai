//! 右侧边栏宽度计算、拖拽比例换算与最小宽度约束。

/// 右侧边栏最小列宽（保证模型名与会话标题仍有可读空间）。
pub(crate) const MIN_SIDEBAR_WIDTH: u16 = 22;
/// 主对话区最小列宽（防止拖动侧栏分隔线把正文压缩到不可读）。
pub(crate) const MIN_MAIN_WIDTH: u16 = 56;

/// 【终端界面】【侧栏宽度】根据终端总宽与用户拖拽比例计算右侧边栏列宽，未拖拽时使用内置断点宽度。
///
/// 参数:
/// - `full_width`: 终端整屏列数
/// - `ratio`: 用户拖拽后持久化的侧栏宽度占比
///
/// 返回:
/// - 终端的右侧边栏列宽；宽度不足 115 列时返回 0 表示隐藏侧栏
pub(crate) fn sidebar_width(full_width: u16, ratio: Option<f32>) -> u16 {
    if full_width < 115 {
        return 0;
    }
    let max_w = full_width
        .saturating_sub(MIN_MAIN_WIDTH)
        .max(MIN_SIDEBAR_WIDTH);
    let default_w = if full_width >= 130 { 36 } else { 30 };
    let Some(ratio) = ratio.filter(|r| r.is_finite()) else {
        return default_w.clamp(MIN_SIDEBAR_WIDTH, max_w);
    };
    let scaled = (full_width as f32 * ratio.clamp(0.12, 0.5)).round() as u16;
    scaled.clamp(MIN_SIDEBAR_WIDTH, max_w)
}

/// 【终端界面】【侧栏宽度】将拖拽后的期望列宽钳制到主栏与侧栏最小宽度约束之间。
///
/// 参数:
/// - `full_width`: 终端整屏列数
/// - `desired`: 根据拖动列坐标计算出的期望侧栏列宽
///
/// 返回:
/// - 钳制在最小侧栏列宽与最大允许占比之间的侧栏列宽
pub(crate) fn clamp_sidebar_width(full_width: u16, desired: u16) -> u16 {
    // 侧栏最多占一半宽度，同时保证主栏不小于 MIN_MAIN_WIDTH，与比例上限 0.5 保持一致
    let half = ((full_width as f32) * 0.5).round() as u16;
    let max_w = full_width
        .saturating_sub(MIN_MAIN_WIDTH)
        .min(half)
        .max(MIN_SIDEBAR_WIDTH);
    desired.clamp(MIN_SIDEBAR_WIDTH, max_w)
}
