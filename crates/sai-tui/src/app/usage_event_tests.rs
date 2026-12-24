//! 【TUI 用量】【逐请求刷新】验证 TUI 收到逐请求用量事件后立即刷新累计缓存统计且回合结算不重复累加。

use crate::acp::{AcpEvent, SessionUpdate, TurnUsage};
use crate::app::App;
use crate::theme::{self, ThemePreset};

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
fn tui_applies_request_usage_per_request_and_prompt_finished_keeps_delta() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/demo".into(), None, true, false);
    app.connecting = false;

    // 1. 首轮请求用量到达后立即更新累计输入、输出与缓存命中统计
    app.handle_acp_event(AcpEvent::Update {
        session_id: "s1".into(),
        update: SessionUpdate::RequestUsage(usage(100, 20, 300)),
    });
    assert_eq!(app.transcript.total_input, 100);
    assert_eq!(app.transcript.total_output, 20);
    assert_eq!(app.transcript.total_cached_read, 300);

    app.handle_acp_event(AcpEvent::Update {
        session_id: "s1".into(),
        update: SessionUpdate::RequestUsage(usage(50, 10, 700)),
    });
    assert_eq!(app.transcript.total_cached_read, 1_000);

    // 2. 回合结束回包携带整轮用量时只补记未计入差额，累计值保持不变
    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: 1,
        stop_reason: "end_turn".into(),
        usage: Some(usage(150, 30, 1_000)),
    });
    assert_eq!(app.transcript.total_input, 150);
    assert_eq!(app.transcript.total_output, 30);
    assert_eq!(app.transcript.total_cached_read, 1_000);

    // 3. 未收到逐请求事件的后端仍由回合结束用量完整补记
    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: 2,
        stop_reason: "end_turn".into(),
        usage: Some(usage(10, 5, 20)),
    });
    assert_eq!(app.transcript.total_input, 160);
    assert_eq!(app.transcript.total_output, 35);
    assert_eq!(app.transcript.total_cached_read, 1_020);
}
