//! 【本地终端】【交互回归】验证快捷键、输入隔离、屏幕回滚和并行会话的终端生命周期。

use super::*;
#[cfg(unix)]
use crossterm::event::Event;

/// 【本地终端】【快捷键】返回字符 ch 对应的 Ctrl 组合键。
fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

/// 【本地终端】【按键编码】验证传统与增强按键、应用光标及多行粘贴，无参数和返回值。
#[test]
fn ctrl_slash_encodings_and_terminal_input() {
    for key in [
        ctrl('/'),
        ctrl('7'),
        ctrl('_'),
        KeyCode::Char('\x1f').into(),
    ] {
        assert!(keys::is_toggle(key));
    }
    assert!(!keys::is_toggle(KeyCode::Char('/').into()));
    assert!(!keys::is_toggle(KeyEvent::new(
        KeyCode::Char('/'),
        KeyModifiers::ALT
    )));
    let mode = TermMode::default();
    assert_eq!(keys::encode(ctrl('c'), mode), b"\x03");
    assert_eq!(keys::encode(ctrl('d'), mode), b"\x04");
    assert_eq!(
        keys::encode(KeyCode::Char('中').into(), mode),
        "中".as_bytes()
    );
    assert_eq!(keys::encode(KeyCode::Up.into(), mode), b"\x1b[A");
    assert_eq!(
        keys::encode(KeyCode::Up.into(), TermMode::APP_CURSOR),
        b"\x1bOA"
    );
    assert_eq!(keys::encode(KeyCode::Tab.into(), mode), b"\t");
    assert_eq!(keys::paste("a\r\nb\n", mode), b"a\rb\r");
    assert_eq!(
        keys::paste("a\nb\x1b[201~", TermMode::BRACKETED_PASTE),
        b"\x1b[200~a\nb[201~\x1b[201~"
    );
}

/// 【本地终端】【启动失败】无效目录必须保留对话和草稿，无参数和返回值。
#[test]
fn invalid_workspace_does_not_fall_back_to_host_directory() {
    let mut app = App::new(None, String::new(), None, false, false);
    app.editor.set_text("草稿");
    app.handle_key(ctrl('/'));
    assert!(app.visible_shell().is_none());
    assert!(app.toast.is_some_and(|(_, error, _)| error));
    assert_eq!(app.editor.text(), "草稿");
}

#[cfg(unix)]
mod pty {
    use super::*;
    use crate::acp::{
        ElicitationField, ElicitationFieldKind, ElicitationRequest, PermissionOption,
        PermissionRequest,
    };
    use crate::app::{ElicitationState, QueuedMessage};
    use crate::clipboard::LoadedImage;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;
    use serde_json::json;
    use unicode_width::UnicodeWidthStr;

    /// 【本地终端】【测试会话】在目录 cwd 创建无后端的首页，返回可直接接收终端事件的应用。
    fn app_at(cwd: &str) -> App {
        let mut app = App::new(None, cwd.into(), None, false, false);
        app.connecting = false;
        app
    }

    /// 【本地终端】【离屏绘制】在 term 内绘制 app，返回跳过宽字符后半格的完整界面文字。
    fn paint(app: &mut App, term: &mut Terminal<TestBackend>) -> String {
        term.draw(|frame| app.render(frame)).unwrap();
        let buffer = term.backend().buffer();
        let mut text = String::new();
        for y in 0..buffer.area.height {
            let mut x = 0;
            while x < buffer.area.width {
                let symbol = buffer[(x, y)].symbol();
                text.push_str(symbol);
                x += symbol.width().max(1) as u16;
            }
            text.push('\n');
        }
        text
    }

