//! 【终端】【退出测试】覆盖 Bot 控制中心、常驻对话和后台普通会话。

use super::App;
use crate::personal::daemon_attach::CachedBotEntry;
use crate::ui::overlay::PickerKind;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// 【终端】【测试按键】将带 Ctrl 修饰的字符 key 发送给 app，无返回值。
fn ctrl(app: &mut App, key: char) {
    app.handle_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL));
}

/// 【终端】【退出测试】无参数，验证忙碌 Bot 的草稿保留与退出时的目标去重，无返回值。
#[test]
fn busy_bot_ctrl_c_keeps_the_draft_and_does_not_cancel_the_turn() {
    let mut app = App::new(None, "/tmp".into(), None, true, true);
    app.active_bot = Some(("chief".into(), "Chief".into()));
    app.active_backend_id = 1;
    app.busy = true;
    app.editor.set_text("草稿");
    app.personal_live.cached_bots.push(CachedBotEntry {
        bot_id: "chief".into(),
        name: "Chief".into(),
        online: true,
        active_workers: 0,
    });
    ctrl(&mut app, 'c');
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.kind, PickerKind::Quit);
    assert_eq!(picker.items.len(), 3);
    assert_eq!(picker.selected_item().unwrap().id, "leave");
    app.handle_paste("不能穿透弹窗".into());
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.picker.is_none() && !app.should_quit && app.busy);
    assert_eq!(app.editor.text(), "草稿");
    app.handle_key(KeyEvent::new(KeyCode::Char('\x03'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.should_quit);
}

/// 【终端】【退出测试】无参数，验证后台普通会话未结束时各入口均需确认，无返回值。
#[test]
fn running_local_session_protects_all_exit_paths() {
    let mut app = App::new(None, "/tmp".into(), None, true, true);
    app.busy = true;
    app.park_foreground_session(true);
    app.clear_foreground_for_new_load(None, "/tmp".into());
    app.connecting = false;
    for key in ["ctrl-c", "ctrl-d", "/quit", "/exit", "/q"] {
        match key {
            "ctrl-c" => {
                ctrl(&mut app, 'c');
                ctrl(&mut app, 'c');
            }
            "ctrl-d" => ctrl(&mut app, 'd'),
            cmd => app.submit_text(cmd.into()),
        }
        assert!(!app.should_quit);
        let picker = app.picker.as_ref().unwrap();
        assert_eq!(picker.kind, PickerKind::Quit);
        assert_eq!(picker.selected_item().unwrap().id, "cancel");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    }
    app.submit_text("/quit".into());
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.should_quit);
}

/// 【终端】【退出测试】无参数，验证本地绑定不会生成停止守护进程 Bot 的选项，无返回值。
#[test]
fn local_bot_is_not_a_daemon_target() {
    let mut app = App::new(None, "/tmp".into(), None, true, true);
    app.active_bot = Some(("local".into(), "Local".into()));
    ctrl(&mut app, 'c');
    assert!(
        app.picker
            .as_ref()
            .unwrap()
            .items
            .iter()
            .all(|item| !item.id.starts_with("stop:"))
    );
}

/// 【终端】【退出测试】无参数，验证停止超时不会误退出，终端仍可接收输入，无返回值。
#[test]
fn failure_to_stop_keeps_the_terminal_open() {
    let mut app = App::new(None, "/tmp".into(), None, true, true);
    app.stopping_bot = true;
    app.finish_bot_quit(false);
    assert!(!app.should_quit);
    assert!(app.toast.as_ref().unwrap().1);
    app.handle_paste("继续编辑".into());
    assert_eq!(app.editor.text(), "继续编辑");
}
