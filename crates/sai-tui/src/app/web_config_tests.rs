//! 【知识与能力管理】【/web 离屏 TUI 配置与持久化回归测试】覆盖：
//! 1. 无参 /web 打开 Web 标签页，供应商循环切换、Keenable 密钥与扩展参数编辑并写入 models.json；
//! 2. 内置内核下发 __reload_web__ 热同步信号，宽窄屏渲染不崩溃；
//! 3. /web provider keenable 快捷切换与 /web status 本地状态输出。

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc;

use crate::acp::AcpCommand;
use crate::kernel::config_store::read_models_file;

use super::App;
use super::knowledge_manager::KnowledgeTab;
use super::web_config_fields::WebSettingField;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-web-ui-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn tui_web_panel_edits_keenable_provider_key_and_reloads_kernel() {
    let root = temp_dir("web-tui");
    let ws = root.join("ws");
    let mem_dir = root.join("memories");
    let models_path = root.join("models.json");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(&models_path, "{\"defaultProvider\":\"anthropic\"}").unwrap();

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let handle = crate::backend::BackendHandle::dummy_for_test(cmd_tx);
    let mut app = App::new(
        Some(handle),
        ws.to_string_lossy().into_owned(),
        None,
        true,
        false,
    );
    app.primary_host.is_builtin = true;
    app.primary_host.builtin_launch.models_path = Some(models_path.clone());
    app.primary_host.builtin_launch.memories_dir = Some(mem_dir);
    app.transcript.session_id = Some("sess-web-1".into());
    app.connecting = false;

    // 1. 无参 /web 打开离屏管理视图的 Web 标签页
    app.submit_text("/web".into());
    assert_eq!(
        app.knowledge_manager.as_ref().map(|m| m.tab),
        Some(KnowledgeTab::Web)
    );

    // 2. 聚焦默认搜索供应商按 Right 切换到 keenable，验证落盘与 __reload_web__ 信号
    app.knowledge_manager
        .as_mut()
        .unwrap()
        .focus_item_by_name(WebSettingField::SearchProvider.json_path());
    app.handle_key(key(KeyCode::Right));
    let saved = read_models_file(&models_path).unwrap().web.unwrap();
    assert_eq!(saved.search_provider, "keenable");

    let mut saw_reload = false;
    while let Ok(cmd) = cmd_rx.try_recv() {
        if matches!(
            cmd,
            AcpCommand::SetConfigOption { ref config_id, .. } if config_id == "__reload_web__"
        ) {
            saw_reload = true;
        }
    }
    assert!(saw_reload, "修改 Web 配置后应通知内核热重载 __reload_web__");

    // 3. 聚焦 Keenable API Key，Enter 打开内联编辑框并保存明文密钥
    app.knowledge_manager
        .as_mut()
        .unwrap()
        .focus_item_by_name(WebSettingField::KeenableApiKey.json_path());
    app.handle_key(key(KeyCode::Enter));
    for ch in "keen_test_key_123456".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    let saved = read_models_file(&models_path).unwrap().web.unwrap();
    assert_eq!(
        saved.providers["keenable"].api_key.as_deref(),
        Some("keen_test_key_123456")
    );

    // 4. Keenable 搜索模式步进切换为 realtime，禁用卡片同步写入 extra
    app.knowledge_manager
        .as_mut()
        .unwrap()
        .focus_item_by_name(WebSettingField::KeenableMode.json_path());
    app.handle_key(key(KeyCode::Right));
    app.knowledge_manager
        .as_mut()
        .unwrap()
        .focus_item_by_name(WebSettingField::KeenableDisableCards.json_path());
    app.handle_key(key(KeyCode::Char(' ')));
    let saved = read_models_file(&models_path).unwrap().web.unwrap();
    let extra = &saved.providers["keenable"].extra;
    assert_eq!(extra["mode"], serde_json::json!("realtime"));
    assert_eq!(extra["disableCards"], serde_json::json!(true));

    // 5. 快捷键 /web provider deepseek 与 /web status 正常工作
    app.submit_text("/web provider deepseek".into());
    assert_eq!(
        read_models_file(&models_path)
            .unwrap()
            .web
            .unwrap()
            .search_provider,
        "deepseek"
    );
    app.submit_text("/web status".into());

    // 6. 宽屏与窄屏渲染均不崩溃，并验证原有 defaultProvider 字段保留
    let mut term = Terminal::new(TestBackend::new(120, 36)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let mut narrow = Terminal::new(TestBackend::new(72, 24)).unwrap();
    narrow.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        read_models_file(&models_path)
            .unwrap()
            .default_provider
            .as_deref(),
        Some("anthropic")
    );

    let _ = std::fs::remove_dir_all(&root);
}
