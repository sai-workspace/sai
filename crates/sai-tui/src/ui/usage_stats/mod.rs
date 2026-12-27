//! 【用量统计】【独立页面】页头保留时间范围和返回操作，图表和明细共享正文滚动区域。

mod chart;
mod rows;
#[cfg(test)]
mod tests;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use sai_core::usage_stats::Period;
use unicode_width::UnicodeWidthStr;

use super::pulse_line::draw_scrollbar;
use crate::app::usage_stats::{Action, StatsState};
use crate::i18n::{UiLang, t};
use crate::{linebreak, theme};

/// 【用量统计】【绘制页面】按 lang 将 stats 绘制到整个 frame，并更新滚动范围和可见控件，无返回值。
pub(crate) fn draw(frame: &mut Frame, stats: &mut StatsState, lang: UiLang) {
    let area = frame.area();
    let p = theme::palette();
    frame.render_widget(
        Block::default().style(Style::new().bg(p.background).fg(p.text)),
        area,
    );
    stats.hits.clear();
    if area.is_empty() {
        return;
    }
    // 1. 【用量统计】【页面布局】优先保留返回入口，极矮窗口为正文保留至少一行
    let margin = if area.width >= 66 {
        2
    } else {
        1.min(area.width / 3)
    };
    let width = area.width - 2 * margin;
    let top = Rect::new(area.x + margin, area.y, width, 1);
    header(frame, top, lang, stats);
    if area.height == 1 {
        return;
    }
    let mut y = top.bottom();
    if area.height >= 3 {
        selector(frame, Rect { y, ..top }, lang, stats);
        y += 1;
    }
    let mut bottom = area.bottom();
    if area.height >= 12 {
        bottom -= 1;
        let keys = if width >= 62 {
            t(
                lang,
                "1–4 范围    [ ] 选择时段    ↑↓ 滚动    PgUp/PgDn 翻页",
                "1–4 Range    [ ] Select bar    ↑↓ Scroll    PgUp/PgDn Page",
            )
        } else {
            t(
                lang,
                "[ ] 时段   ↑↓ 滚动   D 明细",
                "[ ] Bar   ↑↓ Scroll   D Details",
            )
        };
        frame.render_widget(
            Line::styled(linebreak::clip(keys, width), theme::dim()),
            Rect { y: bottom, ..top },
        );
    }
    let body = Rect::new(top.x, y, width, bottom - y);
    let content = rows::build(stats, body, lang);
    let count = content.lines.len();
    stats.visible = usize::from(body.height);
    stats.max_scroll = count.saturating_sub(stats.visible);
    // 2. 【用量统计】【定位读数】按需露出明细或已选时段，悬停不移动正文
    if std::mem::take(&mut stats.reveal_details) && stats.scroll < content.table_start {
        stats.scroll = content.table_start;
    }
    if std::mem::take(&mut stats.reveal_chart)
        && let Some(row) = content.reading
    {
        let min = (row + 1).saturating_sub(stats.visible);
        let top = content.bars.first().map_or(row, |bar| bar.1);
        stats.scroll = stats.scroll.clamp(min, top.max(min));
    }
    stats.scroll = stats.scroll.min(stats.max_scroll);
    for (x, y, width, height, index) in content.bars {
        let first = y.max(stats.scroll);
        let end = (y + height).min(stats.scroll + stats.visible);
        if first < end {
            let rect = Rect::new(
                body.x + x,
                body.y + (first - stats.scroll) as u16,
                width,
                (end - first) as u16,
            );
            stats.hits.push((rect, Action::Bucket(index)));
        }
    }
    let slice: Vec<_> = content
        .lines
        .into_iter()
        .skip(stats.scroll)
        .take(stats.visible)
        .collect();
    frame.render_widget(Paragraph::new(slice), body);
    if stats.max_scroll > 0 && margin > 0 {
        let rail = Rect::new(area.right() - 1, body.y, 1, body.height);
        draw_scrollbar(frame, rail, count, stats.visible, stats.scroll);
    }
}

/// 【用量统计】【操作按钮】在 frame 的 rect 左侧绘制 label，向 stats 注册 action，active 指示选中态，返回实际宽度。
fn button(
    frame: &mut Frame,
    mut rect: Rect,
    label: &str,
    action: Action,
    active: bool,
    stats: &mut StatsState,
) -> u16 {
    let style = if active {
        theme::picked_bar()
    } else if stats.hover == Some(action) {
        theme::accent_bold()
    } else {
        theme::dim()
    };
    rect.width = rect.width.min(label.width() as u16);
    if rect.width > 0 {
        frame.render_widget(Span::styled(label, style), rect);
        stats.hits.push((rect, action));
    }
    rect.width
}

/// 【用量统计】【固定页头】按 lang 在 frame 的 rect 内从右到左排列常用操作，命中区域写入 stats，无返回值。
fn header(frame: &mut Frame, mut rect: Rect, lang: UiLang, stats: &mut StatsState) {
    let short = t(lang, "用量统计", "Usage statistics");
    let long = t(
        lang,
        "用量统计  ·  本机内置会话",
        "Usage statistics  ·  Local built-in sessions",
    );
    let full = rect.width >= 58;
    let detail = if stats.details {
        t(lang, "D 收起", "D Hide")
    } else {
        t(lang, "D 明细", "D Details")
    };
    for (action, label, key) in [
        (Action::Back, t(lang, "Esc 返回", "Esc Back"), "Esc"),
        (Action::Refresh, t(lang, "R 刷新", "R Refresh"), "R"),
        (Action::Quota, t(lang, "S 额度", "S Quota"), "S"),
        (Action::Details, detail, "D"),
    ] {
        let name = if full || (action == Action::Back && rect.width >= 30) {
            label
        } else {
            key
        };
        let w = name.width() as u16;
        if rect.width < w + short.width() as u16 + 2 {
            break;
        }
        button(
            frame,
            Rect::new(rect.right() - w, rect.y, w, 1),
            name,
            action,
            action == Action::Details && stats.details,
            stats,
        );
        rect.width = rect.width.saturating_sub(w + 2);
    }
    let title = if long.width() <= usize::from(rect.width) {
        long
    } else {
        short
    };
    frame.render_widget(
        Span::styled(linebreak::clip(title, rect.width), theme::accent_bold()),
        rect,
    );
}

/// 【用量统计】【时间选择】按页面状态 stats 和语言 lang 在 frame 的 rect 绘制范围按钮，无返回值。
fn selector(frame: &mut Frame, mut rect: Rect, lang: UiLang, stats: &mut StatsState) {
    let labels = if rect.width < 25 {
        [t(lang, "今", "1d"), "7d", "30d", t(lang, "全部", "All")]
    } else {
        [
            t(lang, "今天", "Today"),
            t(lang, "7 天", "7d"),
            t(lang, "30 天", "30d"),
            t(lang, "全部", "All"),
        ]
    };
    for (option, label) in Period::OPTIONS.into_iter().zip(labels) {
        let w = button(
            frame,
            rect,
            &format!(" {label} "),
            Action::Period(option),
            option == stats.period,
            stats,
        );
        rect.x += w;
        rect.width -= w;
    }
    if rect.width >= 16 {
        let hint = t(lang, "← → 切换范围", "← → Range");
        frame.render_widget(Line::styled(hint, theme::dim()).right_aligned(), rect);
    }
}
