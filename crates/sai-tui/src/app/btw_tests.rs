//! 【TUI `/btw`】【旁路追问交互与渲染回归测试】验证：
//! 1. 主回合忙碌生成期间输入 `/btw <问题>` 立即发送 `AskBtw` 而不入队、不改写主对话记录；
//! 2. 流式 `BtwDelta` 与 `BtwFinished` 正确渲染至浮窗，支持思考折叠切换与 `Esc` 独立取消；
//! 3. 无参 `/btw` 打开浮窗内联输入并可通过 Enter 发起追问。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc;

use crate::acp::{AcpCommand, AcpEvent, TurnUsage};
use crate::backend::BackendHandle;

use super::App;

fn make_tui_app() -> (App, mpsc::UnboundedReceiver<AcpCommand>) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let handle = BackendHandle::dummy_for_test(cmd_tx);
    let mut app = App::new(Some(handle), "/tmp/sai-btw-tui".into(), None, false, false);
    app.connecting = false;
    app.transcript.session_id = Some("sess-main-1".into());
    app.transcript.push_user("主对话第 1 轮".into(), Vec::new());
    app.transcript.append_assistant("主对话答复");
    (app, cmd_rx)
}

#[test]
fn btw_runs_while_main_turn_is_busy_without_touching_transcript_and_cancels_cleanly() {
    let (mut app, mut cmd_rx) = make_tui_app();
    app.busy = true;
    let orig_entries = app.transcript.entries.len();

    // 1. 主回合运行中提交 `/btw`，应绕过排队直接发出 AskBtw 且不修改主 transcript
    app.submit_text("/btw 为什么选这个方案？".into());
    assert_eq!(app.transcript.entries.len(), orig_entries);
    assert!(app.queued_messages.is_empty(), "/btw 不得进入待发消息队列");
    assert!(app.busy, "/btw 不得干扰主回合运行态");

    let cmd = cmd_rx.try_recv().expect("应立即发送 AskBtw 命令");
    let btw_id = match cmd {
        AcpCommand::AskBtw {
            btw_id,
            session_id,
            question,
        } => {
            assert_eq!(session_id, "sess-main-1");
            assert_eq!(question, "为什么选这个方案？");
            btw_id
        }
        other => panic!("期望 AskBtw，实际收到 {other:?}"),
    };

    // 2. 喂入流式思考与正文增量，并验证渲染与思考折叠切换
    app.handle_acp_event(AcpEvent::BtwDelta {
        btw_id,
        session_id: "sess-main-1".into(),
        text: "先核对上下文".into(),
        is_thought: true,
    });
    app.handle_acp_event(AcpEvent::BtwDelta {
        btw_id,
        session_id: "sess-main-1".into(),
        text: "因为这样可以零拷贝复用缓存前缀。".into(),
        is_thought: false,
    });

    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf_text: String = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    let compact: String = buf_text.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(compact.contains("旁路追问") || compact.contains("/btw"));
    assert!(compact.contains("零拷贝复用缓存前缀"));

    // 按 `t` 切换思考展开
    app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    assert!(app.btw_modal.as_ref().unwrap().show_thought);

    // 3. 在仍运行态下按 `Esc` 关闭浮窗：仅发送 CancelBtw，不发 Cancel 主回合
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.btw_modal.is_none());
    assert!(app.busy, "关闭 /btw 绝不能中止运行中的主回合");
    match cmd_rx.try_recv().expect("应发送 CancelBtw") {
        AcpCommand::CancelBtw {
            btw_id: cid,
            session_id,
        } => {
            assert_eq!(cid, btw_id);
            assert_eq!(session_id, "sess-main-1");
        }
        other => panic!("期望 CancelBtw，实际收到 {other:?}"),
    }
    assert_eq!(app.transcript.entries.len(), orig_entries);
}

#[test]
fn bare_btw_opens_inline_input_and_submits_on_enter() {
    let (mut app, mut cmd_rx) = make_tui_app();

    app.submit_text("/btw".into());
    assert!(app.btw_modal.as_ref().is_some_and(|m| m.editing_input));

    for ch in "简要解释一下".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    let btw_id = match cmd_rx.try_recv().expect("内联输入 Enter 应发送 AskBtw") {
        AcpCommand::AskBtw {
            btw_id, question, ..
        } => {
            assert_eq!(question, "简要解释一下");
            btw_id
        }
        other => panic!("期望 AskBtw，实际收到 {other:?}"),
    };
    app.handle_acp_event(AcpEvent::BtwDelta {
        btw_id,
        session_id: "sess-main-1".into(),
        text: "简明说明完成。".into(),
        is_thought: false,
    });
    app.handle_acp_event(AcpEvent::BtwFinished {
        btw_id,
        session_id: "sess-main-1".into(),
        usage: Some(TurnUsage {
            input_tokens: 100,
            output_tokens: 20,
            cached_read_tokens: 80,
            thought_tokens: 0,
            total_tokens: 120,
        }),
        error: None,
        cancelled: false,
    });
    let st = app.btw_modal.as_ref().unwrap();
    assert!(!st.running);
    assert_eq!(st.answer, "简明说明完成。");
    assert_eq!(st.usage.as_ref().unwrap().cached_read_tokens, 80);
}
