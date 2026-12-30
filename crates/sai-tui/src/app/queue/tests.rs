//! 【终端队列】【消息发送】验证排队、插话、撤回与共享订阅断开后的手工恢复。
use super::*;
use crate::acp::AcpEvent;
use crate::backend::BackendHandle;
use crate::clipboard::LoadedImage;

fn make_test_image(label: &str) -> PendingImage {
    PendingImage {
        label: label.to_string(),
        image: LoadedImage {
            mime_type: "image/png".to_string(),
            base64_data: "AQID".to_string(),
            byte_len: 3,
            path: None,
        },
    }
}

/// 【终端会话】【图片发送】验证单图和多图消息保留附件，模型正文不含预览标签
#[test]
fn bot_image_labels_stay_in_the_preview() {
    for (input, expected, count) in [
        ("[图片 #1]", "请查看并描述随消息附上的图片。", 1),
        ("[图片 #1] 对比两张图 [图片 #2]", "对比两张图", 2),
    ] {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            Some(BackendHandle::dummy_for_test(tx)),
            "/tmp".into(),
            None,
            false,
            false,
        );
        app.connecting = false;
        app.transcript.session_id = Some("bot_studio".into());
        app.active_bot = Some(("studio".into(), "Studio".into()));
        for n in 1..=count {
            app.pending_images
                .push(make_test_image(&format!("[图片 #{n}]")));
        }
        app.submit_text(input.into());
        let AcpCommand::Prompt { text, images, .. } = rx.try_recv().unwrap() else {
            panic!("未投递图文消息")
        };
        assert_eq!(text, expected);
        assert_eq!(images.len(), count);
        assert!(images.iter().all(|img| img.base64_data == "AQID"));
        assert_eq!(app.in_flight_prompts[0].message.text, input);
    }
}

#[test]
fn queue_mode_enqueues_while_busy_and_flushes_after_turn_finishes() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp".into(),
        None,
        false,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-1".into());
    app.queued_mode = QueuedMode::Queue;

    app.submit_text("第一条请求".into());
    assert!(app.busy);
    assert_eq!(app.in_flight_prompts.len(), 1);
    let first_pid = match rx.try_recv().unwrap() {
        AcpCommand::Prompt {
            prompt_id, text, ..
        } => {
            assert_eq!(text, "第一条请求");
            prompt_id
        }
        other => panic!("unexpected cmd: {other:?}"),
    };

    // 运行中按 Queue 模式提交第二条，应进入待发队列而非立即发往后端
    app.submit_text("第二条排队".into());
    assert!(rx.try_recv().is_err());
    assert_eq!(app.queued_messages.len(), 1);
    assert_eq!(app.in_flight_prompts.len(), 1);

    // 第一轮结束后自动出队发送第二条
    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: first_pid,
        stop_reason: "end_turn".into(),
        usage: None,
    });
    assert!(app.busy);
    assert!(app.queued_messages.is_empty());
    assert_eq!(app.in_flight_prompts.len(), 1);
    match rx.try_recv().unwrap() {
        AcpCommand::Prompt { text, .. } => assert_eq!(text, "第二条排队"),
        other => panic!("unexpected cmd: {other:?}"),
    }
}

