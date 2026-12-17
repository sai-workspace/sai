//! 【终端】【消息速览】把正文实际行号映射为右侧轮次刻度，只在悬停时生成摘要。

use super::{HoverTarget, ViewState, zorder::OverlayMask};
use crate::i18n::{UiLang, t};
use crate::transcript::{Entry, EntryKind};
use crate::{linebreak, theme};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use std::collections::HashMap;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug)]
pub(crate) struct Tick {
    pub row: u16,
    pub entry: u64,
    start: usize,
    end: usize,
    active: bool,
}

#[derive(Default, Clone, Debug)]
pub(crate) struct Hits {
    pub area: Rect,
    pub ticks: Vec<Tick>,
    pub first: usize,
    pub total: usize,
    pub popup: Option<Rect>,
    hovered: Option<usize>,
}

/// 【终端】【刻度布局】按正文 body、滚动位置 scroll 和消息锚点 starts 生成本帧热区，遵循浮层掩码 mask。
pub(super) fn layout(
    view: &ViewState<'_>,
    main: Rect,
    body: Rect,
    scroll: usize,
    starts: &HashMap<u64, usize>,
    mask: OverlayMask,
) -> Hits {
    if !view.show_message_overview
        || main.right().saturating_sub(body.right()) < 4
        || body.width < 24
        || body.height < 5
        || mask.has_blocking_modal
    {
        return Hits::default();
    }
    // 1. 复用排版后的实际起点，折叠和窗口缩放后无需估算消息高度
    let entries = &view.transcript.entries;
    let turns: Vec<_> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            if !matches!(entry.kind, EntryKind::User { .. }) {
                return None;
            }
            Some((index, *starts.get(&entry.id)?))
        })
        .collect();
    let total = turns.len();
    if total == 0 {
        return Hits::default();
    }
    let height = usize::from(body.height);
    let probe = scroll + (height / 4).min(2);
    let active = if view.auto_follow {
        total - 1
    } else {
        turns
            .partition_point(|(_, top)| *top <= probe)
            .saturating_sub(1)
    };
    // 2. 长会话默认跟随阅读位置，指针停留期间固定窗口以便滚轮逐轮查阅
    let count = total.min(height);
    let mut first = active.saturating_sub(count / 2).min(total - count);
    let hover_row = match *view.hover {
        HoverTarget::Overview { row, first: saved } if mask.allow_body_hover => {
            first = saved.min(total - count);
            Some(row)
        }
        _ => None,
    };
    let gap = if count * 2 - 1 <= height { 2 } else { 1 };
    let top = body.y + ((height - 1 - (count - 1) * gap) / 2) as u16;
    let area = Rect::new(body.right() + 1, top, 3, ((count - 1) * gap + 1) as u16);
    let mut ticks = Vec::with_capacity(count);
    for index in first..first + count {
        let start = turns[index].0;
        ticks.push(Tick {
            row: top + ((index - first) * gap) as u16,
            entry: entries[start].id,
            start,
            end: turns.get(index + 1).map_or(entries.len(), |turn| turn.0),
            active: index == active,
        });
    }
    // 3. 摘要卡只覆盖正文，保留滚动条和底部输入区
    let hovered = ticks.iter().position(|tick| Some(tick.row) == hover_row);
    let popup = hovered.map(|index| {
        let width = body.width.saturating_sub(2).min(50);
        let h = body.height.min(6);
        let y = ticks[index]
            .row
            .saturating_sub(h / 2)
            .clamp(body.y, body.bottom() - h);
        Rect::new(body.right() - 2 - width, y, width, h)
    });
    Hits {
        area,
        ticks,
        first,
        total,
        popup,
        hovered,
    }
}

impl Hits {
    /// 【终端】【绘制刻度】将当前轮次和悬停轮次绘制到 frame，按 view 的语言显示摘要。
    pub(super) fn draw(&self, frame: &mut Frame, view: &ViewState<'_>) {
        for (index, tick) in self.ticks.iter().enumerate() {
            let (label, style) = if tick.active {
                ("━━━", theme::accent_bold())
            } else if self.hovered == Some(index) {
                (" ━━", theme::picked())
            } else if self.first + index + 1 == self.total && view.busy {
                (" · ", theme::accent())
            } else {
                (" ─ ", theme::dim())
            };
            frame.render_widget(
                Span::styled(label, style),
                Rect::new(self.area.x, tick.row, self.area.width, 1),
            );
        }
        if let (Some(index), Some(area)) = (self.hovered, self.popup) {
            let tick = &self.ticks[index];
            let entries = &view.transcript.entries[tick.start..tick.end];
            let number = self.first + index + 1;
            let running = number == self.total && view.busy;
            draw_preview(
                frame,
                area,
                entries,
                (number, self.total),
                running,
                view.tool_labels,
                view.transcript,
            );
        }
    }
}

