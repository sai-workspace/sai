//! 【后端偏好】【切换回归】验证主后端、历史会话与界面设置的隔离。

use super::*;
use crate::acp::{
    AcpEvent, BackendHandle, ConfigChoice, ConfigOption, SessionUpdate, resolve_acp_spec,
};
use crate::ui::rows::ToolLabelStyle;
use tokio::sync::mpsc;

/// 【后端偏好】【构造客户端】返回主后端测试实例和捕获配置请求的通道。
fn test_app() -> (App, mpsc::UnboundedReceiver<AcpCommand>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        ".".into(),
        None,
        true,
        false,
    );
    app.primary_host.is_builtin = false;
    app.primary_host.epoch = 1;
    (app, rx)
}

/// 【后端偏好】【模拟能力】按 model 构造包含非标准配置 ID 的后端选项列表。
fn options(model: &str) -> Vec<ConfigOption> {
    [
        ("engine", "model", model, ["one", "two"]),
        ("reasoning_effort", "other", "low", ["low", "high"]),
        ("behavior", "mode", "default", ["default", "plan"]),
    ]
    .into_iter()
    .map(|(id, category, current, choices)| ConfigOption {
        id: id.into(),
        name: id.into(),
        category: category.into(),
        current_value: current.into(),
        options: choices
            .into_iter()
            .map(|value| ConfigChoice {
                value: value.into(),
                name: value.into(),
                description: String::new(),
            })
            .collect(),
    })
    .collect()
}

/// 【后端偏好】【模拟握手】以固定会话 ID 返回 opts，is_load 表示是否恢复历史会话。
fn ready(opts: Vec<ConfigOption>, is_load: bool) -> AcpEvent {
    AcpEvent::SessionReady {
        session_id: "same".into(),
        config_options: opts,
        modes: vec![],
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load,
    }
}

/// 【后端偏好】【检查下发】从 rx 取出全部配置变更，忽略会话列表等查询。
fn changes(rx: &mut mpsc::UnboundedReceiver<AcpCommand>) -> Vec<(String, String)> {
    let mut out = vec![];
    while let Ok(cmd) = rx.try_recv() {
        match cmd {
            AcpCommand::SetConfigOption {
                config_id, value, ..
            } => out.push((config_id, value)),
            AcpCommand::SetMode { mode_id, .. } => out.push(("mode".into(), mode_id)),
            _ => {}
        }
    }
    out
}

/// 【后端偏好】【构造偏好】返回第二个模型、高思考等级和计划模式的样例。
fn selected() -> BackendPrefs {
    BackendPrefs {
        model: Some("two".into()),
        thought_level: Some("high".into()),
        execution_mode: Some("plan".into()),
    }
}

/// 【后端偏好】【迟到事件】同名会话切换时忽略旧代际推送，空握手不沿用旧配置。
#[test]
fn empty_backend_does_not_inherit_previous_settings() {
    let (mut app, mut rx) = test_app();
    app.bind_backend_prefs("first".into(), selected());
    app.handle_primary_acp_event(1, ready(options("two"), false));
    assert_eq!(changes(&mut rx).len(), 2);
    app.primary_host.epoch = 2;
    app.bind_backend_prefs("second".into(), BackendPrefs::default());
    app.handle_primary_acp_event(2, ready(vec![], false));
    app.handle_primary_acp_event(1, AcpEvent::ConfigUpdated(options("two")));
    assert_eq!(app.model_label(), "—");
    assert_eq!(app.mode_label(), "default");
    assert!(app.effort_label().is_empty());
    assert!(app.preferred_mode.is_none() && app.preferred_thought_level.is_none());
    app.handle_primary_acp_event(2, AcpEvent::ConfigUpdated(options("one")));
    assert!(changes(&mut rx).is_empty());
    assert_eq!(app.model_label(), "one");
    assert_eq!(app.effort_label(), "low");
}

/// 【后端偏好】【延迟能力】目标后端稍后才提供配置时，先恢复模型，收到新档位后再恢复其他选项。
#[test]
fn delayed_options_restore_only_supported_values_once() {
    let (mut app, mut rx) = test_app();
    app.bind_backend_prefs("first".into(), selected());
    app.handle_acp_event(ready(vec![], false));
    assert!(changes(&mut rx).is_empty());
    app.handle_acp_event(AcpEvent::Update {
        session_id: "same".into(),
        update: SessionUpdate::ConfigOptions(options("one")),
    });
    assert_eq!(changes(&mut rx), vec![("engine".into(), "two".into())]);
    app.handle_acp_event(AcpEvent::ConfigUpdated(options("two")));
    assert_eq!(
        changes(&mut rx),
        vec![
            ("reasoning_effort".into(), "high".into()),
            ("behavior".into(), "plan".into())
        ]
    );
    app.handle_acp_event(AcpEvent::ConfigUpdated(options("two")));
    assert!(changes(&mut rx).is_empty());
    app.handle_acp_event(AcpEvent::Update {
        session_id: "same".into(),
        update: SessionUpdate::CurrentMode("plan".into()),
    });
    assert_eq!(app.mode_label(), "plan");
}