#[test]
fn steer_mode_and_rejection_rollback_restore_to_front_of_queue() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp".into(),
        None,
        false,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-1".into());
    app.queued_mode = QueuedMode::SendImmediately;

    app.submit_text("主回合".into());
    let p1 = match rx.try_recv().unwrap() {
        AcpCommand::Prompt { prompt_id, .. } => prompt_id,
        _ => panic!("expected first prompt"),
    };

    // 即时插话直接并发发送第二条，保留图片附件载荷
    app.pending_images.push(make_test_image("[图片 #1]"));
    app.submit_text("并发插话 [图片 #1]".into());
    assert_eq!(app.in_flight_prompts.len(), 2);
    let p2 = match rx.try_recv().unwrap() {
        AcpCommand::Prompt {
            prompt_id, images, ..
        } => {
            assert_eq!(images.len(), 1);
            prompt_id
        }
        _ => panic!("expected second prompt"),
    };

    // 若后端拒绝并发插话，应撤回末尾用户气泡并无损转入待发队列首部，同时保持主回合 busy
    let entries_before_reject = app.transcript.entries.len();
    app.handle_acp_event(AcpEvent::PromptRejected {
        prompt_id: p2,
        message: "session busy".into(),
    });
    assert!(app.busy);
    assert_eq!(app.in_flight_prompts.len(), 1);
    assert_eq!(app.transcript.entries.len(), entries_before_reject - 1);
    assert_eq!(app.queued_messages.len(), 1);
    assert_eq!(app.queued_messages[0].images.len(), 1);

    // 主回合结束后自动重新发出刚才被拒绝转入队列的插话
    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: p1,
        stop_reason: "end_turn".into(),
        usage: None,
    });
    assert!(app.busy);
    assert!(app.queued_messages.is_empty());
    match rx.try_recv().unwrap() {
        AcpCommand::Prompt { text, images, .. } => {
            assert_eq!(text, "并发插话 [图片 #1]");
            assert_eq!(images.len(), 1);
        }
        _ => panic!("expected flushed prompt"),
    }
}

#[test]
fn cancelled_turn_preserves_queue_and_allows_recall_to_editor() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp".into(),
        None,
        false,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-1".into());
    app.queued_mode = QueuedMode::Queue;

    app.submit_text("运行中任务".into());
    let p1 = match rx.try_recv().unwrap() {
        AcpCommand::Prompt { prompt_id, .. } => prompt_id,
        _ => panic!("expected prompt"),
    };
    app.submit_text("待编辑后续".into());

    // 中断后不应自动发送队列消息
    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: p1,
        stop_reason: "cancelled".into(),
        usage: None,
    });
    assert!(!app.busy);
    assert!(rx.try_recv().is_err());
    assert_eq!(app.queued_messages.len(), 1);

    // 撤回队列消息回到输入框
    assert!(app.recall_last_queued_to_editor());
    assert!(app.queued_messages.is_empty());
    assert_eq!(app.editor.text(), "待编辑后续");
}

#[test]
fn ctrl_s_steers_current_input_or_flushes_queued_head_immediately() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp".into(),
        None,
        false,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-1".into());
    app.queued_mode = QueuedMode::Queue;

    // 1. 发起主回合
    app.submit_text("主任务".into());
    let _p1 = rx.try_recv().unwrap();

    // 2. 先按 Queue 模式排队一条
    app.submit_text("队列第一条".into());
    assert_eq!(app.queued_messages.len(), 1);
    assert!(rx.try_recv().is_err());

    // 3. 输入新内容并按 Ctrl+S，应直接并发插话发出，且不影响原待发队列
    app.editor.insert_str("紧急插话");
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert_eq!(app.in_flight_prompts.len(), 2);
    assert_eq!(app.queued_messages.len(), 1);
    match rx.try_recv().unwrap() {
        AcpCommand::Prompt { text, .. } => assert_eq!(text, "紧急插话"),
        other => panic!("expected steered prompt: {other:?}"),
    }

    // 4. 输入框为空时再按 Ctrl+S，应立即插话发出待发队列首条
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(app.queued_messages.is_empty());
    assert_eq!(app.in_flight_prompts.len(), 3);
    match rx.try_recv().unwrap() {
        AcpCommand::Prompt { text, .. } => assert_eq!(text, "队列第一条"),
        other => panic!("expected flushed head prompt: {other:?}"),
    }
}

