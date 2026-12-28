//! 【用量统计】【终端正文】按可用列数排版指标、趋势和模型明细。

use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use sai_core::usage_stats::{Report, Totals, compact, grouped};
use unicode_width::UnicodeWidthStr;

use super::{Action, StatsState, chart};
use crate::i18n::{UiLang, is_en, t};
use crate::{linebreak, theme};

#[derive(Default)]
pub(super) struct Content {
    pub lines: Vec<Line<'static>>,
    pub reading: Option<usize>,
    pub table_start: usize,
    pub bars: Vec<(u16, usize, u16, usize, usize)>,
}

/// 【用量统计】【组织正文】按 stats、可用区域 area 和界面语言 lang 返回统计行及未滚动的柱图热区。
pub(super) fn build(stats: &StatsState, area: Rect, lang: UiLang) -> Content {
    let mut out = Content::default();
    let w = area.width;
    let lines = &mut out.lines;
    if area.height >= 21 {
        lines.push(Line::default());
    }
    if stats.loader.failed {
        lines.push(Line::styled(
            t(
                lang,
                "读取历史失败 · 按 R 重试",
                "History unavailable · R to retry",
            ),
            theme::error(),
        ));
    } else if stats.loader.loading() {
        lines.push(Line::styled(
            t(lang, "正在读取本机会话…", "Reading local sessions…"),
            theme::dim(),
        ));
    }
    let Some(snapshot) = &stats.loader.snapshot else {
        return out;
    };
    let report = snapshot.report(stats.period);
    let totals = report.totals;
    if snapshot.skipped > 0 {
        lines.push(Line::styled(
            format!(
                "{} {}",
                t(lang, "已跳过异常记录", "Skipped invalid records"),
                snapshot.skipped
            ),
            theme::warn(),
        ));
    }
    if totals.calls == 0 {
        lines.push(Line::default());
        lines.push(
            Line::styled(
                t(lang, "所选时段暂无用量", "No usage for this period"),
                theme::accent_bold(),
            )
            .centered(),
        );
        lines.push(
            Line::styled(
                t(
                    lang,
                    "仅汇总本机内置会话已记录的请求",
                    "Only recorded local built-in requests are included",
                ),
                theme::dim(),
            )
            .centered(),
        );
        return out;
    }
    // 1. 【用量统计】【指标总览】独立显示缓存和计价覆盖，推理已计入输出
    metrics(lines, totals, w, lang);
    lines.push(rule(w));
    // 2. 【用量统计】【时段读数】悬停优先于固定选择，不改变整个周期的明细
    let selected = if let Some(Action::Bucket(index)) = stats.hover {
        Some(index)
    } else {
        stats.selected
    };
    let height = usize::from(area.height.saturating_sub(16).clamp(3, 8));
    chart::append(&mut out, report, w, height, selected, lang);
    out.table_start = out.lines.len();
    for models in [true, false] {
        table(&mut out.lines, report, models, w, lang, stats.details);
    }
    out.lines.push(rule(w));
    out.lines.push(Line::styled(
        t(
            lang,
            "总量 = 输入（含缓存读写）+ 输出。",
            "Total = input (including cache reads and writes) + output.",
        ),
        theme::dim(),
    ));
    out.lines.push(Line::styled(
        t(
            lang,
            "推理计入输出，费用仅含已计价的调用。",
            "Reasoning is part of output. Cost covers priced calls only.",
        ),
        theme::dim(),
    ));
    out
}

/// 【用量统计】【分隔行】根据 w 返回与内容同宽的细线。
fn rule(w: u16) -> Line<'static> {
    Line::styled("─".repeat(w as usize), theme::faint())
}

/// 【用量统计】【左右对齐】返回在 w 内分别用 a、b 样式绘制的 left 与 right，超长左列按显示宽度截断。
fn pair(left: &str, right: &str, w: u16, a: Style, b: Style) -> Line<'static> {
    let right = linebreak::clip(right, w);
    let left = linebreak::clip(left, w.saturating_sub(right.width() as u16 + 1));
    let pad = (w as usize).saturating_sub(left.width() + right.width());
    Line::from(vec![
        Span::styled(left, a),
        Span::raw(" ".repeat(pad)),
        Span::styled(right, b),
    ])
}

/// 【用量统计】【中文计数】将 n 按 lang 格式化为紧凑的 Token 读数，小于一万时保留完整中文计数。
pub(super) fn tokens(n: u64, lang: UiLang) -> String {
    if is_en(lang) {
        return compact(n);
    }
    if n < 10_000 {
        return grouped(n);
    }
    let value = u128::from(n);
    let mut base = 10_000;
    for unit in ["万", "亿", "万亿", "京"] {
        let scale = match value / base {
            0..=99 => 100,
            100..=999 => 10,
            _ => 1,
        };
        let rounded = (value * scale + base / 2) / base;
        if rounded < 10_000 * scale {
            let number = rounded as f64 / scale as f64;
            return format!("{number}{unit}");
        }
        base *= 10_000;
    }
    grouped(n)
}

