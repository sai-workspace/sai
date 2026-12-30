//! 【TUI】【上下文趋势】以盲文点阵绘制请求级上下文占用曲线，并在底部提供请求悬停详情。

use crate::app::context_inspector::{Action, Inspector};
use crate::i18n::{UiLang, is_en, t};
use crate::theme;
use crate::ui::format::format_compact_tokens as tokens;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// 趋势面板高度（标题 1 行、曲线 3 行、详情 1 行）。
pub(super) const HEIGHT: u16 = 5;
/// 曲线主体占用高度。
const CHART_H: u16 = 3;

/// 【TUI】【趋势显示条件】接收当前检查页和可用区域，返回是否展示趋势面板。
pub(super) fn should_show(v: &Inspector, area: Rect) -> bool {
    area.width >= 44 && area.height >= 20 && v.report.history.len() >= 2
}

/// 【TUI】【盲文点位】按点阵坐标返回盲文字符对应的点掩码。
fn dot_bit(x: usize, y: usize) -> u8 {
    match (x, y) {
        (0, 0) => 0x01,
        (0, 1) => 0x02,
        (0, 2) => 0x04,
        (0, 3) => 0x40,
        (1, 0) => 0x08,
        (1, 1) => 0x10,
        (1, 2) => 0x20,
        (1, 3) => 0x80,
        _ => 0,
    }
}

/// 【TUI】【打点】在盲文缓冲中设置点阵坐标 (x, y) 的亮点。
fn set_dot(buf: &mut [Vec<u8>], cols: usize, rows: usize, x: usize, y: usize) {
    let col = x / 2;
    let row = y / 4;
    if col >= cols || row >= rows {
        return;
    }
    buf[row][col] |= dot_bit(x % 2, y % 4);
}

