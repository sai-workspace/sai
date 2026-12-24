//! 【会话】【逐请求用量】验证逐请求用量即时累计与回合结束结算去重逻辑。

use crate::acp::TurnUsage;

use super::Transcript;

/// 构造测试用量快照。
fn usage(input: u64, output: u64, cached_read: u64) -> TurnUsage {
    TurnUsage {
        input_tokens: input,
        output_tokens: output,
        cached_read_tokens: cached_read,
        thought_tokens: 0,
        total_tokens: input.saturating_add(output).saturating_add(cached_read),
    }
}

#[test]
fn apply_request_usage_updates_totals_immediately_and_finish_turn_avoids_double_counting() {
    let mut transcript = Transcript::new();
    transcript.begin_turn();

    // 1. 每个模型请求到达后应立即刷新累计输入、输出与缓存读取
    transcript.apply_request_usage(&usage(100, 20, 300));
    assert_eq!(transcript.total_input, 100);
    assert_eq!(transcript.total_output, 20);
    assert_eq!(transcript.total_cached_read, 300);

    transcript.apply_request_usage(&usage(50, 10, 700));
    assert_eq!(transcript.total_input, 150);
    assert_eq!(transcript.total_output, 30);
    assert_eq!(transcript.total_cached_read, 1_000);

    // 2. 回合结束时传入的整轮总量已经包含逐请求部分，只补记差额不重复累加
    transcript.finish_turn("model", "end_turn", Some(&usage(150, 30, 1_000)));
    assert_eq!(transcript.total_input, 150);
    assert_eq!(transcript.total_output, 30);
    assert_eq!(transcript.total_cached_read, 1_000);
}

#[test]
fn finish_turn_without_request_events_falls_back_to_turn_usage() {
    let mut transcript = Transcript::new();
    transcript.begin_turn();
    transcript.finish_turn("model", "end_turn", Some(&usage(40, 8, 160)));
    assert_eq!(transcript.total_input, 40);
    assert_eq!(transcript.total_output, 8);
    assert_eq!(transcript.total_cached_read, 160);

    // 下一回合无逐请求事件时仍需完整计入外部后端的回合用量
    transcript.begin_turn();
    transcript.finish_turn("model", "end_turn", Some(&usage(10, 2, 20)));
    assert_eq!(transcript.total_input, 50);
    assert_eq!(transcript.total_output, 10);
    assert_eq!(transcript.total_cached_read, 180);
}