    /// 【本地终端】【等待输出】仅在 app 收到终端事件后重绘 term，直到屏幕出现 expected，返回该帧文字。
    async fn output(app: &mut App, term: &mut Terminal<TestBackend>, expected: &str) -> String {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let text = paint(app, term);
                if text.contains(expected) {
                    return text;
                }
                assert!(!app.visible_shell().unwrap().exited(), "{text}");
                app.wait_for_shell(Instant::now() - Duration::from_millis(40))
                    .await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("等待 {expected} 超时\n{}", paint(app, term)))
    }

    /// 【本地终端】【命令输入】将 cmd 作为括号粘贴发往 app 后按回车，无返回值。
    fn command(app: &mut App, cmd: &str) {
        assert!(app.visible_shell().is_some());
        app.handle_terminal_event(&Event::Paste(cmd.into()), false);
        app.handle_terminal_event(&Event::Key(KeyCode::Enter.into()), false);
    }

    /// 【本地终端】【点击切换】向 app 的模式入口发送一次完整左键单击，检查热区文案 label，无返回值。
    fn click_mode(app: &mut App, label: &str) {
        use crossterm::event::MouseButton::Left;
        let hit = app.last_hits.shell_toggle;
        assert_eq!(
            app.last_hits
                .screen_snapshot
                .slice_row_text(hit.y, hit.x, hit.right()),
            label
        );
        for kind in [MouseEventKind::Down(Left), MouseEventKind::Up(Left)] {
            app.handle_terminal_event(
                &Event::Mouse(MouseEvent {
                    kind,
                    column: hit.right() - 1,
                    row: hit.y,
                    modifiers: KeyModifiers::NONE,
                }),
                false,
            );
        }
    }

    /// 【本地终端】【双向切换】无参数，验证首页和生成期间都能点击切换，保留进程、草稿和回合，无返回值。
    #[tokio::test]
    async fn shell_toggle_clicks_preserve_draft_and_reuse_process() {
        let mut app = app_at("/tmp");
        let mut term = Terminal::new(TestBackend::new(94, 28)).unwrap();
        app.editor.set_text("未提交的草稿");
        app.editor.move_left();
        let cursor = app.editor.text_before_cursor().to_owned();
        // 1. 【本地终端】【首页】仅在松开时切换，终端命令不写入对话
        paint(&mut app, &mut term);
        click_mode(&mut app, "Shell");
        command(
            &mut app,
            "export SAI_CLICK_TEST=kept; printf 'ready-%s\\n' now",
        );
        output(&mut app, &mut term, "ready-now").await;
        click_mode(&mut app, "对话");
        assert!(app.visible_shell().is_none());
        assert!(app.transcript.entries.is_empty());
        assert_eq!(app.editor.text_before_cursor(), cursor);
        // 2. 【本地终端】【生成中】切换后复用终端进程，不取消正在进行的对话
        app.transcript.push_user("开始检查".into(), vec![]);
        app.busy = true;
        app.tool_labels = crate::i18n::UiLang::Semantic;
        paint(&mut app, &mut term);
        click_mode(&mut app, "Shell");
        command(&mut app, "printf 'value-%s\\n' \"$SAI_CLICK_TEST\"");
        output(&mut app, &mut term, "value-kept").await;
        click_mode(&mut app, "Chat");
        assert!(app.visible_shell().is_none() && app.busy);
        assert_eq!(app.editor.text(), "未提交的草稿");
        assert_eq!(app.editor.text_before_cursor(), cursor);
    }

    /// 【本地终端】【独立设置】通过斜杠命令切换程序并在真实伪终端检查启动、进程复用、退出和重置。
    #[tokio::test]
    async fn custom_shell_preserves_open_terminal_until_exit() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("sai-shell-{:x}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let mut app = app_at(dir.to_str().unwrap());
        app.primary_host.builtin_launch.models_path = Some(dir.join("models.json"));
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let launcher = dir.join("test shell");
        fs::write(
            &launcher,
            "#!/bin/sh\nexport SAI_PTY_TAG=custom\nexec /bin/sh -i\n",
        )
        .unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(dir.join("agent.json"), r#"{"basePrompt":"keep"}"#).unwrap();

        // 1. 【本地终端】【自定义路径】含空格的路径应作为同一程序传递，错误输入不应覆盖已保存的值
        app.submit_text("/shell agent /bin/sh".into());
        app.submit_text(format!("/shell terminal {}", launcher.display()));
        app.submit_text("/shell terminal /missing/not-a-program".into());
        assert!(app.toast.as_ref().is_some_and(|(_, error, _)| *error));
        let config = app.shell_config();
        assert_eq!(config.agent.as_deref(), Some("/bin/sh"));
        assert_eq!(config.terminal.as_deref(), launcher.to_str());
        app.submit_text("/shell status".into());
        assert!(app.queued_messages.is_empty());
        app.handle_key(ctrl('/'));
        command(&mut app, "printf 'start-%s\\n' \"$SAI_PTY_TAG\"");
        output(&mut app, &mut term, "start-custom").await;

        // 2. 【本地终端】【进程保留】切换配置不能中断后台保留的旧终端，退出后才启用新配置
        app.handle_key(ctrl('/'));
        app.submit_text("/shell terminal /bin/sh".into());
        app.submit_text("/shell agent default".into());
        assert_eq!(app.shell_config().agent, None);
        assert_eq!(app.shell_config().terminal.as_deref(), Some("/bin/sh"));
        app.handle_key(ctrl('/'));
        command(&mut app, "printf 'keep-%s\\n' \"$SAI_PTY_TAG\"");
        output(&mut app, &mut term, "keep-custom").await;
        command(&mut app, "exit");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !app.reap_shell() {
                app.wait_for_shell(Instant::now()).await;
            }
        })
        .await
        .unwrap();
        app.handle_key(ctrl('/'));
        command(&mut app, "printf 'new-%s\\n' \"${SAI_PTY_TAG-unset}\"");
        output(&mut app, &mut term, "new-unset").await;
        app.handle_key(ctrl('/'));
        app.submit_text("/shell terminal default".into());
        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("agent.json")).unwrap()).unwrap();
        assert_eq!(raw, json!({"basePrompt":"keep"}));
        drop(app);
        fs::remove_dir_all(dir).unwrap();
    }

    /// 【本地终端】【输入隔离】验证首页切换、补全、附件、历史、队列、光标与重复按键，无参数和返回值。
    #[tokio::test]
    async fn home_keeps_composer_state_and_commands_out_of_chat() {
        let mut app = app_at("/tmp");
        let mut term = Terminal::new(TestBackend::new(96, 29)).unwrap();
        assert!(!paint(&mut app, &mut term).contains("Ctrl+/ Shell"));
        app.handle_key(KeyCode::Char('/').into());
        assert!(app.active_completion_menu().is_some());
        app.handle_key(ctrl('/'));
        assert!(app.active_completion_menu().is_none());
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            app.handle_key(KeyEvent { kind, ..ctrl('/') });
            assert!(app.visible_shell().is_some());
        }
        app.handle_key(ctrl('7'));
        assert_eq!(app.editor.text(), "/");
        assert!(app.active_completion_menu().is_some());

        // 1. 用包含原子图片、文字和待发消息的输入框切换终端
        app.editor.set_text("keep this draft");
        app.attach_images(vec![LoadedImage {
            mime_type: "image/png".into(),
            base64_data: "AQID".into(),
            path: None,
            byte_len: 3,
        }]);
        app.editor.move_left();
        let draft = app.editor.text().to_owned();
        let before = app.editor.text_before_cursor().to_owned();
        app.queued_messages.push_back(QueuedMessage {
            text: "queued".into(),
            images: vec![],
            already_displayed: false,
            from_user: true,
        });
        app.handle_key(KeyCode::Char('\x1f').into());
        command(&mut app, "printf '\\033[32m终端%s\\033[0m\\n' 42");
        let text = output(&mut app, &mut term, "终端42").await;
        assert!(text.contains(" Shell ") && text.contains("Ctrl+/"));
        assert!(!text.contains("keep this draft"));
        assert!(
            term.backend()
                .buffer()
                .content
                .iter()
                .any(|cell| cell.symbol() == "终" && cell.fg == Color::Indexed(2))
        );
        assert!(app.last_hits.composer_images.is_empty());
        assert!(app.last_hits.cursor_pos.is_some());
        app.handle_terminal_event(&Event::FocusLost, false);
        paint(&mut app, &mut term);
        assert!(app.last_hits.cursor_pos.is_none());

        // 2. 恢复原草稿，确认执行命令未插入消息或写入对话历史
        app.handle_terminal_event(&Event::Key(ctrl('/')), false);
        assert_eq!(app.editor.text(), draft);
        assert_eq!(app.editor.text_before_cursor(), before);
        assert_eq!(app.pending_images[0].image.base64_data, "AQID");
        assert_eq!(app.queued_messages.len(), 1);
        assert_eq!(app.queued_messages[0].text, "queued");
        assert!(app.editor.history_texts().is_empty());
        assert!(app.transcript.entries.is_empty());
        assert!(paint(&mut app, &mut term).contains("keep this draft"));
    }

    /// 【本地终端】【持续交互】验证会话工作目录、终端变量、进程中断与退出后重新打开，无参数和返回值。
    #[tokio::test]
    async fn processes_follow_sessions_and_exit_restores_chat() {
        let mut app = app_at("/");
        let mut term = Terminal::new(TestBackend::new(100, 33)).unwrap();
        app.transcript.session_id = Some("first".into());
        app.editor.set_text("first draft");
        app.handle_key(ctrl('/'));
        command(
            &mut app,
            "cd tmp && export DEMO_STATE=first && printf 'A=%s\\n' \"$PWD\"",
        );
        output(&mut app, &mut term, "A=/tmp").await;
        app.handle_key(ctrl('/'));
        app.open_new_parallel_session("/".into());
        app.transcript.session_id = Some("second".into());
        app.connecting = false;
        assert!(app.shell.is_none());
        app.handle_key(ctrl('/'));
        command(
            &mut app,
            "printf 'B=%s:%s\\n' \"$PWD\" \"${DEMO_STATE-unset}\"",
        );
        output(&mut app, &mut term, "B=/:unset").await;
        app.switch_or_load_session("first".into());
        assert!(app.visible_shell().is_none());
        app.handle_key(ctrl('/'));
        command(&mut app, "printf 'back=%s:%s\\n' \"$PWD\" \"$DEMO_STATE\"");
        output(&mut app, &mut term, "back=/tmp:first").await;

        // 1. 用前台命令自己的就绪输出确认中断时机
        command(&mut app, "sh -c 'printf ready-%s\\\\n now; exec sleep 20'");
        output(&mut app, &mut term, "ready-now").await;
        app.handle_key(ctrl('c'));
        command(&mut app, "printf 'after-%s\\n' signal");
        output(&mut app, &mut term, "after-signal").await;
        assert!(!app.should_quit);
        // 2. 退出后应恢复原草稿，再次打开从工作区根目录开始
        command(&mut app, "exit");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !app.reap_shell() {
                app.wait_for_shell(Instant::now()).await;
            }
        })
        .await
        .unwrap();
        assert!(app.shell.is_none());
        assert_eq!(app.editor.text(), "first draft");
        app.handle_key(ctrl('/'));
        command(
            &mut app,
            "printf 'new=%s:%s\\n' \"$PWD\" \"${DEMO_STATE-unset}\"",
        );
        output(&mut app, &mut term, "new=/:unset").await;
    }

    /// 【本地终端】【回滚与缩放】验证窄屏对话区的滚轮、翻页、光标与终端实际尺寸，无参数和返回值。
    #[tokio::test]
    async fn chat_scroll_and_resize_stay_inside_input_area() {
        let mut app = App::new(None, "/tmp".into(), None, false, true);
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        assert!(!paint(&mut app, &mut term).contains("Ctrl+/ Shell"));
        app.editor.set_text("draft");
        assert!(!paint(&mut app, &mut term).contains("Ctrl+/ Shell"));
        app.handle_key(ctrl('/'));
        paint(&mut app, &mut term);
        command(
            &mut app,
            "i=0; while [ $i -lt 91 ]; do echo line-$i; i=$((i+1)); done",
        );
        let text = output(&mut app, &mut term, "line-90").await;
        assert!(!text.contains("Ctrl+T"));
        let input = app.last_hits.input_area;
        let column = input.right() - 2;
        let bar = |term: &Terminal<TestBackend>| {
            (input.y + 1..input.bottom() - 1)
                .map(|y| term.backend().buffer()[(column, y)].symbol())
                .collect::<String>()
        };
        let bottom = bar(&term);
        assert!(
            bottom.contains('│') && bottom.ends_with('┃'),
            "缺少终端回滚条 {bottom:?}\n{text}"
        );
        assert_eq!(app.last_hits.input_text_area.right(), column);
        app.handle_terminal_event(&Event::FocusLost, false);
        paint(&mut app, &mut term);
        assert!(
            term.backend().buffer()[(column, input.y + 1)]
                .modifier
                .contains(ratatui::style::Modifier::DIM)
        );
        app.handle_terminal_event(&Event::FocusGained, false);
        let scroll = app.scroll;
        let area = app.last_hits.input_text_area;
        app.handle_mouse(MouseEvent {
            column: area.x,
            row: area.y,
            kind: MouseEventKind::ScrollUp,
            modifiers: KeyModifiers::NONE,
        });
        paint(&mut app, &mut term);
        assert_eq!(app.scroll, scroll);
        assert!(app.last_hits.cursor_pos.is_none());
        app.handle_key(KeyCode::PageUp.into());
        let page = paint(&mut app, &mut term);
        assert_ne!(bar(&term), bottom, "翻页后滑块应上移");
        assert!(!page.contains("line-90"));
        assert!(page.contains("line-78"));
        let mut narrow = Terminal::new(TestBackend::new(38, 16)).unwrap();
        let text = paint(&mut app, &mut narrow);
        assert!(text.contains("Ctrl+/"));
        let area = app.last_hits.input_text_area;
        command(&mut app, "stty size");
        output(
            &mut app,
            &mut narrow,
            &format!("{} {}", area.height, area.width),
        )
        .await;
        assert!(app.last_hits.cursor_pos.is_some());
    }

    /// 【本地终端】【鼠标回滚】无参数，验证真实终端的轨道点击、越界拖动和模式切换，无返回值。
    #[tokio::test]
    async fn input_scrollbar_moves_shell_history_only() {
        use MouseEventKind::{Down, Drag, Up};
        use crossterm::event::MouseButton::Left;

        let mut app = app_at("/tmp");
        let mut term = Terminal::new(TestBackend::new(92, 27)).unwrap();
        let draft = "keep draft\n".repeat(18);
        app.editor.set_text(&draft);
        paint(&mut app, &mut term);
        app.handle_key(ctrl('/'));
        paint(&mut app, &mut term);
        command(
            &mut app,
            "i=0; while [ $i -lt 80 ]; do echo task-$i; i=$((i+1)); done",
        );
        output(&mut app, &mut term, "task-79").await;
        let text = app.last_hits.input_text_area;
        let body = (app.scroll, app.auto_follow);
        let event = |kind, column, row| {
            Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        // 1. 顶部按下即可看到最早输出，拖到底部恢复最新输出和 Shell 光标
        assert!(app.handle_terminal_event(&event(Down(Left), text.right(), text.y), false));
        let first = paint(&mut app, &mut term);
        assert!(first.contains("task-0"), "{first}");
        assert!(!first.contains("task-79"));
        assert!(app.last_hits.cursor_pos.is_none());
        assert!(app.selection.is_none());
        assert!(app.handle_terminal_event(&event(Drag(Left), 0, text.bottom() + 1), false));
        assert!(paint(&mut app, &mut term).contains("task-79"));
        assert!(app.handle_terminal_event(&event(Up(Left), 0, text.bottom() + 1), false));
        assert!(paint(&mut app, &mut term).contains("task-79"));
        assert!(app.last_hits.cursor_pos.is_some());
        assert_eq!((app.scroll, app.auto_follow), body);
        assert_eq!(app.editor.text_before_cursor(), draft);

        // 2. 重新抓取滑块回到顶部，切回草稿后不再处理旧拖动
        assert!(
            app.handle_terminal_event(&event(Down(Left), text.right(), text.bottom() - 1), false)
        );
        assert!(app.handle_terminal_event(&event(Drag(Left), text.x, 0), false));
        assert!(paint(&mut app, &mut term).contains("task-0"));
        app.handle_key(ctrl('/'));
        paint(&mut app, &mut term);
        app.handle_terminal_event(&event(Drag(Left), text.x, 0), false);
        paint(&mut app, &mut term);
        assert!(app.last_hits.cursor_pos.is_some());
        assert_eq!(app.editor.text_before_cursor(), draft);
    }

    /// 【本地终端】【浮层优先级】验证帮助、审批和提问期间的输入不会进入终端或对话，无参数和返回值。
    #[tokio::test]
    async fn overlays_keep_priority_over_shell() {
        let mut app = app_at("/tmp");
        app.editor.set_text("untouched");
        app.handle_key(ctrl('/'));
        app.open_help_picker();
        assert!(
            app.picker
                .as_ref()
                .unwrap()
                .items
                .iter()
                .any(|i| i.label.contains("Ctrl+/"))
        );
        app.handle_key(ctrl('/'));
        app.handle_paste("picker-text".into());
        app.handle_key(KeyCode::Esc.into());
        assert!(app.visible_shell().is_some());
        app.permission = Some((
            PermissionRequest {
                rpc_id: json!(1),
                session_id: "session".into(),
                tool_call_id: "tool".into(),
                title: "test".into(),
                kind: "execute".into(),
                raw_input: None,
                options: vec![PermissionOption {
                    option_id: "allow".into(),
                    name: "允许".into(),
                    kind: "allow_once".into(),
                }],
                audit_escalation: None,
            },
            0,
        ));
        app.handle_key(ctrl('/'));
        app.handle_paste("permission-text".into());
        assert!(app.visible_shell().is_none());
        app.permission = None;
        app.elicitation = Some(ElicitationState::new(ElicitationRequest {
            rpc_id: json!(2),
            session_id: "session".into(),
            elicitation_id: "question".into(),
            mode: "form".into(),
            message: "test".into(),
            url: None,
            fields: vec![ElicitationField {
                key: "input".into(),
                title: "题目".into(),
                description: String::new(),
                required: true,
                kind: ElicitationFieldKind::Text {
                    default: String::new(),
                },
                other_key: None,
                other_title: String::new(),
            }],
        }));
        app.handle_key(KeyCode::Char('z').into());
        assert_eq!(app.elicitation.as_ref().unwrap().answers[0].text, "z");
        app.handle_paste("question-text".into());
        assert_eq!(
            app.elicitation.as_ref().unwrap().answers[0].text,
            "zquestion-text"
        );
        app.elicitation = None;
        assert_eq!(app.editor.text(), "untouched");
        let mut term = Terminal::new(TestBackend::new(95, 32)).unwrap();
        command(&mut app, "printf 'output-%s\\n' only");
        let text = output(&mut app, &mut term, "output-only").await;
        assert!(!text.contains("-text"));
    }
}