/// 【共享服务】【断线回归】前后台断开后保留草稿与未发队列，迟到事件与其他会话完成均不触发重发。
#[test]
fn disconnection_preserves_drafts_and_requires_manual_dispatch() {
    let (tx, mut old) = tokio::sync::mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::shared(tx, true)),
        "/tmp".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.queued_mode = QueuedMode::Queue;
    for id in ["back", "front"] {
        app.transcript.session_id = Some(id.into());
        app.submit_text(format!("sent-{id}"));
        assert!(matches!(old.try_recv(), Ok(AcpCommand::Prompt { .. })));
        app.submit_text(format!("queued-{id}"));
        app.editor.insert_str(&format!("draft-{id}"));
        if id == "back" {
            app.pending_images.push(make_test_image("file"));
            app.park_foreground_session(true);
        }
    }
    let epoch = app.primary_host.epoch;
    app.handle_primary_acp_event(epoch, AcpEvent::Disconnected("lost".into()));
    assert!(app.client.is_none());
    assert!(app.using_shared_worker_service());
    assert!(app.shared_worker_client("front").is_err());
    assert_eq!(app.editor.text(), "draft-front");
    assert_eq!(app.queued_messages.len(), 1);
    assert!(app.in_flight_prompts.is_empty());
    assert!(!app.send_queued_head_immediately());
    app.dispatch_background_queued_prompts();
    let slot = &app.parallel_sessions["back"];
    assert_eq!(slot.editor.text(), "draft-back");
    assert_eq!(slot.queued_messages[0].text, "queued-back");
    assert!(slot.in_flight_prompts.is_empty());
    assert!(old.try_recv().is_err());
    // 1. 模拟用户明确重新订阅，快照不含任何重发指令
    app.park_foreground_session(true);
    let (tx, mut new) = tokio::sync::mpsc::unbounded_channel();
    app.client = Some(BackendHandle::shared(tx, true));
    app.primary_host.offline = false;
    app.switch_or_load_session("back".into());
    assert!(
        matches!(new.try_recv(),Ok(AcpCommand::LoadSession{session_id,..}) if session_id=="back")
    );
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "back".into(),
        config_options: vec![],
        modes: vec![],
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: true,
    });
    assert_eq!(app.editor.text(), "draft-back");
    assert_eq!(app.pending_images.len(), 1);
    assert!(matches!(
        new.try_recv(),
        Ok(AcpCommand::ListSessions { .. })
    ));
    app.handle_primary_acp_event(epoch, AcpEvent::Disconnected("old".into()));
    app.handle_acp_event(AcpEvent::TurnJoined {
        session_id: "back".into(),
        prompt_id: 1 << 62,
    });
    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: 1 << 62,
        stop_reason: "end_turn".into(),
        usage: None,
    });
    app.dispatch_background_queued_prompts();
    assert!(new.try_recv().is_err());
    // 2. 显式发送仅提交当前会话未发消息，不重放断线前结果未知的回合
    assert!(app.send_queued_head_immediately());
    assert!(matches!(new.try_recv(),Ok(AcpCommand::Prompt{text,..}) if text=="queued-back"));
    assert!(new.try_recv().is_err());
    assert_eq!(app.parallel_sessions["front"].queued_messages.len(), 1);
}

/// 【共享服务】【重连冲突】迟到的就绪事件不消费其他会话，重连失败和期间新输入均保留，旧草稿必须手工发送。
#[test]
fn reconnect_rejects_stale_ready_and_preserves_edits() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::shared(tx, true)),
        "/tmp".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("unsaved".into());
    app.editor.insert_str("before");
    app.pending_images.push(make_test_image("file"));
    app.suspend_primary_slots();
    assert!(
        app.build_resume_items()
            .iter()
            .any(|item| item.id == "unsaved" && item.active)
    );
    app.switch_or_load_session("unsaved".into());
    assert!(matches!(rx.try_recv(), Ok(AcpCommand::LoadSession { .. })));
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "other".into(),
        config_options: vec![],
        modes: vec![],
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: true,
    });
    assert!(app.connecting);
    assert_eq!(app.parallel_sessions["unsaved"].editor.text(), "before");
    app.submit_text("during".into());
    app.handle_acp_event(AcpEvent::Error("missing session".into()));
    assert!(app.foreground_detached());
    assert_eq!(app.editor.text(), "during");
    assert_eq!(app.queued_messages[0].text, "before");
    assert_eq!(app.queued_messages[0].images.len(), 1);
    assert!(!app.send_queued_head_immediately());
    assert!(app.shared_worker_client("unsaved").is_err());
    while let Ok(cmd) = rx.try_recv() {
        assert!(matches!(cmd, AcpCommand::ListSessions { .. }));
    }
}
