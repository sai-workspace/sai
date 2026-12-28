//! 【用量统计】【本地会话】按请求落盘时间汇总内置会话，两个前端共用同一份时间序列与分组。

mod format;
mod history;
mod loader;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use chrono::{Datelike, Local, NaiveDate, Timelike};

use crate::kernel::ai::LlmUsage;

pub use format::{compact, grouped};
pub use loader::UsageLoader;

/// 按本地日历统计，包括今天。顺序与两端的时间选择器一致。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Period {
    Today,
    Week,
    #[default]
    Month,
    All,
}

impl Period {
    pub const OPTIONS: [Self; 4] = [Self::Today, Self::Week, Self::Month, Self::All];

    /// 【用量统计】【时间范围】按 delta 循环切换，返回选中的时间范围。
    pub fn step(self, delta: isize) -> Self {
        let n = Self::OPTIONS.len() as isize;
        Self::OPTIONS[(self as isize + delta.rem_euclid(n)).rem_euclid(n) as usize]
    }
}

/// 单次或一组请求的用量，缓存读写与新输入分开计数，推理属于输出。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Totals {
    pub calls: u64,
    pub input: u64,
    pub output: u64,
    pub read: u64,
    pub write: u64,
    pub reasoning: u64,
    pub cost_usd: f64,
    pub priced: u64,
}

impl Totals {
    /// 【用量统计】【请求归一化】将一次已上报的 usage 转为增量，没有用量的中断或占位消息返回空。
    fn request(usage: LlmUsage) -> Option<Self> {
        let priced = usage.cost_usd.is_finite() && usage.cost_usd > 0.0;
        let value = Self {
            calls: 1,
            input: usage.input,
            output: usage.output,
            read: usage.cache_read,
            write: usage.cache_write,
            reasoning: usage.thought,
            cost_usd: if priced { usage.cost_usd } else { 0.0 },
            priced: u64::from(priced),
        };
        (value.tokens() > 0 || priced).then_some(value)
    }

    /// 【用量统计】【输入合计】无参数，返回新输入、缓存读取与缓存写入的总和。
    pub fn input_tokens(self) -> u64 {
        self.input
            .saturating_add(self.read)
            .saturating_add(self.write)
    }

    /// 【用量统计】【合计】无参数，返回全部输入与输出之和，推理已计入输出。
    pub fn tokens(self) -> u64 {
        self.input_tokens().saturating_add(self.output)
    }

    /// 【用量统计】【累加】将 other 合并到当前分组，无返回值。
    fn add(&mut self, other: Self) {
        self.calls = self.calls.saturating_add(other.calls);
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.read = self.read.saturating_add(other.read);
        self.write = self.write.saturating_add(other.write);
        self.reasoning = self.reasoning.saturating_add(other.reasoning);
        self.cost_usd += other.cost_usd;
        self.priced = self.priced.saturating_add(other.priced);
    }
}

/// 按供应商汇总时 model 为空，按模型汇总时保留供应商，避免同名模型混淆。
#[derive(Debug)]
pub struct Group {
    pub provider: String,
    pub model: String,
    pub totals: Totals,
}

/// 一根堆叠柱所覆盖的本地时间与用量。
#[derive(Debug)]
pub struct Bucket {
    pub label: String,
    pub range: String,
    pub totals: Totals,
}

/// 一个时间范围的完整统计，缺少记录的时段也保留零值柱位。
#[derive(Debug)]
pub struct Report {
    pub totals: Totals,
    pub providers: Vec<Group>,
    pub models: Vec<Group>,
    pub series: Vec<Bucket>,
}

/// 只在读取期间保留时间与模型维度，不保存会话内容、路径或凭据。
#[derive(Default)]
struct Aggregate {
    hourly: BTreeMap<(NaiveDate, u32, String, String), Totals>,
    skipped: usize,
}

/// 一次扫描的快照。切换时间范围只访问内存。
#[derive(Debug)]
pub struct UsageStats {
    reports: [Report; 4],
    pub skipped: usize,
}

