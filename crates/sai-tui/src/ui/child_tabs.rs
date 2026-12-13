//! 【终端界面】【子会话标签】在正文上方绘制可切换的主会话与子标签。

use ratatui::{Frame, layout::Rect, widgets::Paragraph};

use crate::app::child_tabs::{ChildTab, ChildTabs};
use crate::{linebreak, theme};

/// 子标签与选中区分开登记，防止关闭标签时切换会话
#[derive(Clone, Copy, Debug)]
pub(crate) enum TabAction {
    Select(Option<usize>),
    Close(usize),
}

/// 【终端界面】【绘制标签】在 frame 的 area 顶部绘制 tabs，返回正文区域及标签命中区域
pub(super) fn draw_tabs(
    frame: &mut Frame,
    mut area: Rect,
    tabs: &ChildTabs,
) -> (Rect, Vec<(Rect, TabAction)>) {
    let mut hits = Vec::new();
    if tabs.tabs.is_empty() || area.height < 4 || area.width < 12 {
        return (area, hits);
    }
    // 1. 【终端界面】【主会话标签】保留固定返回入口
    let parent = Rect::new(area.x, area.y, 8, 1);
    let style = if tabs.active.is_none() {
        theme::accent_bold()
    } else {
        theme::dim()
    };
    frame.render_widget(Paragraph::new(" 主会话").style(style), parent);
    hits.push((parent, TabAction::Select(None)));
    // 2. 【终端界面】【子会话标签】窄屏时移动可见范围，保证当前标签可见
    let available = area.width - parent.width;
    let count = tabs.tabs.len().min(usize::from((available / 18).max(1)));
    let start = (tabs.active.unwrap_or(0) + 1).saturating_sub(count);
    let width = (available / count as u16).min(32);
    for (offset, tab) in tabs.tabs.iter().skip(start).take(count).enumerate() {
        let index = start + offset;
        let style = if tabs.active == Some(index) {
            theme::accent_bold()
        } else {
            theme::dim()
        };
        let rect = Rect::new(parent.right() + offset as u16 * width, area.y, width - 2, 1);
        let close = Rect::new(rect.right(), area.y, 2, 1);
        let text = linebreak::clip(&format!(" 子会话 · {}", tab.title), rect.width);
        frame.render_widget(Paragraph::new(text).style(style), rect);
        frame.render_widget(Paragraph::new("×").style(style), close);
        hits.push((rect, TabAction::Select(Some(index))));
        hits.push((close, TabAction::Close(index)));
    }
    area.y += 1;
    area.height -= 1;
    (area, hits)
}

/// 【终端界面】【输入状态】在 frame 的 area 内显示当前 tab 的状态、主会话提醒 waiting 和 view 的待办数，返回底栏热区
pub(super) fn draw_footer(
    frame: &mut Frame,
    mut area: Rect,
    tab: &ChildTab,
    waiting: bool,
    view: &super::ViewState<'_>,
) -> super::footer_hits::FooterHits {
    let mut hits = super::footer_hits::FooterHits::default();
    if view.personal_inbox_pending > 0 || view.active_bot_label.is_some() {
        let (label, mut style) = super::footer::inbox_label(view.personal_inbox_pending);
        let width = (label.len() as u16).min(area.width);
        hits.personal_inbox = Rect::new(area.x, area.y, width, area.height);
        if matches!(
            view.hover,
            super::HoverTarget::FooterChip(super::FooterChip::PersonalInbox)
        ) {
            style = style.bg(theme::palette().row_focus_bg);
        }
        frame.render_widget(Paragraph::new(label).style(style), hits.personal_inbox);
        let step = (width + 2).min(area.width);
        area.x += step;
        area.width -= step;
    }
    let hint = if waiting {
        "主会话待确认"
    } else if tab.pending_send.is_some() {
        "正在发送"
    } else if tab.kind == crate::app::child_tabs::ChildKind::Interactive {
        "Enter 发送给 Worker"
    } else {
        "只读"
    };
    let id = tab.worker_id.as_deref().unwrap_or_default();
    let status = format!("Esc 返回 · {hint} {id} · {}", tab.status);
    frame.render_widget(
        Paragraph::new(linebreak::clip(&status, area.width)).style(theme::dim()),
        area,
    );
    hits
}