/// 【用量统计】【关键指标】将 totals 的四组指标按 w 和 lang 排入 lines，窄屏自动减少列数，无返回值。
fn metrics(lines: &mut Vec<Line<'static>>, totals: Totals, w: u16, lang: UiLang) {
    let count = |v| tokens(v, lang);
    let items = [
        (
            t(lang, "Token 总量", "Total tokens"),
            count(totals.tokens()),
            format!(
                "{} {}",
                t(lang, "输入", "Input"),
                count(totals.input_tokens())
            ),
            format!("{} {}", t(lang, "输出", "Output"), count(totals.output)),
        ),
        (
            t(lang, "调用次数", "Calls"),
            grouped(totals.calls),
            format!(
                "{} {}",
                t(lang, "每次", "Avg"),
                count(totals.tokens() / totals.calls)
            ),
            format!(
                "{} {}",
                t(lang, "推理", "Reasoning"),
                count(totals.reasoning)
            ),
        ),
        (
            t(lang, "缓存读取", "Cache read"),
            count(totals.read),
            format!("{} {}", t(lang, "命中率", "Hit"), totals.hit_rate()),
            format!("{} {}", t(lang, "写入", "Write"), count(totals.write)),
        ),
        (
            t(lang, "估算费用", "Est. cost"),
            totals.cost(),
            format!("{} {}", t(lang, "已计价", "Priced"), grouped(totals.priced)),
            format!(
                "{} {}",
                t(lang, "未计价", "Unpriced"),
                grouped(totals.calls - totals.priced)
            ),
        ),
    ];
    let columns = match w {
        75.. => 4,
        37.. => 2,
        _ => 1,
    };
    let cell = (usize::from(w) + 3) / columns - 3;
    for chunk in items.chunks(columns) {
        for row in 0..4 {
            let mut line = Line::default();
            for (index, (label, value, a, b)) in chunk.iter().enumerate() {
                if index > 0 {
                    line.spans.push(Span::styled(" │ ", theme::faint()));
                }
                let (s, style) = match row {
                    0 => (*label, theme::text()),
                    1 => (value.as_str(), theme::accent_bold()),
                    2 => (a.as_str(), theme::dim()),
                    _ => (b.as_str(), theme::dim()),
                };
                let clipped = linebreak::clip(s, cell as u16);
                let pad = cell.saturating_sub(clipped.width());
                line.spans.push(Span::styled(clipped, style));
                line.spans.push(Span::raw(" ".repeat(pad)));
            }
            lines.push(line);
        }
    }
}

/// 【用量统计】【数字对齐】将 text 按终端显示列数在 width 内右对齐，返回补齐后的文本。
fn right(text: &str, width: usize) -> String {
    format!("{}{}", " ".repeat(width.saturating_sub(text.width())), text)
}

/// 【用量统计】【分组明细】按 models 选择报表 report 的分组，按 w 和 lang 将数据写入 lines，details 控制完整计数，无返回值。
fn table(
    lines: &mut Vec<Line<'static>>,
    report: &Report,
    models: bool,
    w: u16,
    lang: UiLang,
    details: bool,
) {
    let (groups, title) = if models {
        (&report.models, t(lang, "模型 / 供应商", "Model / Provider"))
    } else {
        (&report.providers, t(lang, "供应商", "Provider"))
    };
    let wide = w >= 64;
    let calls = t(lang, "调用", "Calls");
    let columns = |calls: &str, tokens: &str, share: &str, cost: &str| {
        if wide {
            format!(
                "{}  {}  {}  {}",
                right(calls, 8),
                right(tokens, 11),
                right(share, 6),
                right(cost, 10)
            )
        } else {
            format!("{}  {}", right(calls, 5), right(tokens, 9))
        }
    };
    lines.push(rule(w));
    let headings = columns(
        calls,
        "Token",
        t(lang, "占比", "Share"),
        t(lang, "估算", "Est."),
    );
    if w < 34 {
        lines.push(Line::styled(title, theme::md_bold()));
    } else {
        lines.push(pair(title, &headings, w, theme::md_bold(), theme::dim()));
    }
    let total = report.totals.tokens();
    for group in groups {
        let v = group.totals;
        let name = if models {
            format!("{} / {}", group.model, group.provider)
        } else {
            group.provider.clone()
        };
        let share = if total == 0 {
            "—".to_owned()
        } else {
            format!("{:.1}%", 100.0 * v.tokens() as f64 / total as f64)
        };
        let data = columns(
            &if v.calls < 100_000 {
                grouped(v.calls)
            } else {
                compact(v.calls)
            },
            &tokens(v.tokens(), lang),
            &share,
            &v.cost(),
        );
        if w < 34 {
            lines.push(Line::styled(linebreak::clip(&name, w), theme::text()));
            lines.push(pair(
                &format!("{} {calls}", compact(v.calls)),
                &format!("{} Token", tokens(v.tokens(), lang)),
                w,
                theme::text(),
                theme::text(),
            ));
        } else {
            lines.push(pair(&name, &data, w, theme::text(), theme::text()));
        }
        if !wide {
            lines.push(pair(
                &format!("{} {share}", t(lang, "占比", "Share")),
                &v.cost(),
                w,
                theme::dim(),
                theme::dim(),
            ));
        }
        if details {
            let values = [
                ("Token", v.tokens()),
                (t(lang, "新输入", "New input"), v.input),
                (t(lang, "输出", "Out"), v.output),
                (t(lang, "推理", "Reasoning"), v.reasoning),
                (t(lang, "缓存读取", "Read"), v.read),
                (t(lang, "缓存写入", "Write"), v.write),
                (calls, v.calls),
                (t(lang, "已计价", "Priced"), v.priced),
            ];
            let mut row = String::new();
            for (label, value) in values {
                let field = format!("{label} {}", grouped(value));
                if !row.is_empty() && row.width() + field.width() + 3 > usize::from(w) {
                    lines.push(Line::styled(std::mem::take(&mut row), theme::dim()));
                }
                if !row.is_empty() {
                    row.push_str("   ");
                }
                row.push_str(&field);
            }
            lines.push(Line::styled(row, theme::dim()));
        }
    }
}
