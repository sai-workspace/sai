//! Todo / 任务计划 TUI 渲染辅助（核心数据模型与解析逻辑由 `sai-core::todo` 提供）。

use ratatui::style::{Modifier, Style};

pub use sai_core::todo::*;

use crate::theme;
use crate::ui::motion;

/// 返回任务状态对应的纯几何符号与样式（进行中采用 Ember 1.6s 短呼吸动效，绝不使用 Emoji）。
///
/// 参数:
/// - `status`: 任务状态
/// - `animate`: 是否对进行中状态启用呼吸动效
/// - `elapsed_ms`: 应用运行时长（毫秒）
///
/// 返回:
/// - `(状态符号, 符号样式, 标题文字样式)`
pub fn status_visual(
    status: TodoStatus,
    animate: bool,
    elapsed_ms: u64,
) -> (&'static str, Style, Style) {
    match status {
        TodoStatus::Completed => ("✓", theme::good(), theme::dim()),
        TodoStatus::InProgress => {
            let cell = motion::todo_indicator(elapsed_ms, animate);
            (
                cell.glyph,
                cell.style,
                theme::text().add_modifier(Modifier::BOLD),
            )
        }
        TodoStatus::Failed => ("✕", theme::error(), theme::error()),
        TodoStatus::Skipped => ("–", theme::faint(), theme::faint()),
        TodoStatus::Pending => ("○", theme::dim(), theme::text()),
    }
}
