//! 【用量统计】【终端正文】按可用列数排版指标、供应商卡片和模型明细。

use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use sai_core::usage_stats::{Group, Totals, compact, grouped};
use unicode_width::UnicodeWidthStr;

use super::{Action, HoverTarget, StatsState, chart};
use crate::i18n::{UiLang, t};
use crate::{linebreak, theme};

#[derive(Default)]
pub(super) struct Content {
    pub lines: Vec<Line<'static>>,
    pub bars: Vec<(u16, usize, u16, usize, usize)>,
}

/// 【用量统计】【组织正文】按 stats、可用区域 area、悬停 hover 和界面语言 lang 返回统计行及未滚动的柱图热区。
pub(super) fn build(stats: &StatsState, area: Rect, hover: &HoverTarget, lang: UiLang) -> Content {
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
    // 1. 标记估算金额覆盖范围，不将缺少价格的请求显示为免费
    let unknown = totals.calls - totals.priced;
    let price = if unknown == totals.calls {
        t(lang, "暂无计价记录", "No recorded price").into()
    } else {
        format!("{} {}", t(lang, "估算费用", "Est. cost"), totals.cost())
    };
    let note = if unknown > 0 && totals.priced > 0 {
        format!("{} {}", unknown, t(lang, "次未计价", "unpriced"))
    } else {
        format!(
            "{} {}",
            report.providers.len(),
            t(lang, "家供应商", "providers")
        )
    };
    lines.push(pair(&note, &price, w, theme::dim(), theme::md_bold()));
    let wide = w >= 72;
    let cards = wide && report.providers.len() <= 3 && area.height >= 18;
    if cards {
        provider_cards(lines, &report.providers, w);
    }
    lines.push(rule(w));
    metrics(lines, totals, w, lang);
    lines.push(rule(w));
    // 2. 按终端高度压缩图表，详情行保留完整计数
    let selected = if let HoverTarget::OverlayAction(Action::UsageBucket(index)) = hover {
        Some(*index)
    } else {
        stats.selected
    };
    let height = usize::from(
        area.height
            .saturating_sub(if cards { 16 } else { 14 })
            .clamp(3, 7),
    );
    chart::append(&mut out, report, w, height, selected, lang);
    if !cards {
        table(&mut out.lines, &report.providers, false, w, lang);
    }
    table(&mut out.lines, &report.models, true, w, lang);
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

/// 【用量统计】【供应商卡片】将 providers 的名称、用量和估算金额按 w 等分写入 lines，无返回值。
fn provider_cards(lines: &mut Vec<Line<'static>>, providers: &[Group], w: u16) {
    let width = (w + 3) / providers.len() as u16 - 3;
    let mut names = Line::default();
    let mut values = Line::default();
    for (i, g) in providers.iter().enumerate() {
        if i > 0 {
            names.spans.push(Span::styled(" │ ", theme::faint()));
            values.spans.push(Span::styled(" │ ", theme::faint()));
        }
        names
            .spans
            .extend(pair(&g.provider, "", width, theme::md_bold(), theme::dim()).spans);
        values.spans.extend(
            pair(
                &format!("{} Token", compact(g.totals.tokens())),
                &g.totals.cost(),
                width,
                theme::dim(),
                theme::text(),
            )
            .spans,
        );
    }
    lines.extend([names, values]);
}

/// 【用量统计】【关键指标】将 totals 的四项计数按 w 和 lang 排入 lines，窄屏改为双列，无返回值。
fn metrics(lines: &mut Vec<Line<'static>>, v: Totals, w: u16, lang: UiLang) {
    let columns = if w >= 84 {
        4
    } else if w >= 32 {
        2
    } else {
        1
    };
    let cell = (w + 3) / columns - 3;
    let values = [
        (
            compact(v.tokens()),
            "TOKEN",
            format!(
                "{} {} · {} {}",
                t(lang, "入", "In"),
                compact(v.input),
                t(lang, "出", "Out"),
                compact(v.output)
            ),
        ),
        (
            compact(v.read),
            t(lang, "缓存读取", "Cache read"),
            format!("{} {}", t(lang, "命中率", "Hit"), v.hit_rate()),
        ),
        (
            compact(v.reasoning),
            t(lang, "推理", "Reasoning"),
            t(lang, "计入输出", "In output").into(),
        ),
        (
            grouped(v.calls),
            t(lang, "次调用", "Calls"),
            format!(
                "{} {}",
                t(lang, "缓存写入", "Cache write"),
                compact(v.write)
            ),
        ),
    ];
    for chunk in values.chunks(columns as usize) {
        for row in 0..3 {
            let mut line = Line::default();
            for (index, (value, label, detail)) in chunk.iter().enumerate() {
                if index > 0 {
                    line.spans.push(Span::styled(" │ ", theme::faint()));
                }
                let (s, style) = match row {
                    0 => (value.as_str(), theme::accent_bold()),
                    1 => (*label, theme::text()),
                    _ => (detail.as_str(), theme::dim()),
                };
                let clipped = linebreak::clip(s, cell);
                let pad = (cell as usize).saturating_sub(clipped.width());
                line.spans.push(Span::styled(clipped, style));
                line.spans.push(Span::raw(" ".repeat(pad)));
            }
            lines.push(line);
        }
    }
}

/// 【用量统计】【分组详情】按 models 选择模型或供应商，在 w 内将 groups 的本地化表格追加到 lines，无返回值。
fn table(lines: &mut Vec<Line<'static>>, groups: &[Group], models: bool, w: u16, lang: UiLang) {
    let title = if models {
        t(lang, "模型 / 供应商", "Model / Provider")
    } else {
        t(lang, "供应商", "Provider")
    };
    let calls = t(lang, "调用", "Calls");
    let cost = t(lang, "估算", "Est.");
    let tokens = "Token";
    let wide = w >= 64;
    let headings = if wide {
        format!(
            "{:>width$}  {tokens:>15}  {:>cost_width$}",
            calls,
            cost,
            width = 7 + calls.chars().count() - calls.width(),
            cost_width = 10 + cost.chars().count() - cost.width()
        )
    } else {
        format!("{calls}  Token")
    };
    lines.push(rule(w));
    lines.push(pair(title, &headings, w, theme::dim(), theme::dim()));
    for group in groups {
        let v = group.totals;
        let name = if models {
            format!("{} / {}", group.model, group.provider)
        } else {
            group.provider.clone()
        };
        let data = if wide {
            format!(
                "{:>7}  {:>15}  {:>10}",
                grouped(v.calls),
                grouped(v.tokens()),
                v.cost()
            )
        } else {
            format!("{}  {:>5}", compact(v.calls), compact(v.tokens()))
        };
        lines.push(pair(&name, &data, w, theme::text(), theme::text()));
        if !wide {
            lines.push(pair(
                &format!("{} + {}", grouped(v.input), grouped(v.output)),
                &v.cost(),
                w,
                theme::dim(),
                theme::dim(),
            ));
        }
    }
}
