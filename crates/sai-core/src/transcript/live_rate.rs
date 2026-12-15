//! 【会话】【实时速度】仅采样当前回合的思考与回复增量，不改变结算用量。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::{Transcript, format_token_speed};

const IDLE: Duration = Duration::from_secs(2);
const WINDOW: Duration = Duration::from_secs(3);
const STEP: Duration = Duration::from_millis(100);

#[derive(Debug, Default, Clone)]
pub(super) struct LiveRate {
    samples: VecDeque<(Instant, u64)>,
    last: Option<(Instant, u64)>,
}

impl LiveRate {
    /// 【会话】【增量采样】记录时刻 now 收到的 chunk，累计四分之一词元，避免短分块逐次取整。
    fn record(&mut self, now: Instant, chunk: &str) {
        // 1. 长停顿后重新计时，首块只作为基准，不计入未知时长的生成量
        if self
            .last
            .is_some_and(|(at, _)| now.duration_since(at) >= IDLE)
        {
            self.samples.clear();
            self.last = None;
        }
        let units: u64 = chunk
            .chars()
            .map(|c| if c.is_ascii() { 1 } else { 4 })
            .sum();
        let total = self.last.map_or(0, |(_, n)| n) + units;
        self.last = Some((now, total));
        // 2. 每百毫秒至多保存一个基准点，限制高频增量占用的空间
        while self
            .samples
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) > WINDOW)
        {
            self.samples.pop_front();
        }
        if self
            .samples
            .back()
            .is_none_or(|(at, _)| now.duration_since(*at) >= STEP)
        {
            self.samples.push_back((now, total));
        }
    }

    /// 【会话】【速度估算】按 now 检查活跃度，返回最近窗口内每秒词元数，样本不足时返回空值。
    fn speed(&self, now: Instant) -> Option<f64> {
        let &(start, base) = self.samples.front()?;
        let (end, total) = self.last?;
        let elapsed = end.duration_since(start);
        if now.duration_since(end) >= IDLE || elapsed < Duration::from_millis(400) {
            return None;
        }
        Some((total - base) as f64 / 4.0 / elapsed.as_secs_f64())
    }
}

impl Transcript {
    /// 【会话】【生成增量】记录模型文本 chunk，历史回放不参与采样。
    pub(super) fn note_text_chunk(&mut self, chunk: &str) {
        self.note_turn_token();
        if self.turn_started.is_some() {
            self.live_rate.record(Instant::now(), chunk);
        }
    }

    /// 【会话】【实时速度】返回带近似标记的当前输出速度，无活跃输出时返回空值。
    pub fn live_token_speed(&self) -> Option<String> {
        self.turn_started?;
        self.live_rate
            .speed(Instant::now())
            .map(|rate| format!("≈{}", format_token_speed(rate)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【会话】【速度窗口】验证中英文分片、首块、滑动窗口与空闲过期，无参数和返回值。
    #[test]
    fn speed_uses_recent_text_and_restarts_after_pause() {
        let mut rate = LiveRate::default();
        let t = Instant::now();
        rate.record(t, "首块");
        assert_eq!(rate.speed(t), None);
        for i in 1..=4 {
            rate.record(t + Duration::from_millis(i * 100), "a");
        }
        rate.record(t + Duration::from_secs(1), "中文");
        assert_eq!(rate.speed(t + Duration::from_secs(1)), Some(3.0));
        for i in 2..=5 {
            rate.record(t + Duration::from_secs(i), "abcd");
        }
        assert_eq!(rate.speed(t + Duration::from_secs(5)), Some(1.0));
        assert_eq!(rate.speed(t + Duration::from_secs(7)), None);
        rate.record(t + Duration::from_secs(8), "继续");
        assert_eq!(rate.speed(t + Duration::from_secs(8)), None);
    }

    /// 【会话】【速度隔离】验证会话之间互不影响，结束回合后清空速度，无参数和返回值。
    #[test]
    fn only_active_turn_reports_rate() {
        let mut a = Transcript::new();
        let mut b = Transcript::new();
        a.begin_turn();
        b.begin_turn();
        a.live_rate
            .record(Instant::now() - Duration::from_secs(1), "开始");
        a.append_thought("推理");
        a.append_assistant("回答");
        assert!(a.live_token_speed().unwrap().starts_with('≈'));
        assert_eq!(b.live_token_speed(), None);
        a.finish_turn("", "", None);
        assert_eq!(a.live_token_speed(), None);
    }
}