/// 【TUI】【连线】在盲文缓冲中按 Bresenham 算法连接两个点阵坐标。
fn draw_line(buf: &mut [Vec<u8>], cols: usize, rows: usize, from: (i32, i32), to: (i32, i32)) {
    let (mut x0, mut y0) = from;
    let (x1, y1) = to;
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        if x0 >= 0 && y0 >= 0 {
            set_dot(buf, cols, rows, x0 as usize, y0 as usize);
        }
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

/// 【TUI】【工具提示】按请求点下标和语言生成悬停/摘要详情文本。
fn point_label(lang: UiLang, index: usize, used: u64, window: u64) -> String {
    let n = index + 1;
    if is_en(lang) {
        if window > 0 {
            let pct = ((used as f64 / window as f64) * 100.0).round() as u64;
            format!(
                "Request {n}: {} / {} ({pct}%)",
                tokens(used),
                tokens(window)
            )
        } else {
            format!("Request {n}: {} tokens", tokens(used))
        }
    } else if window > 0 {
        let pct = ((used as f64 / window as f64) * 100.0).round() as u64;
        format!(
            "第 {n} 个请求：{} / {}（{pct}%）",
            tokens(used),
            tokens(window)
        )
    } else {
        format!("第 {n} 个请求：{} token", tokens(used))
    }
}

/// 【TUI】【绘制趋势】接收当前检查页与面板区域，绘制上下文变化曲线并登记悬停点位。
///
/// 参数:
/// - `frame`: 终端帧
/// - `area`: 趋势面板矩形
/// - `v`: 上下文检查页状态
///
/// 返回:
/// - 无返回值
pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, v: &mut Inspector) {
    let lang = v.lang;
    let points = &v.report.history;
    if points.len() < 2 || area.width < 8 || area.height < 5 {
        return;
    }
    let title_row = super::row(area, 0, 1);
    let title = t(lang, "上下文变化", "Context trend");
    let count = if is_en(lang) {
        format!("{} requests", points.len())
    } else {
        format!("{} 个请求", points.len())
    };
    super::text(frame, title_row, title, theme::side_title());
    let count_w = count.as_str().width() as u16;
    if title_row.width > count_w + title.width() as u16 + 3 {
        super::text(
            frame,
            Rect::new(title_row.right() - count_w, title_row.y, count_w, 1),
            &count,
            theme::dim(),
        );
    }

    // 1. 计算曲线缩放：与 Magpie 一致，接近窗口时把窗口线纳入纵轴顶部
    let peak = points
        .iter()
        .map(|p| p.used_tokens)
        .max()
        .unwrap_or(1)
        .max(1);
    let window = points
        .iter()
        .rev()
        .map(|p| p.window_tokens)
        .find(|&w| w > 0)
        .unwrap_or(v.report.capacity);
    let top = if window > 0 && peak * 5 > window * 3 {
        peak.max(window)
    } else {
        (peak as f64 * 1.2).ceil() as u64
    }
    .max(1);
    let chart = Rect::new(
        area.x + 1,
        area.y + 1,
        area.width.saturating_sub(2),
        CHART_H,
    );
    let cols = chart.width as usize;
    let rows = chart.height as usize;
    if cols == 0 || rows == 0 {
        return;
    }
    let dot_w = cols * 2;
    let dot_h = rows * 4;
    let y_for = |used: u64| -> usize {
        let ratio = (used as f64 / top as f64).clamp(0.0, 1.0);
        (((1.0 - ratio) * (dot_h.saturating_sub(1)) as f64).round() as usize)
            .min(dot_h.saturating_sub(1))
    };
    let x_for = |index: usize| -> usize {
        if points.len() <= 1 {
            dot_w / 2
        } else {
            (index * (dot_w.saturating_sub(1)) / (points.len() - 1)).min(dot_w.saturating_sub(1))
        }
    };

    // 2. 初始化盲文缓冲，先画窗口参考虚线，再画请求折线
    let mut buf = vec![vec![0u8; cols]; rows];
    if window > 0 && window <= top {
        let y = y_for(window);
        for x in (0..dot_w).step_by(3) {
            set_dot(&mut buf, cols, rows, x, y);
        }
    }
    let mut previous: Option<(i32, i32)> = None;
    for (i, point) in points.iter().enumerate() {
        let cur = (x_for(i) as i32, y_for(point.used_tokens) as i32);
        if let Some(prev) = previous {
            draw_line(&mut buf, cols, rows, prev, cur);
        } else {
            set_dot(&mut buf, cols, rows, cur.0 as usize, cur.1 as usize);
        }
        previous = Some(cur);
    }

    // 3. 渲染盲文曲线
    for (row, cells) in buf.iter().enumerate().take(rows) {
        let mut spans = Vec::with_capacity(cols);
        for cell in cells {
            if *cell == 0 {
                spans.push(Span::raw(" "));
            } else {
                let ch = char::from_u32(0x2800 + u32::from(*cell)).unwrap_or(' ');
                spans.push(Span::styled(ch.to_string(), theme::accent()));
            }
        }
        super::rich(
            frame,
            Rect::new(chart.x, chart.y + row as u16, chart.width, 1),
            Line::from(spans),
        );
    }

    // 4. 悬停点高亮与底部详情行
    let hovered = match v.hover {
        Some(Action::TrendPoint(index)) if index < points.len() => Some(index),
        _ => None,
    };
    if let Some(index) = hovered {
        let col = (x_for(index) / 2).min(cols.saturating_sub(1)) as u16;
        let row = (y_for(points[index].used_tokens) / 4).min(rows.saturating_sub(1)) as u16;
        super::text(
            frame,
            Rect::new(chart.x + col, chart.y + row, 1, 1),
            "●",
            theme::accent_bold(),
        );
    }
    let active = hovered.unwrap_or(points.len() - 1);
    let point = points[active];
    let detail = if hovered.is_some() {
        point_label(lang, active, point.used_tokens, point.window_tokens)
    } else if is_en(lang) {
        format!(
            "Latest · {}",
            point_label(lang, active, point.used_tokens, point.window_tokens)
        )
    } else {
        format!(
            "最近 · {}",
            point_label(lang, active, point.used_tokens, point.window_tokens)
        )
    };
    super::text(
        frame,
        super::row(area, 4, 1),
        &detail,
        if hovered.is_some() {
            theme::accent()
        } else {
            theme::dim()
        },
    );
    // 登记的图表列命中区用于把鼠标列映射到最近请求点
    for col in 0..cols {
        let index = if points.len() <= 1 {
            0
        } else {
            ((col as f64 / (cols.saturating_sub(1).max(1)) as f64) * (points.len() - 1) as f64)
                .round() as usize
        };
        v.layout.targets.push((
            Rect::new(chart.x + col as u16, chart.y, 1, chart.height),
            Action::TrendPoint(index.min(points.len() - 1)),
        ));
    }
}
