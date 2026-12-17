//! 对话记录用量、耗时、首字延迟与短 ID 格式化工具。

use std::time::Duration;

use crate::acp::TurnUsage;

/// 将大整数 Token 数量格式化为紧凑短文本（如 `1.2M` / `156.7k`）。
pub fn format_short(n: u64) -> String {
    if n >= 1_000_000 {
        let m = n as f64 / 1_000_000.0;
        if (m - m.round()).abs() < 0.05 {
            format!("{}M", m.round() as u64)
        } else {
            format!("{m:.1}M")
        }
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// 将持续时间格式化为秒或分秒短文本。
pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs >= 60.0 {
        let m = (secs / 60.0).floor() as u64;
        let s = (secs % 60.0).round() as u64;
        format!("{m}m{s}s")
    } else {
        format!("{secs:.1}s")
    }
}

/// 截取会话 ID 前 8 个字符用于紧凑展示。
pub fn short_id(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    if chars.len() <= 8 {
        id.to_string()
    } else {
        chars[..8].iter().collect()
    }
}

/// 计算本轮模型实际生成的输出 Token 数（兼容 thoughtTokens 独立上报或已折入 outputTokens 的后端）。
///
/// 参数:
/// - `u`: 本轮 ACP 结束响应返回的 `TurnUsage`
///
/// 返回:
/// - 本轮生成的总输出 Token 数量
pub(super) fn generated_tokens(u: &TurnUsage) -> u64 {
    if u.thought_tokens == 0 {
        return u.output_tokens;
    }
    let sum_without_thought = u.input_tokens.saturating_add(u.output_tokens);
    let sum_with_cached = sum_without_thought.saturating_add(u.cached_read_tokens);
    if u.total_tokens > 0
        && (u.total_tokens == sum_without_thought || u.total_tokens == sum_with_cached)
    {
        u.output_tokens
    } else {
        u.output_tokens.saturating_add(u.thought_tokens)
    }
}

/// 格式化首字延迟（小于 1 秒用 `ms`，大于等于 1 秒复用 `format_duration`）。
pub(super) fn format_latency(d: Duration) -> String {
    if d < Duration::from_secs(1) {
        format!("{}ms", d.as_millis())
    } else {
        format_duration(d)
    }
}

/// 格式化 Token 生成速度（`>= 100` 取整，其余保留 1 位小数）。
pub(super) fn format_token_speed(tps: f64) -> String {
    if tps >= 100.0 {
        format!("{tps:.0} tok/s")
    } else {
        format!("{tps:.1} tok/s")
    }
}

/// 从用户消息正文中提取全部 `[图片...]` 芯片标记（保持出现顺序）。
pub(super) fn extract_image_chip_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("[图片") {
        let tail = &rest[start..];
        let Some(close) = tail.find(']') else {
            break;
        };
        let end = start + close + 1;
        out.push(rest[start..end].to_string());
        rest = &rest[end..];
    }
    out
}

/// 将 `user_message_chunk` 携带的图片块合并到用户消息 `images` 列表，并自动与正文 `[图片 N]` 芯片对齐。
pub(super) fn merge_user_chunk_images(
    text: &str,
    images: &mut Vec<crate::transcript::ImageChip>,
    new_images: Vec<crate::acp::ToolImage>,
) {
    let tokens = extract_image_chip_tokens(text);

    // 1. 先按顺序追加本次到达的新图片（去重并默认展开小图）
    for img in new_images {
        let dup = images.iter().any(|existing| {
            existing.path == img.path
                && existing.mime_type == img.mime_type
                && existing.base64_data == img.base64_data
        });
        if dup {
            continue;
        }
        let next_idx = images.len();
        let label = tokens
            .get(next_idx)
            .cloned()
            .unwrap_or_else(|| format!("[图片 {}]", next_idx + 1));
        images.push(crate::transcript::ImageChip {
            label,
            path: img.path,
            mime_type: img.mime_type,
            base64_data: img.base64_data,
            expanded: true,
        });
    }

    // 2. 若图片块先于正文到达，随后正文里出现了 `[图片 4]` 等真实标签，自动回填绑定标签
    if !tokens.is_empty() && !images.is_empty() {
        for (idx, chip) in images.iter_mut().enumerate() {
            if let Some(tok) = tokens.get(idx) {
                chip.label = tok.clone();
            }
        }
    }
}

