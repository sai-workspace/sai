//! 【模型选择】【勾选回归】验证接入配置、后台目录和内核选项共同决定的可见列表。

use super::*;

/// 【模型选择】【环境变量】无参数，验证只有默认项时保留环境模型，明确清空供应商后不再显示，无返回值。
#[test]
fn saved_selection_distinguishes_missing_and_empty_provider_tables() {
    let root = std::env::temp_dir().join(format!("sai-model-env-{:x}", rand::random::<u64>()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("models.json");
    let (mut app, _) = setup(&path, &[("openai/env", "Env")]);
    app.connect_tx = None;
    for (json, visible) in [
        (r#"{"defaultProvider":"openai"}"#, true),
        (r#"{"providers":{}}"#, false),
        (
            r#"{"providers":{"other":{"models":[{"id":"env"}]}}}"#,
            false,
        ),
    ] {
        fs::write(&path, json).unwrap();
        app.open_config_picker("model", "Select Model", PickerKind::Model);
        assert_eq!(app.picker.take().is_some(), visible);
    }
    app.primary_host.is_builtin = false;
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    assert_eq!(app.picker.unwrap().items[0].id, "openai/env");
    fs::remove_dir_all(root).unwrap();
}

/// 【模型选择】【删除同步】无参数，验证删除后立即打开列表不会复用内核的旧选项，无返回值。
#[test]
fn saved_selection_excludes_deleted_provider_before_reload() {
    let root = std::env::temp_dir().join(format!("sai-model-delete-{:x}", rand::random::<u64>()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("models.json");
    fs::write(
        &path,
        r#"{"providers":{"relay":{"models":[{"id":"old"}]},"second":{"models":[{"id":"keep"}]}}}"#,
    )
    .unwrap();
    let (mut app, _) = setup(&path, &[("relay/old", "Old"), ("second/keep", "Keep")]);
    // 1. 【模型选择】【删除一项】确认列表在内核推送前就移除旧模型
    app.open_connect_modal("");
    for code in [KeyCode::Delete, KeyCode::Char('y'), KeyCode::Esc] {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
    assert!(
        !read_models_file(&path)
            .unwrap()
            .providers
            .contains_key("relay")
    );
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    let ids: Vec<_> = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .map(|i| i.id.as_str())
        .collect();
    assert_eq!(ids, ["second/keep"]);
    // 2. 【模型选择】【删除最后一项】明确清空供应商表后，旧会话和新实例均不能恢复预设
    app.open_connect_modal("");
    for code in [KeyCode::Delete, KeyCode::Enter, KeyCode::Esc] {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
    assert!(read_models_file(&path).unwrap().providers.is_empty());
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    assert!(app.picker.is_none());
    let (mut reopened, _) = setup(&path, &[("second/keep", "Keep")]);
    reopened.open_config_picker("model", "Select Model", PickerKind::Model);
    assert!(reopened.picker.is_none());
    fs::remove_dir_all(root).unwrap();
}

/// 【模型选择】【勾选范围】无参数，验证供应商完整目录缓存不会扩大已保存的模型范围，无返回值。
#[tokio::test]
async fn saved_selection_excludes_unchecked_cache_entries() {
    let root = std::env::temp_dir().join(format!("sai-model-check-{:x}", rand::random::<u64>()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("models.json");
    fs::write(&path, r#"{"providers":{"relay":{"baseUrl":"http://127.0.0.1:1/v1","models":[{"id":"old","contextLimit":9000}]}}}"#).unwrap();
    let (mut app, _) = setup(&path, &[("relay/old", "Old")]);
    let target = provider_targets(&read_models_file(&path).unwrap())
        .remove("relay")
        .unwrap();
    let key = model_cache::cache_key(&target);
    model_cache::write(
        &app.model_cache_dir().unwrap(),
        &key,
        &[DiscoveredModel {
            id: "unchecked".into(),
            ..Default::default()
        }],
    )
    .unwrap();
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    let ids: Vec<_> = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .map(|i| i.id.as_str())
        .collect();
    assert_eq!(ids, ["relay/old"]);
    assert!(!app.picker.as_ref().unwrap().refreshing_models);
    app.handle_connect_event(ConnectEvent::ModelsRefreshed {
        key,
        models: Some(vec![DiscoveredModel {
            id: "late".into(),
            ..Default::default()
        }]),
    });
    assert_eq!(app.picker.as_ref().unwrap().items.len(), 1);
    assert_eq!(
        read_models_file(&path).unwrap().providers["relay"].models[0].context_limit,
        Some(9000)
    );
    // 【模型选择】【过期确认】列表打开后其他终端删除配置，确认不能恢复该条目
    crate::kernel::config_store::delete_provider(&path, "relay").unwrap();
    assert!(!app.choose_model("relay/old"));
    assert!(read_models_file(&path).unwrap().providers.is_empty());
    fs::remove_dir_all(root).unwrap();
}

/// 【模型选择】【完整流程】无参数，验证多模型默认不勾选、重新编辑、后台更新和保存范围，无返回值。
#[tokio::test]
async fn saved_selection_round_trips_connect_and_refresh() {
    use crate::app::ConnectStep;
    let root = std::env::temp_dir().join(format!("sai-model-save-{:x}", rand::random::<u64>()));
    let path = root.join("models.json");
    let (mut app, _) = setup(&path, &[("relay/a/one", "One"), ("relay/b/one", "One")]);
    let directory = |ids: &[&str]| DiscoveredProviderResult {
        provider_id: "relay".into(),
        base_url: "http://127.0.0.1:1/v1".into(),
        api: WireApi::OpenAiCompletions,
        catalog_enriched_count: 0,
        models: ids
            .iter()
            .map(|&id| DiscoveredModel {
                id: id.into(),
                name: id.into(),
                selected: true,
                ..Default::default()
            })
            .collect(),
    };
    // 1. 【供应商接入】【新建】只勾选第二个渠道，后台返回的新模型保持未选
    app.open_connect_modal("http://127.0.0.1:1/v1");
    let ConnectStep::EditForm(form) = &mut app.connect_modal.as_mut().unwrap().step else {
        panic!()
    };
    form.provider_id = "relay".into();
    form.protocol = crate::kernel::discovery::ProtocolChoice::OpenAiCompletions;
    let cached = directory(&["a/one", "b/one"]);
    let key = model_cache::connected_key(&cached, "");
    model_cache::write(&app.model_cache_dir().unwrap(), &key, &cached.models).unwrap();
    app.handle_key(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE));
    let ConnectStep::SelectModels {
        probe_kind:
            crate::app::ProbeSuccessKind::Cached {
                request_id: Some(request_id),
                ..
            },
        ..
    } = &app.connect_modal.as_ref().unwrap().step
    else {
        panic!()
    };
    let request_id = *request_id;
    for code in [KeyCode::Down, KeyCode::Char(' ')] {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
    app.handle_connect_event(ConnectEvent::Fetched {
        request_id,
        result: Ok(directory(&["b/one", "a/one", "new"])),
    });
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let file = read_models_file(&path).unwrap();
    assert_eq!(file.providers["relay"].models.len(), 1);
    assert_eq!(file.default_model.as_deref(), Some("b/one"));
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.items.len(), 1);
    assert_eq!(picker.items[0].id, "relay/b/one");
    // 2. 【供应商接入】【再次编辑】相同模型保留勾选，完全不同的目录不能自动替用户选择
    app.open_connect_modal("");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let ConnectStep::EditForm(form) = &app.connect_modal.as_ref().unwrap().step else {
        panic!()
    };
    let form = form.clone();
    for (ids, expected) in [
        (["a/one", "b/one"], vec!["b/one"]),
        (["new", "more"], vec![]),
    ] {
        app.connect_modal.as_mut().unwrap().step = ConnectStep::Fetching {
            request_id: 55,
            form: form.clone(),
            started_at: std::time::Instant::now(),
            status_text: String::new(),
        };
        app.handle_connect_event(ConnectEvent::Fetched {
            request_id: 55,
            result: Ok(directory(&ids)),
        });
        let ConnectStep::SelectModels { models, .. } = &app.connect_modal.as_ref().unwrap().step
        else {
            panic!()
        };
        let selected: Vec<_> = models
            .iter()
            .filter(|m| m.selected)
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(selected, expected);
    }
    fs::remove_dir_all(root).unwrap();
}

/// 【模型选择】【内置目录】无参数，验证仅保存一个模型时不会混入同供应商的其他内置项，无返回值。
#[test]
fn saved_selection_limits_builtin_catalog() {
    let root = std::env::temp_dir().join(format!("sai-model-builtin-{:x}", rand::random::<u64>()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("models.json");
    fs::write(
        &path,
        r#"{"providers":{"openai":{"apiKey":"test","models":[{"id":"custom"}]}}}"#,
    )
    .unwrap();
    let (mut app, _) = setup(&path, &[]);
    app.connect_tx = None;
    let registry = crate::kernel::config::ModelRegistry::load(&app.primary_host.builtin_launch);
    app.config_options = registry.build_config_options(
        &registry.default_model(),
        registry.default_thinking(),
        "default",
    );
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    let ids: Vec<_> = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .map(|i| i.id.as_str())
        .filter(|i| i.starts_with("openai/"))
        .collect();
    assert_eq!(ids, ["openai/custom"]);
    fs::remove_dir_all(root).unwrap();
}