impl UsageStats {
    /// 【用量统计】【切换范围】按 period 返回相应报表的只读引用。
    pub fn report(&self, period: Period) -> &Report {
        &self.reports[period as usize]
    }
}

impl Aggregate {
    /// 【用量统计】【归档请求】按本地时间 at 和供应商、模型归集单次用量 value，无返回值。
    fn record(
        &mut self,
        at: chrono::DateTime<Local>,
        provider: String,
        model: String,
        value: Totals,
    ) {
        self.hourly
            .entry((at.date_naive(), at.hour(), provider, model))
            .or_default()
            .add(value);
    }

    /// 【用量统计】【生成快照】以本地 today 为界一次生成四档报表，返回可供前端直接展示的数据。
    fn finish(self, today: NaiveDate) -> UsageStats {
        UsageStats {
            reports: Period::OPTIONS.map(|p| self.report(p, today)),
            skipped: self.skipped,
        }
    }

    /// 【用量统计】【生成报表】按 period 与本地 today 返回汇总、两种分组及最多 30 根柱。
    fn report(&self, period: Period, today: NaiveDate) -> Report {
        // 1. 用日历天数计算边界，夏令时切换时仍按本地日期归类
        let days = match period {
            Period::Today => 1,
            Period::Week => 7,
            Period::Month => 30,
            Period::All => self.hourly.keys().next().map_or(1, |(date, ..)| {
                (today - *date).num_days().max(0) as usize + 1
            }),
        };
        let start = today - chrono::Days::new((days - 1) as u64);
        let hourly = period == Period::Today;
        let stride = days.div_ceil(30);
        let count = if hourly { 24 } else { days.div_ceil(stride) };
        let mut series: Vec<_> = (0..count)
            .map(|i| {
                let first = start + chrono::Days::new(if hourly { 0 } else { (i * stride) as u64 });
                let last = if hourly {
                    first
                } else {
                    start + chrono::Days::new((((i + 1) * stride).min(days) - 1) as u64)
                };
                let (label, range) = if hourly {
                    (format!("{i:02}h"), format!("{i:02}:00–{i:02}:59"))
                } else {
                    let label = if stride >= 30 {
                        format!("{:02}/{:02}", first.year().rem_euclid(100), first.month())
                    } else {
                        first.format("%m/%d").to_string()
                    };
                    let range = if first == last {
                        first.to_string()
                    } else {
                        format!("{first} – {last}")
                    };
                    (label, range)
                };
                Bucket {
                    label,
                    range,
                    totals: Totals::default(),
                }
            })
            .collect();

        // 2. 同一份单请求计数同时写入总览、供应商、模型和时间序列
        let mut totals = Totals::default();
        let mut by_provider = BTreeMap::new();
        let mut by_model = BTreeMap::new();
        for ((date, hour, provider, model), &value) in &self.hourly {
            if *date < start || *date > today {
                continue;
            }
            let idx = if hourly {
                *hour as usize
            } else {
                (*date - start).num_days() as usize / stride
            };
            series[idx].totals.add(value);
            totals.add(value);
            by_provider
                .entry((provider.as_str(), ""))
                .or_insert_with(Totals::default)
                .add(value);
            by_model
                .entry((provider.as_str(), model.as_str()))
                .or_insert_with(Totals::default)
                .add(value);
        }
        Report {
            totals,
            series,
            providers: ranked(by_provider),
            models: ranked(by_model),
        }
    }
}

/// 【用量统计】【分组排序】按 Token 和调用次数降序返回 groups，同值保持名称顺序。
fn ranked(groups: BTreeMap<(&str, &str), Totals>) -> Vec<Group> {
    let mut rows: Vec<_> = groups
        .into_iter()
        .map(|((provider, model), totals)| Group {
            provider: provider.to_owned(),
            model: model.to_owned(),
            totals,
        })
        .collect();
    rows.sort_by_key(|row| std::cmp::Reverse((row.totals.tokens(), row.totals.calls)));
    rows
}
