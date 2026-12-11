//! 【TUI ACP 配置】【交互与渲染回归测试】验证 `/acp config` 弹窗编辑入口命令/启动命令、
//! 新增自定义后端、设为默认启动后端、持久化共享 `acp.json` 及英文模式零中文泄漏。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::acp::resolve_acp_spec_with_config;
use crate::app::App;
use crate::app::acp_config_modal::{ACP_PICKER_OPEN_CONFIG_ID, AcpConfigFocus};
use crate::kernel::config_store::load_acp_config;
use crate::ui::rows::ToolLabelStyle;

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn press_ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

fn type_str(app: &mut App, s: &str) {
    for ch in s.chars() {
        app.handle_key(press(KeyCode::Char(ch)));
    }
}

fn render_to_string(app: &mut App, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

#[test]
fn acp_config_modal_edits_entry_launch_adds_custom_and_persists() {
    let tmp = std::env::temp_dir().join(format!(
        "sai-tui-acp-modal-test-{}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);

    let mut app = App::new(None, ".".into(), None, false, true);
    app.open_acp_config_modal_with_path(Some(tmp.clone()));
    assert!(app.acp_config_modal.is_some());

    // 1. 列表默认定位在 agy，向下切换至 codex，进入入口命令与启动命令编辑并保存
    app.handle_key(press(KeyCode::Down));
    assert_eq!(
        app.acp_config_modal.as_ref().unwrap().current_backend_id(),
        "codex"
    );
    app.handle_key(press(KeyCode::Enter));
    assert_eq!(
        app.acp_config_modal.as_ref().unwrap().focused,
        AcpConfigFocus::EntryField
    );
    app.handle_key(press_ctrl('u'));
    type_str(&mut app, "npx");
    app.handle_key(press(KeyCode::Tab));
    assert_eq!(
        app.acp_config_modal.as_ref().unwrap().focused,
        AcpConfigFocus::LaunchField
    );
    app.handle_key(press_ctrl('u'));
    type_str(&mut app, "-y @agentclientprotocol/codex-acp");
    app.handle_key(press(KeyCode::Tab));
    assert_eq!(
        app.acp_config_modal.as_ref().unwrap().focused,
        AcpConfigFocus::EnvField
    );
    app.handle_key(press_ctrl('u'));
    type_str(
        &mut app,
        "OPENAI_BASE_URL=https://proxy.example/v1; HTTP_PROXY=http://127.0.0.1:7890",
    );
    app.handle_key(press(KeyCode::Enter));

    let saved = load_acp_config(Some(&tmp));
    let resolved = resolve_acp_spec_with_config(Some("codex"), "builtin", &saved);
    assert_eq!(resolved.program, "npx");
    assert_eq!(resolved.args, vec!["-y", "@agentclientprotocol/codex-acp"]);
    assert_eq!(
        resolved.env,
        vec![
            ("HTTP_PROXY".into(), "http://127.0.0.1:7890".into()),
            ("OPENAI_BASE_URL".into(), "https://proxy.example/v1".into()),
        ]
    );

    // 2. 新增自定义 ACP 后端（含环境变量）并设为默认启动后端
    app.acp_config_modal.as_mut().unwrap().begin_add_custom();
    type_str(&mut app, "kimi");
    app.handle_key(press(KeyCode::Tab));
    type_str(&mut app, "Kimi ACP");
    app.handle_key(press(KeyCode::Tab));
    type_str(&mut app, "/usr/local/bin/kimi");
    app.handle_key(press(KeyCode::Tab));
    type_str(&mut app, "acp --stdio");
    app.handle_key(press(KeyCode::Tab));
    type_str(&mut app, "KIMI_API_KEY=sk-kimi");
    app.handle_key(press_ctrl('d'));

    let saved2 = load_acp_config(Some(&tmp));
    assert_eq!(saved2.effective_default_backend(), "kimi");
    let kimi = resolve_acp_spec_with_config(None, "", &saved2);
    assert_eq!(kimi.label, "kimi");
    assert_eq!(kimi.program, "/usr/local/bin/kimi");
    assert_eq!(kimi.args, vec!["acp", "--stdio"]);
    assert_eq!(kimi.env, vec![("KIMI_API_KEY".into(), "sk-kimi".into())]);

    // 3. 删除自定义后端后默认后端安全回退为 builtin
    app.handle_key(press_ctrl('r'));
    let saved3 = load_acp_config(Some(&tmp));
    assert_eq!(saved3.effective_default_backend(), "builtin");
    assert!(saved3.find_entry("kimi").is_none());

    let _ = std::fs::remove_file(&tmp);
}

/// 【TUI ACP 配置】【入口保存回归】验证从选择器编辑命令后能够保存，并在重新打开时恢复
#[test]
fn acp_picker_edit_saves_commands_without_switching_backend() {
    let tmp = std::env::temp_dir().join(format!(
        "sai-tui-acp-picker-edit-{}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let mut app = App::new(None, ".".into(), None, false, false);

    // 1. 从选择器进入所选后端，使用隔离路径验证完整编辑保存流程
    app.submit_text("/acp".into());
    type_str(&mut app, "codex");
    app.handle_key(press(KeyCode::Tab));
    app.acp_config_modal.as_mut().unwrap().models_path = Some(tmp.clone());
    app.handle_key(press_ctrl('u'));
    app.handle_paste("/opt/custom-acp".into());
    app.handle_key(press(KeyCode::Tab));
    app.handle_key(press_ctrl('u'));
    type_str(&mut app, "--stdio");
    app.handle_key(press(KeyCode::Tab));
    app.handle_key(press_ctrl('u'));
    app.handle_paste("ACP_TEST=enabled\nHTTP_PROXY=http://127.0.0.1:7890".into());
    app.handle_key(press_ctrl('s'));
    app.handle_key(press(KeyCode::Esc));

    // 2. 重新打开共享配置，检查命令与环境变量持久化且主后端未发生切换
    app.open_acp_config_modal_with_path(Some(tmp.clone()));
    app.acp_config_modal
        .as_mut()
        .unwrap()
        .rebuild_items(Some("codex"));
    let modal = app.acp_config_modal.as_ref().unwrap();
    assert_eq!(modal.entry_input.text(), "/opt/custom-acp");
    assert_eq!(modal.launch_input.text(), "--stdio");
    let resolved = resolve_acp_spec_with_config(Some("codex"), "builtin", &modal.config);
    assert_eq!(
        resolved.env,
        vec![
            ("ACP_TEST".into(), "enabled".into()),
            ("HTTP_PROXY".into(), "http://127.0.0.1:7890".into()),
        ]
    );
    assert_eq!(app.primary_host.epoch, 0);

    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn acp_picker_contains_config_entry_and_english_modal_has_zero_cjk() {
    let mut app = App::new(None, ".".into(), None, false, false);
    app.tool_labels = ToolLabelStyle::Semantic;

    // 1. `/acp` 选择器包含跳转配置项且英文模式下无中文残留
    app.submit_text("/acp".into());
    let picker = app.picker.as_ref().expect("/acp 应打开后端选择器");
    assert!(
        picker
            .items
            .iter()
            .any(|it| it.id == ACP_PICKER_OPEN_CONFIG_ID)
    );
    let picker_screen = render_to_string(&mut app, 100, 30);
    assert!(
        !has_cjk(&picker_screen),
        "English /acp picker leaked CJK:\n{picker_screen}"
    );
    assert!(picker_screen.contains("Tab Edit"));

    // 2. `/acp config` 英文渲染无中文残留，且窄屏渲染不越界
    app.submit_text("/acp config".into());
    assert!(app.acp_config_modal.is_some());
    let wide_screen = render_to_string(&mut app, 100, 28);
    assert!(
        !has_cjk(&wide_screen),
        "English /acp config modal leaked CJK:\n{wide_screen}"
    );
    assert!(wide_screen.contains("ACP Entry Command"));
    assert!(wide_screen.contains("ACP Launch Command"));
    assert!(wide_screen.contains("Environment Variables"));

    let narrow_screen = render_to_string(&mut app, 44, 16);
    assert!(!narrow_screen.is_empty());
}

/// 【TUI ACP 配置】【编辑入口回归】验证所选后端可通过 Tab 或右方向键进入编辑，且不触发后端切换
#[test]
fn acp_picker_opens_selected_backend_for_editing() {
    for code in [KeyCode::Tab, KeyCode::Right] {
        let mut app = App::new(None, ".".into(), None, false, false);
        app.submit_text("/acp".into());
        type_str(&mut app, "codex");
        assert_eq!(
            app.picker.as_ref().unwrap().selected_item().unwrap().id,
            "codex"
        );

        app.handle_key(press(code));

        assert!(app.picker.is_none(), "编辑入口应关闭后端选择器：{code:?}");
        let modal = app.acp_config_modal.as_ref().expect("应打开 ACP 配置表单");
        assert_eq!(modal.current_backend_id(), "codex");
        assert_eq!(modal.focused, AcpConfigFocus::EntryField);
        assert!(app.toast.is_none(), "编辑配置不应尝试启动后端");
    }
}

/// 【TUI ACP 配置】【紧凑布局回归】验证常见终端与窄终端中每个聚焦字段均具有可见输入热区
#[test]
fn acp_config_focused_fields_remain_visible_in_compact_terminals() {
    for (width, height) in [(80, 24), (60, 16), (44, 16), (44, 12)] {
        let mut app = App::new(None, ".".into(), None, false, false);
        app.open_acp_config_modal_with_path(None);
        app.handle_key(press(KeyCode::Tab));

        // 1. 按实际键盘焦点顺序检查字段，状态提示出现时仍须保留聚焦输入框
        for focus in [
            AcpConfigFocus::LabelField,
            AcpConfigFocus::EntryField,
            AcpConfigFocus::LaunchField,
            AcpConfigFocus::EnvField,
        ] {
            assert_eq!(app.acp_config_modal.as_ref().unwrap().focused, focus);
            for note in [None, Some(("Invalid configuration".into(), true))] {
                app.acp_config_modal.as_mut().unwrap().status_note = note;
                render_to_string(&mut app, width, height);
                let hits = &app.last_hits.overlay.acp_config;
                assert!(
                    hits.field_boxes.iter().any(|(rect, field)| {
                        *field == focus
                            && rect.width > 0
                            && rect.height > 0
                            && rect.right() < hits.popup.right()
                            && rect.bottom() < hits.popup.bottom()
                    }),
                    "{width}x{height} 终端未显示聚焦字段 {focus:?}"
                );
                let (cx, cy) = app.last_hits.cursor_pos.expect("聚焦字段必须显示光标");
                assert!(hits.field_boxes.iter().any(|(rect, field)| {
                    *field == focus && cx >= rect.x && cx < rect.right() && cy == rect.y
                }));
            }
            app.handle_key(press(KeyCode::Tab));
        }

        // 2. 新增后端时 ID 输入框也必须可见
        app.acp_config_modal.as_mut().unwrap().begin_add_custom();
        render_to_string(&mut app, width, height);
        assert!(
            app.last_hits
                .overlay
                .acp_config
                .field_boxes
                .iter()
                .any(|(_, focus)| *focus == AcpConfigFocus::IdField)
        );
    }
}

/// 【TUI ACP 配置】【长命令回归】验证聚焦输入框随光标显示长命令末尾与开头
#[test]
fn acp_config_long_command_scrolls_with_cursor() {
    let mut app = App::new(None, ".".into(), None, false, false);
    app.open_acp_config_modal_with_path(None);
    app.handle_key(press(KeyCode::Enter));
    app.handle_key(press_ctrl('u'));
    type_str(
        &mut app,
        "/opt/配置/custom-acp/very-long-directory/another-directory/acp-tail",
    );

    let screen = render_to_string(&mut app, 44, 16);
    assert!(
        screen.contains("acp-tail"),
        "应显示光标所在命令末尾：\n{screen}"
    );
    let (cx, cy) = app.last_hits.cursor_pos.expect("聚焦输入框应有光标");
    let field = app
        .last_hits
        .overlay
        .acp_config
        .field_boxes
        .iter()
        .find(|(_, focus)| *focus == AcpConfigFocus::EntryField)
        .unwrap()
        .0;
    assert!(cx >= field.x && cx < field.right() && cy == field.y);

    app.handle_key(press(KeyCode::Home));
    let screen = render_to_string(&mut app, 44, 16);
    assert!(
        screen.contains("/opt/") && screen.contains("/custom-acp/"),
        "Home 应显示命令开头：\n{screen}"
    );
    assert_eq!(app.last_hits.cursor_pos, Some((field.x + 2, field.y)));
}