/// 【终端】【提取摘要】清理 text 的换行和常见格式标记，限制单帧处理量。
fn summary(text: &str) -> String {
    let prefix: String = text.chars().take(512).collect();
    let plain = prefix
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.starts_with("```") && !line.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
        })
        .map(|line| {
            if line.starts_with('|') {
                line.trim_matches('|')
                    .split('|')
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join(" · ")
            } else {
                line.trim_start_matches(['#', ' ', '>']).to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    crate::sanitize::sanitize_inline(&plain)
        .replace('`', "")
        .replace("**", "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// 【终端】【速览卡片】在 frame 的 area 内显示 entries 的提问与回复，按 position、running 和 lang 标注轮次与进度。
fn draw_preview(
    frame: &mut Frame,
    area: Rect,
    entries: &[Entry],
    position: (usize, usize),
    running: bool,
    lang: UiLang,
    transcript: &crate::transcript::Transcript,
) {
    let (number, total) = position;
    let title = summary(&entries[0].text);
    let title = if title.is_empty() {
        t(lang, "图片消息", "Image message")
    } else {
        &title
    };
    let reply = entries
        .iter()
        .rev()
        .find(|e| matches!(e.kind, EntryKind::Assistant { .. }) && !e.text.trim().is_empty());
    let error = entries
        .iter()
        .rev()
        .find(|e| matches!(e.kind, EntryKind::Notice { is_error: true }));
    let (status, color) = if running {
        (t(lang, "进行中", "Running"), theme::accent())
    } else if error.is_some() && reply.is_none() {
        (t(lang, "出错", "Error"), theme::error())
    } else {
        (t(lang, "消息速览", "Overview"), theme::dim())
    };
    let body = if let Some(entry) = reply.or(error) {
        summary(&entry.text)
    } else if let Some(tool) = entries.iter().rev().find_map(|e| match &e.kind {
        EntryKind::Tool { title, name, .. } => Some(if title.is_empty() { name } else { title }),
        _ => None,
    }) {
        summary(tool)
    } else if running {
        t(lang, "等待回复", "Waiting for reply").into()
    } else {
        t(lang, "暂无回复", "No reply").into()
    };
    let metrics = reply.and_then(|entry| transcript.turn_metrics.get(&entry.id));
    let width = area.width.saturating_sub(4);
    let mut lines = vec![Line::styled(
        linebreak::clip(title, width),
        theme::accent_bold(),
    )];
    let mut metric_lines = 0usize;
    if let Some(metrics) = metrics {
        let mut overview = Vec::new();
        if let Some(time) = chrono::DateTime::from_timestamp_millis(metrics.finished_at_ms) {
            overview.push(time.with_timezone(&chrono::Local).format("%H:%M").to_string());
        }
        if metrics.elapsed_ms > 0 {
            overview.push(crate::transcript::format_duration(
                std::time::Duration::from_millis(metrics.elapsed_ms),
            ));
        }
        if !metrics.model_label.is_empty() {
            overview.push(metrics.model_label.clone());
        }
        if !overview.is_empty() {
            lines.push(Line::styled(
                linebreak::clip(&overview.join(" · "), width),
                theme::dim(),
            ));
            metric_lines += 1;
        }
        let mut generation = Vec::new();
        if let Some(ttft) = metrics.ttft_ms {
            generation.push(format!(
                "TTFT {}",
                crate::transcript::format_duration(std::time::Duration::from_millis(ttft))
            ));
        }
        if let Some(speed) = metrics.tokens_per_second {
            generation.push(format!("{speed:.1} tok/s"));
        }
        if !generation.is_empty() {
            lines.push(Line::styled(
                linebreak::clip(&generation.join(" · "), width),
                theme::dim(),
            ));
            metric_lines += 1;
        }
        if metrics.context_tokens > 0 {
            let cache = metrics
                .cache_hit_percent
                .map(|percent| format!(" C{percent}%"))
                .unwrap_or_default();
            lines.push(Line::styled(
                linebreak::clip(
                    &format!(
                        "ctx {}{cache}",
                        crate::transcript::format_short(metrics.context_tokens)
                    ),
                    width,
                ),
                theme::dim(),
            ));
            metric_lines += 1;
        }
    }
    let cells: Vec<_> = body.graphemes(true).collect();
    let ranges = linebreak::lines(&cells, usize::from(width));
    let limit = usize::from(area.height.saturating_sub(2 + metric_lines as u16));
    for (i, range) in ranges.iter().take(limit).enumerate() {
        let line = if i + 1 == limit && ranges.len() > limit {
            linebreak::clip(&cells[range.start..].concat(), width)
        } else {
            cells[range.clone()].concat()
        };
        lines.push(Line::styled(line, theme::text()));
    }
    let border = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::faint())
        .style(Style::new().bg(theme::palette().surface))
        .title(Span::styled(
            format!(" {number}/{total} · {status} "),
            color,
        ));
    frame.render_widget(Clear, area);
    frame.render_widget(border, area);
    frame.render_widget(
        Paragraph::new(lines),
        Rect::new(area.x + 2, area.y + 1, width, area.height - 2),
    );
}
