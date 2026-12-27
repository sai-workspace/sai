//! 【用量统计】【终端面板】固定时间选择器，正文与模型明细随终端高度滚动。

mod chart;
mod rows;
#[cfg(test)]
mod tests;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use sai_core::usage_stats::Period;

use super::HoverTarget;
use super::overlay_hits::{OverlayFooterAction as Action, UsageModalHits, build_right_hint_line};
use super::pulse_line::draw_scrollbar_styled;
use crate::app::{UsageModalState, usage_stats::StatsState};
use crate::i18n::{UiLang, t};
use crate::{linebreak, theme};

/// 【用量统计】【绘制弹窗】按 area、modal 滚动状态、stats 和 hover 绘制 lang 对应的面板到 frame，返回热区与滚动范围。
pub(super) fn draw(
    frame: &mut Frame,
    area: Rect,
    modal: &UsageModalState,
    stats: &StatsState,
    hover: &HoverTarget,
    lang: UiLang,
) -> UsageModalHits {
    let w = area
        .width
        .saturating_sub(if area.width >= 62 { 4 } else { 0 })
        .min(104);
    let h = area
        .height
        .saturating_sub(if area.height >= 23 { 2 } else { 0 })
        .min(match stats.report() {
            Some(r) if r.totals.calls == 0 => 10,
            Some(r) if w >= 88 && r.providers.len() <= 3 => (23 + r.models.len().min(10)) as u16,
            _ => 33,
        });
    let popup = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    let mut hits = UsageModalHits {
        popup,
        ..Default::default()
    };
    if w < 5 || h < 4 {
        return hits;
    }
    // 1. 固定标题、时间选择器和底部操作，避免翻页时丢失范围
    let footer = [
        (t(lang, "[ ] 时段", "[ ] Bar"), None),
        (" · ", None),
        (t(lang, "↑↓ 滚动", "↑↓ Scroll"), None),
        (" · ", None),
        (t(lang, "S 额度", "S Quota"), Some(Action::UsageSwitch)),
        (" · ", None),
        (t(lang, "R 刷新", "R Refresh"), Some(Action::Refresh)),
        (" · ", None),
        (t(lang, "Esc 关闭", "Esc Close"), Some(Action::Close)),
    ];
    let (bottom, actions) = build_right_hint_line(popup, popup.bottom() - 1, &footer, hover);
    hits.footer_actions = actions;
    let p = theme::palette();
    let title = if w >= 50 {
        t(
            lang,
            " 用量统计 · 本机内置会话 ",
            " Usage statistics · Local built-in sessions ",
        )
    } else {
        t(lang, " 用量统计 ", " Usage statistics ")
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .style(Style::new().fg(p.text).bg(p.panel_bg))
        .border_style(theme::accent())
        .title_top(Span::styled(title, theme::accent_bold()))
        .title_bottom(bottom);
    frame.render_widget(super::ClearOverlay, popup);
    frame.render_widget(block, popup);
    let top = Rect::new(popup.x + 2, popup.y + 1, w - 4, 1);
    selector(frame, top, stats.period, lang, hover, &mut hits);
    let body = Rect::new(top.x, top.bottom(), top.width, h - 3);
    // 2. 仅注册滚动之后可见的柱图，避免热区穿透到表格
    let content = rows::build(stats, body, hover, lang);
    let visible = usize::from(body.height);
    let count = content.lines.len();
    hits.visible_rows = visible;
    hits.max_scroll = count.saturating_sub(visible);
    let offset = modal.scroll.min(hits.max_scroll);
    for (x, y, width, height, index) in content.bars {
        let first = y.max(offset);
        let end = (y + height).min(offset + visible);
        if first < end {
            let rect = Rect::new(
                body.x + x,
                body.y + (first - offset) as u16,
                width,
                (end - first) as u16,
            );
            hits.footer_actions.push((rect, Action::UsageBucket(index)));
        }
    }
    let slice: Vec<_> = content
        .lines
        .into_iter()
        .skip(offset)
        .take(visible)
        .collect();
    frame.render_widget(Paragraph::new(slice), body);
    if hits.max_scroll > 0 {
        let rail = Rect::new(popup.right() - 2, body.y, 1, body.height);
        draw_scrollbar_styled(frame, rail, count, visible, offset, false);
    }
    hits
}

/// 【用量统计】【时间选择】按选中范围 period、语言 lang 与 hover 在 frame 的 rect 绘制按钮，登记 hits，无返回值。
fn selector(
    frame: &mut Frame,
    rect: Rect,
    period: Period,
    lang: UiLang,
    hover: &HoverTarget,
    hits: &mut UsageModalHits,
) {
    let labels = if rect.width < 28 {
        [t(lang, "今", "1d"), "7d", "30d", t(lang, "全部", "All")]
    } else {
        [
            t(lang, "今天", "Today"),
            t(lang, "7 天", "7d"),
            t(lang, "30 天", "30d"),
            t(lang, "全部", "All"),
        ]
    };
    let mut line = Line::default();
    for (option, label) in Period::OPTIONS.into_iter().zip(labels) {
        let act = Action::UsagePeriod(option);
        let style = if option == period {
            theme::picked_bar()
        } else if *hover == HoverTarget::OverlayAction(act) {
            theme::accent_bold()
        } else {
            theme::dim()
        };
        let x = rect.x + line.width() as u16;
        let span = Span::styled(format!(" {label} "), style);
        if x < rect.right() {
            hits.footer_actions.push((
                Rect::new(x, rect.y, (span.width() as u16).min(rect.right() - x), 1),
                act,
            ));
        }
        line.spans.push(span);
    }
    let hint = t(lang, "← → 切换范围", "← → Range");
    let available = rect.width.saturating_sub(line.width() as u16);
    frame.render_widget(line, rect);
    if available >= 16 {
        frame.render_widget(
            Line::styled(linebreak::clip(hint, available), theme::dim()).right_aligned(),
            Rect::new(rect.right() - available, rect.y, available, 1),
        );
    }
}
