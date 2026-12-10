//! 【会话标题】【TUI 交互与空草稿过滤测试】覆盖 `/title` 开关与模型选择器持久化、
//! `__reload_title__` 热重载、`/status` 快捷入口、未发消息空草稿不占侧栏以及标题更新同步列表。

use tokio::sync::mpsc;

use crate::acp::{AcpCommand, AcpEvent, ConfigChoice, ConfigOption, SessionSummary, SessionUpdate};
use crate::backend::BackendHandle;
use crate::kernel::session::title_config::{SessionTitleConfig, load_session_title_config};
use crate::ui::overlay::PickerKind;

use super::super::App;
use super::TITLE_MODEL_FOLLOW_CURRENT_ID;

fn make_builtin_test_app(
    models_path: std::path::PathBuf,
) -> (App, mpsc::UnboundedReceiver<AcpCommand>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/repo/sai".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.primary_host.is_builtin = true;
    app.primary_host.builtin_launch.models_path = Some(models_path);
    app.transcript.session_id = Some("sai-test-1".into());
    app.config_options = vec![ConfigOption {
        id: "model".into(),
        name: "Model".into(),
        category: "model".into(),
        current_value: "anthropic/claude-sonnet-4-6".into(),
        options: vec![
            ConfigChoice {
                value: "anthropic/claude-sonnet-4-6".into(),
                name: "Claude Sonnet 4.6".into(),
                description: "anthropic · 可用".into(),
            },
            ConfigChoice {
                value: "google/gemini-2.5-flash".into(),
                name: "Gemini 2.5 Flash".into(),
                description: "google · 可用".into(),
            },
        ],
    }];
    (app, rx)
}

#[test]
fn title_command_toggles_auto_naming_and_picks_title_model_with_hot_reload() {
    let dir = std::env::temp_dir().join(format!(
        "sai-tui-title-cfg-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let _ = std::fs::create_dir_all(&dir);
    let models_path = dir.join("models.json");
    let (mut app, mut rx) = make_builtin_test_app(models_path.clone());

    // 1. `/title` 打开 TitleConfig 选择器，回车关闭自动命名并热重载内置内核
    app.submit_text("/title".into());
    assert_eq!(
        app.picker.as_ref().map(|p| p.kind),
        Some(PickerKind::TitleConfig)
    );
    app.confirm_picker_selection();
    let cfg = load_session_title_config(Some(&models_path));
    assert!(!cfg.auto_enabled);
    assert!(matches!(
        rx.try_recv().ok(),
        Some(AcpCommand::SetConfigOption { ref config_id, .. }) if config_id == "__reload_title__"
    ));

    // 2. `/title model` 打开可搜索标题模型选择器，选择独立轻量模型并持久化
    app.submit_text("/title model".into());
    let picker = app.picker.as_mut().expect("title model picker should open");
    assert_eq!(picker.kind, PickerKind::TitleModel);
    assert_eq!(picker.items[0].id, TITLE_MODEL_FOLLOW_CURRENT_ID);
    picker.query = "flash".into();
    picker.selected = 0;
    app.confirm_picker_selection();

    let cfg2 = load_session_title_config(Some(&models_path));
    assert_eq!(cfg2.model.as_deref(), Some("google/gemini-2.5-flash"));
    assert!(matches!(
        rx.try_recv().ok(),
        Some(AcpCommand::SetConfigOption { ref config_id, .. }) if config_id == "__reload_title__"
    ));

    // 3. `/title reset` 恢复默认配置
    app.submit_text("/title reset".into());
    let cfg3 = load_session_title_config(Some(&models_path));
    assert_eq!(cfg3, SessionTitleConfig::default());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn empty_unsent_foreground_session_is_hidden_from_sidebar_until_message_sent() {
    let dir = std::env::temp_dir().join(format!(
        "sai-tui-empty-sidebar-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let _ = std::fs::create_dir_all(&dir);
    let (mut app, _rx) = make_builtin_test_app(dir.join("models.json"));

    // 1. 全新会话尚未发任何消息时，右侧边栏不应出现幽灵 `#sai-...` 条目
    assert!(app.build_sidebar_sessions().is_empty());

    // 2. 收到首条消息/标题后立即展示，且 SessionTitle 更新同步刷新 recent_sessions
    app.recent_sessions.push(SessionSummary {
        session_id: "sai-test-1".into(),
        cwd: "/repo/sai".into(),
        title: "初始占位".into(),
        updated_at: chrono::Utc::now().to_rfc3339(),
        backend: "builtin".into(),
        parent_session_id: None,
    });
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sai-test-1".into(),
        update: SessionUpdate::SessionTitle("修复延迟落盘与标题配置".into()),
    });
    let rows = app.build_sidebar_sessions();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "修复延迟落盘与标题配置");
    assert_eq!(app.recent_sessions[0].title, "修复延迟落盘与标题配置");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn status_picker_exposes_title_config_entry_on_builtin_backend() {
    let dir = std::env::temp_dir().join(format!(
        "sai-tui-status-title-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let _ = std::fs::create_dir_all(&dir);
    let (mut app, _rx) = make_builtin_test_app(dir.join("models.json"));

    app.submit_text("/status".into());
    let picker = app.picker.as_mut().expect("status picker should open");
    assert_eq!(picker.kind, PickerKind::Status);
    let idx = picker
        .items
        .iter()
        .position(|i| i.id == "title")
        .expect("status picker should contain title config item");
    picker.selected = idx;
    app.confirm_picker_selection();
    assert_eq!(
        app.picker.as_ref().map(|p| p.kind),
        Some(PickerKind::TitleConfig)
    );

    let _ = std::fs::remove_dir_all(&dir);
}
