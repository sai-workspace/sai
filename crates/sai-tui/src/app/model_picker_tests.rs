//! 【模型选择】【交互回归】验证分组、异步刷新、离线缓存和模型切换。

use std::fs;
use std::path::Path;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

use crate::acp::{ConfigChoice, ConfigOption};
use crate::i18n::UiLang;
use crate::kernel::ai::WireApi;
use crate::kernel::config_store::read_models_file;
use crate::kernel::discovery::targets::provider_targets;
use crate::kernel::discovery::{DiscoveredModel, DiscoveredProviderResult};
use crate::ui::HoverTarget;
use crate::ui::overlay::{PickerKind, PickerState, draw_picker};

use super::{App, ConnectEvent, model_cache};

/// 【模型选择】【测试环境】根据临时路径和候选列表创建主会话，返回应用及事件接收端。
fn setup(path: &Path, choices: &[(&str, &str)]) -> (App, mpsc::UnboundedReceiver<ConnectEvent>) {
    let mut app = App::new(None, "/tmp".into(), None, false, false);
    let (tx, rx) = mpsc::unbounded_channel();
    app.configure_connect_channel(tx);
    app.primary_host.builtin_launch.models_path = Some(path.to_owned());
    app.config_options.push(ConfigOption {
        id: "model".into(),
        name: "Model".into(),
        category: "model".into(),
        current_value: "relay/old".into(),
        options: choices
            .iter()
            .map(|&(id, name)| ConfigChoice {
                value: id.into(),
                name: name.into(),
                description: "relay [openai-completions] · 200k ctx · reasoning".into(),
            })
            .collect(),
    });
    (app, rx)
}

/// 【模型选择】【渲染快照】按指定终端大小绘制 picker，返回文本及鼠标命中索引。
fn render(picker: &PickerState, w: u16, h: u16) -> (String, Vec<usize>) {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    let mut indices = Vec::new();
    term.draw(|frame| {
        let (hits, _) = draw_picker(
            frame,
            frame.area(),
            picker,
            &HoverTarget::None,
            UiLang::Semantic,
        );
        indices = hits.items.iter().map(|(_, index)| *index).collect();
    })
    .unwrap();
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += sym.width().max(1) as u16;
        }
        out.push('\n');
    }
    (out, indices)
}

/// 【模型选择】【居中滚动】无参数，验证打开、导航及筛选时选中行的位置和点击索引，无返回值。
#[test]
fn model_picker_centers_focus_and_clamps_at_edges() {
    let (mut app, _) = setup(Path::new("unused"), &[]);
    app.primary_host.is_builtin = false;
    let option = &mut app.config_options[0];
    option.current_value = "a/10".into();
    option.options = (0..32)
        .map(|i| ConfigChoice {
            value: format!("{}/{i}", if i < 16 { "a" } else { "b" }),
            name: format!("Model {i:02}"),
            description: String::new(),
        })
        .collect();
    app.open_config_picker("model", "Select Model", PickerKind::Model);

    // 1. 【模型选择】【窗口变化】同一个当前模型在奇数和偶数行的列表中都靠近中间
    let picker = app.picker.as_ref().unwrap();
    for (w, h, visible) in [(34, 10, 3), (48, 13, 5), (100, 24, 14)] {
        let (view, hits) = render(picker, w, h);
        assert_eq!(hits.len(), visible);
        assert_eq!(hits[visible / 2], 10, "{view}");
        assert!(view.contains("● Model 10"));
    }
    // 2. 【模型选择】【导航定位】逐行移动和跳转供应商后，热区与高亮行同步移动
    for (key, target) in [(KeyCode::Down, 11), (KeyCode::Tab, 16), (KeyCode::Up, 15)] {
        app.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
        let (view, hits) = render(app.picker.as_ref().unwrap(), 48, 13);
        assert_eq!(hits[2], target, "{view}");
        assert!(view.contains(&format!("▸ Model {target}")), "{view}");
    }
    // 3. 【模型选择】【列表边界】筛选后按结果序号定位，首尾不空出多余行
    let picker = app.picker.as_mut().unwrap();
    picker.query = "Model 2".into();
    let results = picker.filtered();
    assert_eq!(results.len(), 12);
    assert_eq!(results[0].1.label, "Model 20");
    assert_eq!(results[9].1.label, "Model 29");
    // 【模型选择】【前缀过滤】转义空格限定连续前缀，排除次匹配的 Model 02 和 Model 12
    picker.query = r"^Model\ 2".into();
    assert_eq!(picker.filtered().len(), 10);
    for (selected, first) in [(0, 0), (5, 3), (9, 5)] {
        picker.selected = selected;
        let (view, hits) = render(picker, 48, 13);
        assert_eq!(hits, (first..first + 5).collect::<Vec<_>>(), "{view}");
        assert!(view.contains(&format!("▸ Model 2{selected}")), "{view}");
    }
}

