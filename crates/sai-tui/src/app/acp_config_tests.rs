//! 【TUI ACP 配置】【交互与渲染回归测试】验证 `/acp config` 弹窗编辑入口命令/启动命令、
//! 新增自定义后端、设为默认启动后端、持久化共享 `models.json` 及英文模式零中文泄漏。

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
    type_str(&mut app, "OPENAI_BASE_URL=https://proxy.example/v1; HTTP_PROXY=http://127.0.0.1:7890");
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
