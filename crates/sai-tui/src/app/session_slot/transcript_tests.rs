//! 【并行会话】【停泊回归】覆盖后台正文归档、迟到更新与切回前台。

use super::transcript::SlotTranscript;
use crate::acp::SessionUpdate;
use crate::app::App;
use crate::transcript::Transcript;

/// 【并行会话】【测试会话】返回包含长文本、已完成工具结果和草稿的空闲应用，不连接后端。
fn idle_app() -> App {
    let mut app = App::new(None, "/repo".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("old".into());
    app.transcript.title = Some("历史会话".into());
    app.transcript
        .push_user("问题\n".repeat(48_000), Vec::new());
    app.transcript.upsert_tool(
        "test".into(),
        Some("read".into()),
        None,
        None,
        Some("completed".into()),
        None,
        Some("文件内容\n".repeat(10_000)),
        Vec::new(),
    );
    app.transcript.append_assistant(&"答复".repeat(4096));
    app.editor.set_text("未发送的草稿");
    app
}

/// 【并行会话】【切换回归】无参数，验证标题读取不解压，切回后草稿、原文、工具结果与条目编号不变，无返回值。
#[test]
fn parked_session_restores_history_and_draft() {
    let mut app = idle_app();
    let first_id = app.transcript.entries[0].id;
    app.park_foreground_session(false);
    let slot = &app.parallel_sessions["old"];
    assert_eq!(slot.display_title(), "历史会话");
    assert!(slot.transcript.is_packed());
    app.switch_or_load_session("old".into());
    assert_eq!(app.editor.text(), "未发送的草稿");
    assert_eq!(app.transcript.entries[0].id, first_id);
    assert_eq!(app.transcript.entries[0].text, "问题\n".repeat(48_000));
    assert_eq!(
        app.transcript.tool_snapshot("test").unwrap().output,
        "文件内容\n".repeat(10_000)
    );
    assert_eq!(app.transcript.entries[2].text, "答复".repeat(4096));
}

/// 【输入预测】【闲置历史】无参数，验证关闭预测不会立即解压后台会话，切回时旧建议失效，无返回值。
#[test]
fn disabling_prediction_leaves_idle_history_compressed() {
    let mut app = idle_app();
    app.editor.clear();
    app.transcript
        .finish_prompt_turn(17, "chat", "end_turn", None);
    app.transcript.receive_prediction(17, "继续".into());
    assert_eq!(app.transcript.input_prediction(), Some("继续"));
    app.park_foreground_session(true);
    let slot = app.parallel_sessions.get_mut("old").unwrap();
    slot.transcript.invalidate_prediction();
    assert!(slot.transcript.is_packed());
    app.switch_or_load_session("old".into());
    assert!(app.transcript.input_prediction().is_none());
}

/// 【并行会话】【后台更新】无参数，验证后台续写先还原原文，标题更新后不会读到旧标题，无返回值。
#[test]
fn late_update_extends_exact_original_text() {
    let mut app = idle_app();
    app.park_foreground_session(true);
    let slot = app.parallel_sessions.get_mut("old").unwrap();
    assert!(slot.transcript.is_packed());
    slot.apply_update(SessionUpdate::AgentMessageChunk("补充".into()));
    slot.apply_update(SessionUpdate::SessionTitle("新标题".into()));
    assert!(!slot.transcript.is_packed());
    assert_eq!(slot.display_title(), "新标题");
    app.switch_or_load_session("old".into());
    assert_eq!(
        app.transcript.entries.last().unwrap().text,
        "答复".repeat(4096) + "补充"
    );
}

/// 【并行会话】【跳过压缩】无参数，验证忙碌会话、小消息和超预算单条文本均保留原文，无返回值。
#[test]
fn busy_and_out_of_budget_sessions_remain_ready() {
    let mut app = idle_app();
    app.busy = true;
    app.park_foreground_session(true);
    let slot = &app.parallel_sessions["old"];
    assert!(!slot.transcript.is_packed());
    assert!(slot.busy);
    for size in [32, 128 * 1024, 9 * 1024 * 1024] {
        let mut transcript = Transcript::new();
        transcript.push_user("a".repeat(size), Vec::new());
        let ready = SlotTranscript::idle(transcript);
        assert!(!ready.is_packed());
        assert_eq!(ready.entries[0].text.len(), size);
    }
}

/// 【并行会话】【状态查询】无参数，验证父会话查询不解压闲置正文，尚有运行中工具时仍能识别原会话，无返回值。
#[test]
fn tool_status_queries_leave_inactive_history_compressed() {
    let mut app = idle_app();
    app.park_foreground_session(false);
    app.transcript.session_id = Some("current".into());
    assert_eq!(app.resolve_parent_session_key(None), "current");
    assert!(app.parallel_sessions["old"].transcript.is_packed());
    app.switch_or_load_session("old".into());
    app.transcript.upsert_tool(
        "running".into(),
        Some("bash".into()),
        None,
        Some("execute".into()),
        Some("in_progress".into()),
        None,
        None,
        Vec::new(),
    );
    app.park_foreground_session(false);
    app.transcript.session_id = Some("current".into());
    assert!(!app.parallel_sessions["old"].transcript.is_packed());
    assert_eq!(app.resolve_parent_session_key(None), "old");
}

/// 【并行会话】【压缩预判】无参数，验证难压缩前缀跨字段时直接保留全部原文，无返回值。
#[test]
fn noisy_sample_keeps_every_field_intact() {
    use rand::{Rng, SeedableRng};
    let mut rng = rand::rngs::StdRng::seed_from_u64(42);
    let mut transcript = Transcript::new();
    let noise: String = (0..64 * 1024)
        .map(|_| char::from(rng.gen_range(33u8..=126)))
        .collect();
    let (first, second) = noise.split_at(11_137);
    transcript.push_user(first.into(), Vec::new());
    transcript.append_assistant(second);
    transcript.push_user("x".repeat(512 * 1024), Vec::new());
    let slot = SlotTranscript::idle(transcript);
    assert!(!slot.is_packed());
    assert_eq!(slot.entries[0].text, first);
    assert_eq!(slot.entries[1].text, second);
    assert_eq!(slot.entries[2].text, "x".repeat(512 * 1024));
}

/// 【并行会话】【等待审批】无参数，验证挂起审批与原会话一起保持可用，切回不丢失选择位置，无返回值。
#[test]
fn waiting_for_permission_keeps_transcript_and_selection_live() {
    let mut app = idle_app();
    app.permission = Some((
        crate::acp::PermissionRequest {
            rpc_id: serde_json::json!(16),
            session_id: "old".into(),
            tool_call_id: "pending".into(),
            title: "审批".into(),
            kind: "execute".into(),
            raw_input: None,
            options: Vec::new(),
            audit_escalation: None,
        },
        0,
    ));
    app.park_foreground_session(true);
    assert!(!app.parallel_sessions["old"].transcript.is_packed());
    app.switch_or_load_session("old".into());
    let (request, selected) = app.permission.unwrap();
    assert_eq!((request.tool_call_id.as_str(), selected), ("pending", 0));
}