/// 【模型选择】【分组显示】无参数，验证按服务商分组、窄屏滚动与筛选结果的可点击索引，无返回值。
#[test]
fn groups_only_visible_models_and_keeps_selection() {
    let (mut app, _) = setup(
        Path::new("unused"),
        &[
            ("relay/a", "Alpha"),
            ("other/vendor/x", "Other model"),
            ("relay/b", "Beta"),
            ("relay/c", "Gamma"),
            ("relay/d", "Delta"),
            ("relay/old", "当前模型"),
        ],
    );
    app.primary_host.is_builtin = false;
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    let picker = app.picker.as_mut().unwrap();
    assert!(picker.selected_item().unwrap().active);
    let (wide, indices) = render(picker, 100, 24);
    assert_eq!(indices, [0, 1, 2, 3, 4, 5]);
    assert_eq!(wide.matches("relay").count(), 1, "{wide}");
    assert!(
        wide.contains("other") && wide.contains("● 当前模型"),
        "{wide}"
    );
    assert!(!wide.contains("ctx") && !wide.contains("reasoning") && !wide.contains("openai"));
    let (small, indices) = render(picker, 34, 10);
    assert_eq!(indices, [3, 4, 5]);
    assert!(
        small.contains("relay") && small.contains("Gamma") && small.contains("当前模型"),
        "{small}"
    );
    picker.query = "vendor/x".into();
    picker.selected = 0;
    let (filtered, indices) = render(picker, 42, 18);
    assert_eq!(indices, [0]);
    assert!(filtered.contains("Other model") && !filtered.contains("relay"));
}

/// 【模型选择】【缓存刷新】无参数，验证首次发现、关闭重开、后台更新、失败回退和确认保存，无返回值。
#[tokio::test]
async fn refresh_reuses_cache_preserves_focus_and_saves_only_confirmed_model() {
    let root = std::env::temp_dir().join(format!("sai-model-picker-{:x}", rand::random::<u64>()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("models.json");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let config = serde_json::json!({"providers":{"relay":{
        "apiKey":"private-probe-key","baseUrl":url,"api":"openai-completions",
        "models":[{"id":"old","name":"Custom","contextLimit":9000}]
    }}});
    fs::write(&path, config.to_string()).unwrap();
    let (mut app, mut rx) = setup(&path, &[("relay/old", "Custom")]);
    let dir = app.model_cache_dir().unwrap();
    let found = DiscoveredProviderResult {
        provider_id: "relay".into(),
        base_url: url.clone(),
        api: WireApi::OpenAiCompletions,
        catalog_enriched_count: 0,
        models: ["gone", "stay"]
            .into_iter()
            .map(|id| DiscoveredModel {
                id: id.into(),
                name: id.into(),
                ..Default::default()
            })
            .collect(),
    };
    let key = model_cache::connected_key(&found, "private-probe-key");
    assert_ne!(key, model_cache::connected_key(&found, "another-key"));
    model_cache::write(&dir, &key, &found.models).unwrap();
    assert!(
        !fs::read_to_string(dir.join(&key))
            .unwrap()
            .contains("private-probe-key")
    );

    // 1. 【模型选择】【首帧】在模拟服务商响应以前读取缓存，重复打开只发出一次请求
    for _ in 0..2 {
        app.open_config_picker("model", "Select Model", PickerKind::Model);
        assert_eq!(app.picker.as_ref().unwrap().items.len(), 3);
    }
    let picker = app.picker.as_mut().unwrap();
    picker.query = "relay".into();
    picker.selected = 2;
    assert_eq!(picker.selected_item().unwrap().id, "relay/stay");
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut request = [0; 4096];
    let n = socket.read(&mut request).await.unwrap();
    let text = String::from_utf8_lossy(&request[..n]).to_ascii_lowercase();
    assert!(text.starts_with("get /v1/models ") && text.contains("bearer private-probe-key"));
    let body = r#"{"data":[{"id":"old"},{"id":"a"},{"id":"b"},{"id":"stay"},{"id":"vendor/new","context_window":333000},{"id":"embedding-x"}]}"#;
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await.unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    app.handle_connect_event(event);
    assert!(
        tokio::time::timeout(Duration::from_millis(80), listener.accept())
            .await
            .is_err()
    );
    drop(listener);

    // 2. 【模型选择】【按键定位】去除失效缓存和非对话模型，保留自定义名称、筛选词和当前高亮
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.items.len(), 5);
    assert_eq!(picker.query, "relay");
    assert_eq!(picker.selected_item().unwrap().id, "relay/stay");
    assert_eq!(picker.selected, 3);
    assert_eq!(picker.items[0].label, "Custom");
    assert!(
        !picker
            .items
            .iter()
            .any(|i| i.id.ends_with("gone") || i.id.contains("embedding"))
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), config.to_string());

    // 3. 【模型选择】【离线回退】新实例读取更新后的磁盘缓存，失败事件不重开弹窗
    let (mut app, mut rx) = setup(&path, &[("relay/old", "Custom")]);
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    assert_eq!(app.picker.take().unwrap().items.len(), 5);
    let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        event,
        ConnectEvent::ModelsRefreshed { models: None, .. }
    ));
    app.handle_connect_event(event);
    assert!(app.picker.is_none());
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    let picker = app.picker.as_mut().unwrap();
    picker.query = "vendor/new".into();
    picker.selected = 0;
    let (tx, mut commands) = mpsc::unbounded_channel();
    app.client = Some(crate::backend::BackendHandle::dummy_for_test(tx));
    app.transcript.session_id = Some("picker-test".into());
    app.confirm_picker_selection();
    assert!(
        matches!(commands.try_recv(), Ok(crate::acp::AcpCommand::SetConfigOption {
        config_id, value, ..
    }) if config_id == "__reload_models__" && value == "relay/vendor/new")
    );
    let saved = read_models_file(&path).unwrap();
    let models = &saved.providers["relay"].models;
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].context_limit, Some(9000));
    assert_eq!(models[1].id, "vendor/new");
    assert_eq!(models[1].context_window, Some(333000));
    let mut target = provider_targets(&saved).remove("relay").unwrap();
    target.base_url.push_str("/other");
    assert_ne!(key, model_cache::cache_key(&target));
    fs::remove_dir_all(root).unwrap();
}

