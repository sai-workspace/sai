//! 【输入预测】【终端回归】复用真实事件、按键和输入框布局，验证提示与草稿彼此隔离。

use super::*;
use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::app::connect::test_support::draw;
use crate::backend::BackendHandle;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;

/// 【输入预测】【模拟回合】创建已收到正文完成事件的 app 与命令接收端，无参数。
fn completed() -> (App, mpsc::UnboundedReceiver<AcpCommand>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("chat".into());
    app.transcript.begin_turn();
    app.transcript.push_user("检查代码".into(), vec![]);
    app.transcript.append_assistant("检查完成");
    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: 42,
        stop_reason: "end_turn".into(),
        usage: None,
    });
    (app, rx)
}

/// 【输入预测】【模拟推送】向 app 发送会话 sid 与编号 id 对应的 text，无返回值。
fn send(app: &mut App, sid: &str, id: u64, text: &str) {
    app.handle_acp_event(AcpEvent::Update {
        session_id: sid.into(),
        update: SessionUpdate::InputPrediction {
            prompt_id: id,
            text: text.into(),
        },
    });
}

/// 【输入预测】【模拟按键】将 code 作为普通按键交给 app 分发，无返回值。
fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

/// 【输入预测】【预览与接受】无参数，验证预览不修改草稿或历史，窄屏裁剪不影响 Tab 接受全文，无返回值。
#[test]
fn prediction_renders_on_narrow_screens_and_tab_only_edits() {
    let (mut app, mut rx) = completed();
    let count = app.transcript.entries.len();
    let text = "请补充一组覆盖空输入和异常路径的测试";
    send(&mut app, "chat", 42, text);
    assert!(app.editor.is_empty());
    for width in [24, 32, 48, 100] {
        let screen = draw(&mut app, width, 26);
        assert!(
            screen.contains("请补充") && screen.contains("Tab"),
            "{screen}"
        );
    }
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::CONTROL));
    assert!(app.editor.is_empty());
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.editor.text_before_cursor(), text);
    assert!(app.transcript.input_prediction().is_none());
    assert_eq!(app.transcript.entries.len(), count);
    assert!(rx.try_recv().is_err());
    press(&mut app, KeyCode::Char('。'));
    assert!(app.editor.text().ends_with('。'));
}

/// 【输入预测】【过期与草稿】无参数，验证旧会话、旧回合、输入后删除和 Esc 均不能重新激活候选，无返回值。
#[test]
fn prediction_rejects_stale_and_dismissed_results() {
    let (mut app, _) = completed();
    for (sid, id) in [("other", 42), ("", 42), ("chat", 41)] {
        send(&mut app, sid, id, "旧结果");
        assert!(app.transcript.input_prediction().is_none());
    }
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Backspace);
    send(&mut app, "chat", 42, "迟到");
    assert!(app.transcript.input_prediction().is_none());
    let (mut app, _) = completed();
    send(&mut app, "chat", 42, "新建议");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Tab);
    assert!(app.editor.is_empty());
    assert!(app.transcript.input_prediction().is_none());
}

/// 【输入预测】【优先级】无参数，检查粘贴、斜杠补全和新回合优先于预测，无返回值。
#[test]
fn prediction_yields_to_paste_completion_and_new_turns() {
    let (mut app, _) = completed();
    send(&mut app, "chat", 42, "旧建议");
    app.handle_paste("/pred".into());
    assert!(app.transcript.input_prediction().is_none());
    press(&mut app, KeyCode::Tab);
    assert!(app.editor.text().starts_with("/predict"));
    let (mut app, _) = completed();
    app.transcript.begin_turn();
    send(&mut app, "chat", 42, "旧建议");
    assert!(app.transcript.input_prediction().is_none());
}

/// 【输入预测】【后台回合】无参数，验证建议只跟随原会话，且不更新活动时间和未读标记，无返回值。
#[test]
fn prediction_is_kept_with_the_parked_session() {
    let (mut app, _) = completed();
    app.park_foreground_session(true);
    app.transcript.session_id = Some("other".into());
    let activity = app.parallel_sessions["chat"].last_activity_at;
    send(&mut app, "chat", 42, "下一步");
    assert!(app.transcript.input_prediction().is_none());
    assert_eq!(app.parallel_sessions["chat"].last_activity_at, activity);
    assert!(!app.parallel_sessions["chat"].has_unread_done);
    app.switch_or_load_session("chat".into());
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.editor.text(), "下一步");
}

/// 【输入预测】【设置入口】无参数，验证选择器和命令应用同一份设置，切换后仅通知内核重载，无返回值。
#[test]
fn prediction_picker_persists_and_reloads() {
    let root = std::env::temp_dir().join(format!("sai-prediction-{:x}", rand::random::<u64>()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("models.json");
    std::fs::write(
        &path,
        r#"{"providers":{"relay":{"baseUrl":"http://localhost:1","models":[{"id":"mini"}]}}}"#,
    )
    .unwrap();
    let (mut app, mut rx) = completed();
    app.primary_host.builtin_launch.models_path = Some(path.clone());
    app.submit_text("/predict".into());
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.kind, PickerKind::Prediction);
    assert_eq!(picker.items.len(), 3);
    assert_eq!(picker.selected_item().unwrap().id, "auto");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(rx.try_recv(), Ok(AcpCommand::SetConfigOption { config_id, .. }) if config_id == "__reload_prediction__")
    );
    for (cmd, selected) in [
        ("", "relay/mini"),
        ("off", "off"),
        ("on", "relay/mini"),
        ("auto", "auto"),
    ] {
        if !cmd.is_empty() {
            app.submit_text(format!("/predict {cmd}"));
        }
        let menu = PredictionMenu::load(&path, &app.primary_host.builtin_launch).unwrap();
        assert_eq!(menu.config.selected(), selected);
    }
    std::fs::remove_dir_all(root).unwrap();
}
