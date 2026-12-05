//! 子代理正文卡片：窄屏也能查看摘要，不展示实时步骤。

use ratatui::text::Span;

use super::{fold, RenderRow, RowAction, RowCopyMeta, ToolLabelStyle};
use crate::subagent::{Agent, Phase};
use crate::{linebreak, theme};

/// 【子代理】【绘制摘要】为 `entry_id` 的子任务生成卡片；`expanded` 控制详情，`width` 限定列宽。
pub(super) fn append(
    entry_id: u64,
    agents: &[Agent],
    expanded: bool,
    width: u16,
    tool_labels: ToolLabelStyle,
    rows: &mut Vec<RenderRow>,
) {
    let mut rendered_any = false;
    let prefix = tool_labels.subagent_label();
    for agent in agents.iter().filter(|agent| agent.entry_id == entry_id) {
        rendered_any = true;
        // 状态符固定在第 0 列对齐其他时间线卡片，折叠三角置于行尾
        let (icon, style) = match agent.phase {
            Phase::Failed => ("✕", theme::error()),
            Phase::Completed => ("✓", theme::good()),
            Phase::Stopped => ("○", theme::faint()),
            Phase::Launched => ("◌", theme::dim()),
            Phase::Launching | Phase::Running => {
                let cell = crate::ui::motion::static_ember_indicator();
                (cell.glyph, cell.style)
            }
        };
        let mark = if expanded { " ▾" } else { " ▸" };
        let body_text = format!("{prefix} · {}", agent.headline_styled(tool_labels));
        let clipped = linebreak::clip(&body_text, width.saturating_sub(5).max(4));
        rows.push(RenderRow {
            entry_id,
            spans: vec![
                Span::styled(format!("{icon} "), style),
                Span::styled(clipped, style),
                Span::styled(mark, theme::faint()),
            ],
            links: Vec::new(),
            buttons: Vec::new(),
            action: RowAction::Toggle,
            copy_meta: RowCopyMeta::default(),
        });
        if expanded {
            for detail in agent.details() {
                rows.push(RenderRow {
                    entry_id,
                    spans: vec![Span::styled(
                        linebreak::clip(&format!("  {detail}"), width),
                        theme::dim(),
                    )],
                    links: Vec::new(),
                    buttons: Vec::new(),
                    action: RowAction::Toggle,
                    copy_meta: RowCopyMeta::default(),
                });
            }
        }
    }
    if expanded && rendered_any {
        rows.push(fold::collapse_bar(entry_id, width, tool_labels));
    }
}
