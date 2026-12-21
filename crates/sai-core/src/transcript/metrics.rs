//! 【会话】【回合统计】恢复持久化统计并生成兼容旧界面的结束行。

use std::time::Duration;

use chrono::Local;

use crate::acp::TurnMetrics;

use super::format::{
    format_duration, format_latency, format_short, format_token_speed, generated_tokens,
};
use super::{EntryKind, Transcript};

/// 组装回合结束行，兼容内核持久化统计、旧版本地用量和取消状态。
#[allow(clippy::too_many_arguments)]
pub(super) fn format_turn_done_line(
    model_label: &str,
    stop_reason: &str,
    usage: Option<&crate::acp::TurnUsage>,
    persisted_metrics: Option<&TurnMetrics>,
    elapsed: Duration,
    ttft: Option<Duration>,
    stream_chunks: usize,
    context_used: u64,
) -> String {
    let now = persisted_metrics
        .and_then(|metrics| chrono::DateTime::from_timestamp_millis(metrics.finished_at_ms))
        .map(|time| time.with_timezone(&Local).format("%H:%M").to_string())
        .unwrap_or_else(|| Local::now().format("%H:%M").to_string());
    let mut parts = vec![now];
    if !model_label.is_empty() {
        parts.push(model_label.to_string());
    }
    if elapsed.as_millis() > 0 {
        parts.push(format_duration(elapsed));
    }
    if let Some(latency) = ttft
        && latency >= Duration::from_millis(1)
    {
        parts.push(format!("首字 {}", format_latency(latency)));
    }
    if let Some(tps) = persisted_metrics.and_then(|metrics| metrics.tokens_per_second) {
        parts.push(format_token_speed(tps));
    } else if let Some(usage) = usage {
        let gen_tokens = generated_tokens(usage);
        if gen_tokens > 0 {
            let decode_duration = if stream_chunks >= 2 {
                let after_first = ttft
                    .map(|latency| elapsed.saturating_sub(latency))
                    .unwrap_or(elapsed);
                if after_first >= Duration::from_millis(50) {
                    after_first
                } else {
                    elapsed
                }
            } else {
                elapsed
            };
            if decode_duration >= Duration::from_millis(50) {
                parts.push(format_token_speed(
                    gen_tokens as f64 / decode_duration.as_secs_f64(),
                ));
            }
        }
    }
    let context_used = persisted_metrics.map_or(context_used, |metrics| metrics.context_tokens);
    if context_used > 0 {
        let mut context = format_short(context_used);
        if persisted_metrics
            .and_then(|metrics| metrics.cache_hit_percent)
            .is_none()
            && let Some(usage) = usage
        {
            let denominator = usage.input_tokens + usage.cached_read_tokens;
            if denominator > 0 && usage.cached_read_tokens > 0 {
                context.push_str(&format!(
                    "(C{}%)",
                    (usage.cached_read_tokens * 100) / denominator
                ));
            }
        }
        if let Some(percent) = persisted_metrics.and_then(|metrics| metrics.cache_hit_percent) {
            context.push_str(&format!("(C{percent}%)"));
        }
        parts.push(context);
    }
    if stop_reason == "cancelled" {
        parts.push("已中断".into());
    }
    format!("▣ {}", parts.join(" · "))
}

impl Transcript {
    /// 应用内核或远程宿主发送的回合统计，供实时状态栏和历史预览共同使用。
    pub fn apply_turn_metrics(&mut self, metrics: TurnMetrics) {
        let target = self
            .entries
            .iter()
            .rev()
            .find(|entry| matches!(entry.kind, EntryKind::Assistant { .. }))
            .map(|entry| entry.id);
        if let Some(id) = target {
            self.turn_metrics.insert(id, metrics.clone());
            if self.turn_started.is_none()
                && let Some(entry) = self.entries.iter_mut().rev().find(|entry| entry.id == id)
                && let EntryKind::Assistant { done_line } = &mut entry.kind
                && done_line.is_none()
            {
                *done_line = Some(Self::format_persisted_done_line(&metrics));
                self.completed_turns.insert(id);
                if metrics.elapsed_ms > 0 {
                    self.turn_elapsed
                        .insert(id, Duration::from_millis(metrics.elapsed_ms));
                }
            }
        }
        // 历史统计回放与实时回合共用曲线数据源，窗口未知时记录为零由界面按峰值缩放
        if metrics.context_tokens > 0 {
            self.record_context_usage(metrics.context_tokens, self.context_window);
        }
        if self.turn_started.is_some() {
            self.pending_turn_metrics = Some(metrics);
        } else {
            self.last_turn_speed = metrics.tokens_per_second;
        }
    }

    /// 将持久化统计转换为兼容旧界面的结束行。
    fn format_persisted_done_line(metrics: &TurnMetrics) -> String {
        let mut parts = Vec::new();
        if let Some(time) = chrono::DateTime::from_timestamp_millis(metrics.finished_at_ms) {
            parts.push(time.with_timezone(&Local).format("%H:%M").to_string());
        }
        if !metrics.model_label.is_empty() {
            parts.push(metrics.model_label.clone());
        }
        if metrics.elapsed_ms > 0 {
            parts.push(format_duration(Duration::from_millis(metrics.elapsed_ms)));
        }
        if let Some(ttft) = metrics.ttft_ms {
            parts.push(format!(
                "首字 {}",
                format_latency(Duration::from_millis(ttft))
            ));
        }
        if let Some(speed) = metrics.tokens_per_second {
            parts.push(format_token_speed(speed));
        }
        if metrics.context_tokens > 0 {
            let mut context = format_short(metrics.context_tokens);
            if let Some(percent) = metrics.cache_hit_percent {
                context.push_str(&format!("(C{percent}%)"));
            }
            parts.push(context);
        }
        if metrics.stop_reason == "cancelled" {
            parts.push("已中断".into());
        }
        format!("▣ {}", parts.join(" · "))
    }
}