/// 【后端偏好】【历史会话】后端迟到的能力列表不能触发历史会话配置覆盖。
#[test]
fn resume_and_unsupported_models_are_left_alone() {
    let (mut app, mut rx) = test_app();
    app.bind_backend_prefs("first".into(), selected());
    app.handle_acp_event(ready(vec![], true));
    app.handle_acp_event(AcpEvent::ConfigUpdated(options("one")));
    assert!(changes(&mut rx).is_empty());
    app.bind_backend_prefs(
        "other".into(),
        BackendPrefs {
            model: Some("missing".into()),
            execution_mode: Some("unsupported".into()),
            ..Default::default()
        },
    );
    app.handle_acp_event(ready(options("one"), false));
    assert!(changes(&mut rx).is_empty());
}

/// 【后端偏好】【内核隔离】旧版全局字段只供内核兼容，外部模式不会写入内核和 Worker 启动项。
#[test]
fn external_settings_never_modify_builtin_or_display_defaults() {
    let old = UserPrefs {
        thought_level: Some("high".into()),
        execution_mode: Some("plan".into()),
        tool_labels: ToolLabelStyle::Semantic,
        ..Default::default()
    };
    assert_eq!(
        BackendPrefs::load("builtin", &old)
            .execution_mode
            .as_deref(),
        Some("plan")
    );
    let (mut app, _) = test_app();
    app.bind_backend_prefs("codex".into(), BackendPrefs::load("codex", &old));
    app.apply_reloaded_user_prefs(old);
    assert!(app.preferred_mode.is_none() && app.preferred_thought_level.is_none());
    app.set_mode("plan");
    assert!(app.primary_host.builtin_launch.default_mode.is_none());
    assert!(app.workers.builtin_launch.default_mode.is_none());
    app.bind_backend_prefs("other".into(), BackendPrefs::default());
    assert_eq!(app.tool_labels, ToolLabelStyle::Semantic);
    app.active_backend_id = 1;
    app.set_config_option("thought_level", "low");
    app.set_config_option("model", "one");
    assert!(app.preferred_model.is_none() && app.preferred_thought_level.is_none());
}

/// 【后端偏好】【切换失败】目标程序不存在时保留原连接与所有活动偏好。
#[tokio::test]
async fn failed_spawn_keeps_original_profile() {
    let (mut app, _) = test_app();
    let (tx, _rx) = mpsc::unbounded_channel();
    app.primary_host.event_tx = Some(tx);
    app.bind_backend_prefs("first".into(), selected());
    app.handle_acp_event(ready(options("two"), false));
    assert!(!app.switch_primary_backend("sai-nonexistent-acp-test-483002"));
    assert_eq!(app.backend_key, "first");
    assert_eq!(app.primary_host.epoch, 1);
    assert_eq!(app.model_label(), "two");
    assert_eq!(app.preferred_thought_level.as_deref(), Some("high"));
}

/// 【后端偏好】【并发保存】不同实例写入字段时互不覆盖，损坏文件不得被空配置替代。
#[test]
fn independent_writes_merge_and_corrupt_files_are_preserved() {
    let dir = std::env::temp_dir().join(format!("sai-acp-{:016x}", rand::random::<u64>()));
    let path = dir.join("backend-prefs.json");
    std::thread::scope(|s| {
        s.spawn(|| update_profile(&path, "first", |p| p.model = Some("one".into())).unwrap());
        s.spawn(|| {
            update_profile(&path, "first", |p| p.thought_level = Some("low".into())).unwrap()
        });
        s.spawn(|| update_profile(&path, "second", |p| *p = selected()).unwrap());
    });
    let saved = read_profiles(&path).unwrap();
    assert_eq!(saved["first"].model.as_deref(), Some("one"));
    assert_eq!(saved["first"].thought_level.as_deref(), Some("low"));
    assert_eq!(saved["second"], selected());
    fs::write(&path, "{").unwrap();
    assert!(update_profile(&path, "second", |p| *p = selected()).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "{");
    fs::remove_dir_all(dir).unwrap();
}

/// 【后端偏好】【命令标识】别名共用配置，多条同程序命令独立且不记录命令参数。
#[test]
fn aliases_match_but_commands_with_different_arguments_do_not() {
    let key = |s: &str| backend_key(s, &resolve_acp_spec(Some(s), "builtin"));
    assert_eq!(key("codex-acp"), key("codex"));
    assert_ne!(key("npx agent-a"), key("npx agent-b"));
    assert!(!key("npx agent-a").contains("agent-a"));
}

/// 【后端偏好】【模式别名】保留后端返回的选项标识，自动执行模式仍需确认。
#[test]
fn advertised_mode_ids_survive_confirmation() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (mut app, mut rx) = test_app();
    let mut opts = options("one");
    opts[2].options[0].value = "ask".into();
    opts[2].options[1].value = "auto".into();
    app.handle_acp_event(ready(opts, false));
    app.submit_text("/mode ask".into());
    assert_eq!(changes(&mut rx), vec![("behavior".into(), "ask".into())]);
    app.submit_text("/mode auto".into());
    assert!(changes(&mut rx).is_empty());
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(changes(&mut rx), vec![("behavior".into(), "auto".into())]);
    assert_eq!(app.preferred_mode.as_deref(), Some("auto"));
}
