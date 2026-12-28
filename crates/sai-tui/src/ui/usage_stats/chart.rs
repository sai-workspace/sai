//! 【用量统计】【终端柱图】用八分之一字符高度绘制输入与输出堆叠，保留空时段。

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use sai_core::usage_stats::{Report, grouped};
use unicode_width::UnicodeWidthStr;

use super::rows::{Content, tokens};
use crate::i18n::{UiLang, t};
use crate::{linebreak, theme};

/// 【用量统计】【绘制趋势】将 report 的堆叠柱和时段标签写入 out，以 width 和 height 限定图幅，selected 指定详情，lang 决定语言，无返回值。
pub(super) fn append(
    out: &mut Content,
    report: &Report,
    width: u16,
    height: usize,
    selected: Option<usize>,
    lang: UiLang,
) {
    let series = &report.series;
    let peak = series.iter().map(|b| b.totals.tokens()).max().unwrap_or(0);
    let p = theme::palette();
    let input_color = match (p.background, p.accent) {
        (Color::Rgb(r, g, b), Color::Rgb(x, y, z)) => {
            Color::Rgb(r.midpoint(x), g.midpoint(y), b.midpoint(z))
        }
        _ => p.dim,
    };
    let mut title = Line::from(vec![
        Span::styled("■ ", Style::new().fg(input_color)),
        Span::styled(
            t(lang, "输入（含缓存）  ", "Input incl. cache  "),
            theme::dim(),
        ),
        Span::styled("■ ", theme::accent()),
        Span::styled(t(lang, "输出", "Output"), theme::dim()),
    ]);
    let top = format!("{} {}", t(lang, "峰值", "Peak"), tokens(peak, lang));
    if width as usize > title.width() + top.width() {
        title.spans.push(Span::raw(
            " ".repeat(width as usize - title.width() - top.width()),
        ));
        title.spans.push(Span::styled(top, theme::dim()));
    }
    out.lines.push(title);
    if (width as usize) < series.len() || peak == 0 {
        if let Some(bucket) = selected.and_then(|i| series.get(i)) {
            out.reading = Some(out.lines.len());
            out.lines.push(Line::styled(
                format!(
                    "{}  {} Token",
                    bucket.range,
                    tokens(bucket.totals.tokens(), lang)
                ),
                theme::accent_bold(),
            ));
        }
        return;
    }
    // 1. 在相邻的整数列边界之间布置柱体，窄屏不留间隔
    let first = out.lines.len();
    let slot = |i: usize| i * width as usize / series.len();
    let gap = usize::from(width as usize >= 2 * series.len());
    let mut lines = vec![Line::default(); height];
    for (i, b) in series.iter().enumerate() {
        let w = slot(i + 1) - slot(i) - gap;
        out.bars
            .push((slot(i) as u16, first, (w + gap) as u16, height, i));
        let scale = height as f64 * 8.0 / peak as f64;
        let all = ((b.totals.tokens() as f64 * scale).round() as usize)
            .max(usize::from(b.totals.tokens() > 0));
        // 【用量统计】【柱高分配】无输出时，最小可见高度也应全部绘制为输入
        let input = if b.totals.output == 0 {
            all
        } else {
            ((b.totals.input_tokens() as f64 * scale).round() as usize).min(all.saturating_sub(1))
        };
        for (y, line) in lines.iter_mut().enumerate() {
            let base = (height - y - 1) * 8;
            let total = all.saturating_sub(base).min(8);
            let bottom = input.saturating_sub(base).min(8);
            let (level, color, bg) = if total == 8 && (1..8).contains(&bottom) {
                (bottom, input_color, p.accent)
            } else {
                (
                    total,
                    if total > bottom {
                        p.accent
                    } else {
                        input_color
                    },
                    if selected == Some(i) {
                        p.row_focus_bg
                    } else {
                        p.background
                    },
                )
            };
            let glyph = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"][level];
            line.spans
                .push(Span::styled(glyph.repeat(w), Style::new().fg(color).bg(bg)));
            if gap > 0 {
                line.spans.push(Span::raw(" "));
            }
        }
    }
    out.lines.extend(lines);
    // 2. 【用量统计】【时段详情】窄屏按当前单位显示，宽屏保留完整数值
    if let Some(bucket) = selected.and_then(|i| series.get(i)) {
        let count = |n| {
            if width >= 68 {
                grouped(n)
            } else {
                tokens(n, lang)
            }
        };
        let detail = format!(
            "{} {}  {} {}",
            t(lang, "输入", "In"),
            count(bucket.totals.input_tokens()),
            t(lang, "输出", "Out"),
            count(bucket.totals.output)
        );
        let mut reading = format!("{}  {detail}", bucket.range);
        if reading.width() > usize::from(width) {
            out.lines
                .push(Line::styled(bucket.range.clone(), theme::accent_bold()));
            reading = detail;
        }
        out.reading = Some(out.lines.len());
        out.lines.push(Line::styled(
            linebreak::clip(&reading, width),
            theme::accent_bold(),
        ));
        return;
    }
    let mut axis = String::new();
    let n = series.len().min(usize::from(width / 13).clamp(2, 6));
    for tick in 0..n {
        let index = tick * (series.len() - 1) / (n - 1).max(1);
        let label = &series[index].label;
        let pos = slot(index).min((width as usize).saturating_sub(label.len()));
        axis.push_str(&" ".repeat(pos.saturating_sub(axis.len())));
        axis.push_str(label);
    }
    out.lines.push(Line::styled(axis, theme::dim()));
}
