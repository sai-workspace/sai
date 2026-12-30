//! 【终端】【思考等级】验证偏好保存和切换模型后的回退。
use super::*;
#[test]
fn thought_level_preference_persists_and_auto_applies_on_session_ready_and_model_switch() {
    use crate::acp::{ConfigChoice, ConfigOption};
    use crate::app::UserPrefs;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp/agy-tui".into(),
        None,
        true,
        false,
    );
    app.preferred_thought_level = Some("xhigh".into());

    let make_opts = |model_val: &str, effort_val: &str| {
        vec![
            ConfigOption {
                id: "model".into(),
                name: "Model".into(),
                category: "model".into(),
                current_value: model_val.into(),
                options: vec![
                    ConfigChoice {
                        value: "gemini-4".into(),
                        name: "Gemini 4".into(),
                        description: String::new(),
                    },
                    ConfigChoice {
                        value: "gemini-5".into(),
                        name: "Gemini 5".into(),
                        description: String::new(),
                    },
                ],
            },
            ConfigOption {
                id: "thought_level".into(),
                name: "Thought Level".into(),
                category: "thought_level".into(),
                current_value: effort_val.into(),
                options: vec![
                    ConfigChoice {
                        value: "high".into(),
                        name: "High".into(),
                        description: String::new(),
                    },
                    ConfigChoice {
                        value: "xhigh".into(),
                        name: "XHigh".into(),
                        description: String::new(),
                    },
                ],
            },
        ]
    };

    // 1. 新会话就绪时后端返回默认 high，应自动下发持久化的 xhigh 且同一会话+模型只发一次
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-1".into(),
        config_options: make_opts("gemini-4", "high"),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: false,
    });
    let mut cmds = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        cmds.push(cmd);
    }
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            AcpCommand::SetConfigOption { session_id, config_id, value }
                if session_id == "sess-1" && config_id == "thought_level" && value == "xhigh"
        )),
        "SessionReady must auto-apply persisted thought_level=xhigh, got: {cmds:?}"
    );

    // 2. 相同会话+模型再次收到 ConfigUpdated 不会重复循环下发
    app.handle_acp_event(AcpEvent::ConfigUpdated(make_opts("gemini-4", "high")));
    assert!(
        rx.try_recv().is_err(),
        "same session+model must not loop SetConfigOption"
    );

    // 3. 切换到新模型后若后端重置为 high，应再次自动恢复为 xhigh
    app.handle_acp_event(AcpEvent::ConfigUpdated(make_opts("gemini-5", "high")));
    match rx.try_recv() {
        Ok(AcpCommand::SetConfigOption {
            session_id,
            config_id,
            value,
        }) => {
            assert_eq!(session_id, "sess-1");
            assert_eq!(config_id, "thought_level");
            assert_eq!(value, "xhigh");
        }
        other => panic!("switching model should re-apply thought_level=xhigh, got: {other:?}"),
    }

    // 4. 显式修改思考等级会同步更新内存偏好，且 prefs.json 反序列化兼容旧版缺省字段
    app.set_config_option("thought_level", "high");
    assert_eq!(app.preferred_thought_level.as_deref(), Some("high"));
    let legacy: UserPrefs = serde_json::from_str(r#"{"theme":"nord"}"#).unwrap();
    assert_eq!(legacy.thought_level, None);
    let saved: UserPrefs =
        serde_json::from_str(r#"{"theme":"nord","thought_level":"xhigh"}"#).unwrap();
    assert_eq!(saved.thought_level.as_deref(), Some("xhigh"));
}

#[test]
fn thought_level_preference_clamps_to_nearest_available_option_across_models() {
    use crate::acp::{ConfigChoice, ConfigOption};

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp/sai".into(),
        None,
        true,
        false,
    );
    app.preferred_thought_level = Some("xhigh".into());

    let make_opts = |model_val: &str, effort_val: &str, levels: &[(&str, &str)]| {
        vec![
            ConfigOption {
                id: "model".into(),
                name: "Model".into(),
                category: "model".into(),
                current_value: model_val.into(),
                options: vec![ConfigChoice {
                    value: model_val.into(),
                    name: model_val.into(),
                    description: String::new(),
                }],
            },
            ConfigOption {
                id: "thought_level".into(),
                name: "Thinking".into(),
                category: "thought_level".into(),
                current_value: effort_val.into(),
                options: levels
                    .iter()
                    .map(|(v, n)| ConfigChoice {
                        value: (*v).into(),
                        name: (*n).into(),
                        description: String::new(),
                    })
                    .collect(),
            },
        ]
    };

    // 1. 持久化偏好为 xhigh，目标模型仅支持 off/low/high/max（如 deepseek-v4.1-flash）时，不应静默跳过而应就近收敛到 high
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-ds".into(),
        config_options: make_opts(
            "local/workbuddy/deepseek-v4.1-flash",
            "off",
            &[
                ("off", "Off"),
                ("low", "Low"),
                ("high", "High"),
                ("max", "Max"),
            ],
        ),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: false,
    });
    let mut cmds = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        cmds.push(cmd);
    }
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            AcpCommand::SetConfigOption { session_id, config_id, value }
                if session_id == "sess-ds" && config_id == "thought_level" && value == "high"
        )),
        "xhigh preference must clamp to nearest non-off level (high), got: {cmds:?}"
    );

    // 2. 偏好为 minimal 且模型仅有 off/high 时，应优先收敛至非 Off 的 high 而非静默关闭
    app.preferred_thought_level = Some("minimal".into());
    app.handle_acp_event(AcpEvent::ConfigUpdated(make_opts(
        "local/workbuddy/custom",
        "off",
        &[("off", "Off"), ("high", "High")],
    )));
    match rx.try_recv() {
        Ok(AcpCommand::SetConfigOption {
            config_id, value, ..
        }) => {
            assert_eq!(config_id, "thought_level");
            assert_eq!(value, "high");
        }
        other => panic!("minimal preference must prefer non-off high, got: {other:?}"),
    }
}