/// 【模型选择】【首次加载】无参数，验证无缓存时的等待和失败文案，以及凭据变更后的缓存隔离，无返回值。
#[tokio::test]
async fn cold_start_does_not_show_previous_account_or_false_search_miss() {
    let root = std::env::temp_dir().join(format!("sai-model-empty-{:x}", rand::random::<u64>()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("models.json");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let config = serde_json::json!({"providers":{"relay":{"apiKey":"before","baseUrl":url}}});
    fs::write(&path, config.to_string()).unwrap();
    let (mut app, mut rx) = setup(&path, &[]);
    let target = provider_targets(&read_models_file(&path).unwrap())
        .remove("relay")
        .unwrap();
    let key = model_cache::cache_key(&target);
    let dir = app.model_cache_dir().unwrap();
    model_cache::write(
        &dir,
        &key,
        &[DiscoveredModel {
            id: "hidden".into(),
            name: "Hidden".into(),
            ..Default::default()
        }],
    )
    .unwrap();
    fs::write(&path, config.to_string().replace("before", "after")).unwrap();
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    let (view, indices) = render(app.picker.as_ref().unwrap(), 64, 17);
    assert!(
        indices.is_empty() && view.contains("Loading models"),
        "{view}"
    );
    drop(listener);
    let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    app.handle_connect_event(event);
    let (view, indices) = render(app.picker.as_ref().unwrap(), 64, 17);
    assert!(
        indices.is_empty() && view.contains("No models available"),
        "{view}"
    );
    fs::remove_dir_all(root).unwrap();
}

/// 【模型选择】【渠道回归】无参数，核对同名模型在分组、过滤和滚动后的显示及选中标识，无返回值
#[test]
fn magpie_sources_distinguish_identical_names() {
    let (mut app, _) = setup(
        Path::new("unused"),
        &[
            ("magpie/any/gpt-6.1-sol", "GPT-6.1 Sol"),
            ("magpie/ai-chatflowsai-com/gpt-6.1-sol", "GPT-6.1 Sol"),
            ("magpie/any/gpt-6-astra", "any/gpt-6-astra"),
            ("magpie/any/b", "Beta"),
            ("magpie/any/c", "Gamma"),
        ],
    );
    app.primary_host.is_builtin = false;
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    let picker = app.picker.as_mut().unwrap();
    let (wide, _) = render(picker, 90, 20);
    assert_eq!(wide.matches("magpie").count(), 1, "{wide}");
    for label in [
        "any/GPT-6.1 Sol",
        "any/gpt-6-astra",
        "any/Beta",
        "any/Gamma",
    ] {
        assert!(wide.contains(label), "{wide}");
    }
    for source in ["any", "ai-chatflowsai-com"] {
        assert!(
            wide.lines()
                .any(|l| l.contains(source) && l.contains("GPT-6.1 Sol")),
            "{wide}"
        );
    }
    picker.selected = 4;
    let (small, _) = render(picker, 34, 10);
    assert!(small.contains("magpie") && small.contains("any"), "{small}");
    picker.query = "any/gpt-6.1".into();
    picker.selected = 0;
    assert_eq!(picker.selected_item().unwrap().id, "magpie/any/gpt-6.1-sol");
}

/// 【模型选择】【按键导航】验证供应商和渠道只在筛选结果内循环，确认前不下发配置。
#[test]
fn model_navigation_loops_over_filtered_providers_and_sources_before_enter() {
    let (mut app, _) = setup(
        Path::new("unused"),
        &[
            ("alpha/hidden", "Hidden"),
            ("alpha/a/one", "Match 1"),
            ("alpha/a/two", "Match 2"),
            ("alpha/b/no", "Hidden"),
            ("alpha/c/three", "Match 3"),
            ("alpha/d/four", "Match 4"),
            ("beta/skip", "Hidden"),
            ("delta/a/five", "Match 5"),
            ("delta/a/six", "Match 6"),
            ("relay/old", "Match 7"),
        ],
    );
    app.primary_host.is_builtin = false;
    let (tx, mut commands) = mpsc::unbounded_channel();
    app.client = Some(crate::backend::BackendHandle::dummy_for_test(tx));
    app.transcript.session_id = Some("navigation".into());
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    let (view, _) = render(app.picker.as_ref().unwrap(), 90, 20);
    assert!(
        view.contains("Tab Provider") && view.contains("Shift+↑↓ Source"),
        "{view}"
    );
    for ch in "Match".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    for (code, modifiers, expected) in [
        (KeyCode::Down, KeyModifiers::NONE, "alpha/a/two"),
        (KeyCode::Down, KeyModifiers::SHIFT, "alpha/c/three"),
        (KeyCode::Down, KeyModifiers::SHIFT, "alpha/d/four"),
        (KeyCode::Down, KeyModifiers::SHIFT, "alpha/a/one"),
        (KeyCode::Up, KeyModifiers::SHIFT, "alpha/d/four"),
        (KeyCode::Tab, KeyModifiers::NONE, "delta/a/five"),
        (KeyCode::Down, KeyModifiers::NONE, "delta/a/six"),
        (KeyCode::Up, KeyModifiers::SHIFT, "delta/a/six"),
        (KeyCode::Tab, KeyModifiers::NONE, "relay/old"),
        (KeyCode::Tab, KeyModifiers::NONE, "alpha/a/one"),
        (KeyCode::Tab, KeyModifiers::SHIFT, "relay/old"),
        (KeyCode::BackTab, KeyModifiers::NONE, "delta/a/five"),
    ] {
        app.handle_key(KeyEvent::new(code, modifiers));
        let picker = app.picker.as_ref().unwrap();
        assert_eq!(picker.query, "Match");
        assert_eq!(picker.selected_item().unwrap().id, expected);
        assert!(commands.try_recv().is_err());
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.picker.is_none());
    assert!(
        matches!(commands.try_recv(), Ok(crate::acp::AcpCommand::SetConfigOption {
        config_id, value, ..
    }) if config_id == "model" && value == "delta/a/five")
    );
}

/// 【模型选择】【默认渠道】验证直连模型组成默认子组，可从组内跳往首渠道并反向返回首项。
#[test]
fn model_direct_entries_form_a_default_source_group() {
    let (mut app, _) = setup(
        Path::new("unused"),
        &[
            ("relay/first", "First"),
            ("relay/old", "Old"),
            ("relay/channel/one", "One"),
            ("relay/channel/two", "Two"),
            ("relay/last/three", "Three"),
            ("z/other", "Other"),
        ],
    );
    app.primary_host.is_builtin = false;
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    assert_eq!(app.picker.as_ref().unwrap().selected, 1);
    for (code, expected) in [
        (KeyCode::Down, "relay/channel/one"),
        (KeyCode::Up, "relay/first"),
        (KeyCode::Up, "relay/last/three"),
        (KeyCode::Down, "relay/first"),
    ] {
        app.handle_key(KeyEvent::new(code, KeyModifiers::SHIFT));
        assert_eq!(
            app.picker.as_ref().unwrap().selected_item().unwrap().id,
            expected
        );
    }
}

/// 【模型选择】【空结果】验证无前缀、单组和空列表不误跳，无匹配时回车保留弹窗。
#[test]
fn model_navigation_ignores_missing_prefix_and_empty_matches() {
    let (mut app, _) = setup(
        Path::new("unused"),
        &[
            ("plain", "Plain"),
            ("only/first", "First"),
            ("only/second", "Second"),
        ],
    );
    app.primary_host.is_builtin = false;
    app.open_config_picker("model", "Select Model", PickerKind::Model);
    for index in [0, 2] {
        app.picker.as_mut().unwrap().selected = index;
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        assert_eq!(app.picker.as_ref().unwrap().selected, index);
    }
    for code in [KeyCode::Char('z'), KeyCode::Tab, KeyCode::Enter] {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.query, "z");
    assert!(picker.selected_item().is_none());
    let (view, hits) = render(picker, 42, 10);
    assert!(hits.is_empty() && view.contains("No matches"));
}