/// 将整段对话记录导出为纯 Markdown 文本（用于一键复制全部对话）。
pub(super) fn export_conversation_markdown(entries: &[crate::transcript::Entry]) -> String {
    let mut out = Vec::new();
    for e in entries {
        match &e.kind {
            crate::transcript::EntryKind::User { .. } => {
                out.push(format!("> **User**\n>\n> {}", e.text.replace('\n', "\n> ")));
            }
            crate::transcript::EntryKind::GoalTurn { round, .. } => {
                let obj = e.text.trim();
                if obj.is_empty() {
                    out.push(format!("> **Goal · Round {round}**"));
                } else {
                    out.push(format!("> **Goal · Round {round}** — {obj}"));
                }
            }
            crate::transcript::EntryKind::Assistant { .. } if !e.text.trim().is_empty() => {
                out.push(e.text.clone());
            }
            _ => {}
        }
    }
    out.join("\n\n---\n\n")
}

/// 【微信接入】【提取本轮末条正文】仅查找最近一条用户消息之后的最后一条非空助手正文条目。
///
/// 参数:
/// - `entries`: 当前会话完整时间线条目切片
///
/// 返回:
/// - 命中时返回 `Some((entry_id, trimmed_text))`，本轮无助手正文时返回 `None`
pub(super) fn last_turn_final_assistant_text(
    entries: &[crate::transcript::Entry],
) -> Option<(u64, String)> {
    for entry in entries.iter().rev() {
        if entry.kind.is_turn_start() {
            break;
        }
        if matches!(entry.kind, crate::transcript::EntryKind::Assistant { .. }) {
            let trimmed = entry.text.trim();
            if !trimmed.is_empty() {
                return Some((entry.id, trimmed.to_string()));
            }
        }
    }
    None
}

/// 提取最近若干条用户提问的首行摘要供侧边栏跳转导航使用。
pub(super) fn collect_user_prompts(
    entries: &[crate::transcript::Entry],
    limit: usize,
) -> Vec<(u64, String)> {
    let mut list: Vec<(u64, String)> = entries
        .iter()
        .rev()
        .filter(|e| matches!(e.kind, crate::transcript::EntryKind::User { .. }))
        .take(limit)
        .map(|e| {
            let first = e
                .text
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim()
                .to_string();
            (e.id, first)
        })
        .collect();
    list.reverse();
    list
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::transcript::{EntryKind, Transcript};

    #[test]
    fn finish_turn_includes_ttft_and_token_speed() {
        let mut tr = Transcript::new();
        tr.context_used = 156_700;
        let now = Instant::now();
        tr.turn_started = Some(now - Duration::from_secs(10));
        tr.turn_first_token = Some(now - Duration::from_secs(8));
        tr.turn_stream_chunks = 5;
        tr.append_assistant("回答正文");

        let usage = TurnUsage {
            input_tokens: 2_000,
            output_tokens: 400,
            cached_read_tokens: 98_000,
            thought_tokens: 240,
            total_tokens: 100_640,
        };
        tr.finish_turn("Gemini 4 Neon (High)", "end_turn", Some(&usage));

        let done = match &tr.entries.last().unwrap().kind {
            EntryKind::Assistant { done_line } => done_line.as_deref().unwrap(),
            other => panic!("expected assistant done line, got {other:?}"),
        };
        assert!(
            done.contains("首字 2.0s"),
            "missing ttft in done line: {done}"
        );
        // 生成总计 400 + 240 = 640 tokens，解码耗时约 8s -> 约 80.0 tok/s
        assert!(
            done.contains("tok/s"),
            "missing token speed in done line: {done}"
        );
        assert!(
            done.contains("80.0 tok/s"),
            "unexpected speed in done line: {done}"
        );
        assert!(
            done.contains("156.7k(C98%)"),
            "missing context cache in done line: {done}"
        );
    }

    #[test]
    fn generated_tokens_avoids_double_counting_folded_thought_tokens() {
        let disjoint = TurnUsage {
            input_tokens: 1000,
            output_tokens: 300,
            cached_read_tokens: 0,
            thought_tokens: 200,
            total_tokens: 1500,
        };
        assert_eq!(generated_tokens(&disjoint), 500);

        let folded = TurnUsage {
            input_tokens: 1000,
            output_tokens: 500,
            cached_read_tokens: 0,
            thought_tokens: 200,
            total_tokens: 1500,
        };
        assert_eq!(generated_tokens(&folded), 500);

        assert_eq!(format_latency(Duration::from_millis(420)), "420ms");
        assert_eq!(format_latency(Duration::from_millis(1850)), "1.9s");
        assert_eq!(format_token_speed(128.4), "128 tok/s");
        assert_eq!(format_token_speed(42.56), "42.6 tok/s");
    }
}
