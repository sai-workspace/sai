//! 【模型请求】【终端回归】从真实向导按键和鼠标验证保存、清空与请求隔离。

use super::*;
use crate::i18n::UiLang;
use crate::kernel::config_store::read_models_file;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};

/// 【模型请求】【按键】将 code 作为普通按键发送给 app，无返回值。
fn key(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

/// 【模型请求】【渲染】按宽度 width 和高度 height 绘制 app，返回可见文本并更新鼠标命中区域。
fn draw(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    use unicode_width::UnicodeWidthStr;
    let buffer = term.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        let mut x = 0;
        while x < width {
            let symbol = buffer[(x, y)].symbol();
            out.push_str(symbol);
            x += symbol.width().max(1) as u16;
        }
        out.push('\n');
    }
    out
}

/// 【模型请求】【测试目录】无参数，返回配置隔离的应用和临时路径。
fn fixture() -> (App, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("sai-request-tui-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("models.json");
    std::fs::write(&path,r#"{"defaultProvider":"demo","defaultModel":"b","providers":{"demo":{"headers":{"X-Id":"private"},"maxRetries":2,"models":[{"id":"a"},{"id":"b"}]}}}"#).unwrap();
    let mut app = App::new(None, dir.to_string_lossy().into_owned(), None, true, true);
    app.primary_host.builtin_launch.models_path = Some(path.clone());
    app.tool_labels = UiLang::Zh;
    app.open_connect_modal("");
    (app, path)
}

#[test]
fn offline_request_settings_mouse_keyboard_and_reload() {
    let (mut app, path) = fixture();
    let original = std::fs::read(&path).unwrap();
    // 1. 【模型请求】【独立编辑】从真实命中区域打开供应商请求页，取消不修改文件
    let view = draw(&mut app, 96, 20);
    assert!(view.contains("F4 请求"), "{view}");
    let rect = app
        .last_hits
        .overlay
        .connect_modal
        .footer_actions
        .iter()
        .find(|(_, a)| *a == crate::ui::OverlayFooterAction::EditRequest)
        .unwrap()
        .0;
    app.handle_connect_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: rect.x + 1,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    });
    key(&mut app, KeyCode::Enter);
    let view = draw(&mut app, 36, 8);
    assert!(
        view.contains("供应商请求") && !view.contains("private"),
        "{view}"
    );
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    assert!(draw(&mut app, 72, 10).contains("private"));
    key(&mut app, KeyCode::Esc);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    // 2. 【模型请求】【输入校验】只编辑模型 a，错误定位到请求体并保留其余字段
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    assert!(draw(&mut app, 40, 8).contains("模型请求 · a"));
    app.handle_paste(r#"{"X-Only":"a"}"#.into());
    key(&mut app, KeyCode::Tab);
    app.handle_paste("[]".into());
    key(&mut app, KeyCode::Enter);
    assert!(draw(&mut app, 56, 7).contains("JSON 对象"));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    app.handle_paste("{\n  \"temperature\":0.4\n}".into());
    key(&mut app, KeyCode::Tab);
    app.handle_paste("60".into());
    key(&mut app, KeyCode::Tab);
    app.handle_paste("0".into());
    assert!(draw(&mut app, 24, 5).contains("重试次数"));
    key(&mut app, KeyCode::Enter);
    let file = read_models_file(&path).unwrap();
    assert_eq!(file.default_model.as_deref(), Some("b"));
    let provider = &file.providers["demo"];
    assert_eq!(provider.request.headers["X-Id"], "private");
    assert_eq!(provider.models[0].request.max_retries, Some(0));
    assert_eq!(provider.models[0].request.timeout_seconds, Some(60));
    assert_eq!(provider.models[0].request.extra_body["temperature"], 0.4);
    assert_eq!(provider.models[1].request, Default::default());
    // 3. 【模型请求】【清空】重开后清除单项恢复继承
    app.open_connect_modal("");
    for code in [
        KeyCode::F(4),
        KeyCode::Down,
        KeyCode::Enter,
        KeyCode::BackTab,
    ] {
        key(&mut app, code);
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    key(&mut app, KeyCode::Enter);
    let file = read_models_file(&path).unwrap();
    assert_eq!(file.providers["demo"].models[0].request.max_retries, None);
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn request_wizard_keeps_provider_and_model_drafts_separate() {
    let (mut app, path) = fixture();
    app.tool_labels = UiLang::Semantic;
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::F(4));
    assert!(draw(&mut app, 48, 9).contains("Provider request"));
    key(&mut app, KeyCode::Tab);
    app.handle_paste(r#"{"top_p":0.6}"#.into());
    key(&mut app, KeyCode::Enter);
    let modal = app.connect_modal.as_mut().unwrap();
    let ConnectStep::EditForm(form) = &modal.step else {
        panic!()
    };
    let mut found = crate::kernel::discovery::DiscoveredProviderResult {
        provider_id: "demo".into(),
        base_url: "http://localhost/v1".into(),
        api: crate::kernel::ai::WireApi::OpenAiCompletions,
        models: Vec::new(),
        catalog_enriched_count: 0,
    };
    for id in ["a", "b"] {
        found.models.push(DiscoveredModel {
            id: id.into(),
            name: id.into(),
            selected: true,
            ..Default::default()
        });
    }
    modal.show_models(form.clone(), found, None, Some(&path));
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::F(4));
    let view = draw(&mut app, 60, 10);
    assert!(view.contains("Model request · b") && !view.contains("private"));
    key(&mut app, KeyCode::BackTab);
    app.handle_paste("1".into());
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Enter);
    let file = read_models_file(&path).unwrap();
    let entry = &file.providers["demo"];
    assert_eq!(entry.request.extra_body["top_p"], 0.6);
    assert_eq!(entry.models[0].request.max_retries, None);
    assert_eq!(entry.models[1].request.max_retries, Some(1));
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}
