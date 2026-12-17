//! 【供应商接入与后端切换】【TUI 状态机与渲染单元测试】覆盖 `/acp` 选择器与代际隔离、
//! `/connect` 四阶段交互流、剪贴板粘贴、上下文/思考变体快捷微调与渲染零崩验证。

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc;

use crate::acp::AcpEvent;
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::ai::{ModelCost, ThinkingLevel, WireApi};
use crate::kernel::config_store::read_models_file;
use crate::kernel::discovery::{
    DiscoveredModel, DiscoveredProviderResult, ProbeFailure, ProbeFailureStage,
};
use crate::ui::overlay::PickerKind;

use super::{App, ConnectEvent, ConnectRow, ConnectStep, FormSlot, ProbeSuccessKind};

fn render_to_text(app: &mut App, width: u16, height: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("创建 TestBackend 失败");
    terminal.draw(|f| app.render(f)).expect("渲染帧失败");
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        let mut x = 0;
        while x < width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += sym.width().max(1) as u16;
        }
        out.push('\n');
    }
    out
}

/// 【模型接入】【缓存刷新】无参数，验证缓存首帧、过期请求、编辑保留和失败回退，无返回值。
#[tokio::test]
async fn cached_connect_keeps_edits_and_ignores_late_results() {
    let root = std::env::temp_dir().join(format!("sai-cached-{:x}", rand::random::<u64>()));
    let mut app = App::new(None, "/tmp".into(), None, false, false);
    app.primary_host.builtin_launch.models_path = Some(root.join("models.json"));
    let (tx, _rx) = mpsc::unbounded_channel();
    app.configure_connect_channel(tx);
    let url = "http://127.0.0.1:1/v1";
    app.open_connect_modal(url);
    let Some(ConnectStep::EditForm(form)) = app.connect_modal.as_ref().map(|m| &m.step) else {
        panic!()
    };
    let model = |id: &str| DiscoveredModel {
        id: id.into(),
        name: id.into(),
        context_window: 128_000,
        ..Default::default()
    };
    let mut found = DiscoveredProviderResult {
        provider_id: form.provider_id.clone(),
        base_url: url.into(),
        api: form.protocol.resolve(url, &form.provider_id),
        models: vec![model("alpha/old"), model("alpha/stay")],
        catalog_enriched_count: 0,
    };
    let key = super::model_cache::connected_key(&found, "test");
    super::model_cache::write(&app.model_cache_dir().unwrap(), &key, &found.models).unwrap();
    let open = |app: &mut App| {
        app.open_connect_modal(&format!("{url} test"));
        let Some(ConnectStep::SelectModels {
            probe_kind:
                ProbeSuccessKind::Cached {
                    request_id: Some(id),
                    ..
                },
            ..
        }) = app.connect_modal.as_ref().map(|m| &m.step)
        else {
            panic!("应立即展示缓存")
        };
        *id
    };
    // 1. 同一连接重新打开后，前一次请求的失败不应中断本次刷新
    let stale = open(&mut app);
    let current = open(&mut app);
    let failure = |request_id| ConnectEvent::Fetched {
        request_id,
        result: Err(ProbeFailure {
            stage: ProbeFailureStage::Network,
            message: "timeout".into(),
            need_model: false,
        }),
    };
    app.handle_connect_event(failure(stale));
    let screen = render_to_text(&mut app, 100, 22);
    assert!(
        screen.contains("刷新中") && screen.contains("alpha/stay"),
        "{screen}"
    );
    // 2. 后台结果移除失效模型、补充新模型，保留正在操作的那一项
    for code in [
        KeyCode::Down,
        KeyCode::Char('d'),
        KeyCode::Char('c'),
        KeyCode::Char('t'),
        KeyCode::Char('/'),
        KeyCode::Char('s'),
    ] {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
    found.models = vec![model("beta/new"), model("alpha/stay")];
    app.handle_connect_event(ConnectEvent::Fetched {
        request_id: current,
        result: Ok(found),
    });
    let modal = app.connect_modal.as_ref().unwrap();
    let ConnectStep::SelectModels {
        models,
        filter,
        filtering,
        selected_row,
        default_model_id,
        ..
    } = &modal.step
    else {
        panic!()
    };
    assert_eq!(filter, "s");
    assert!(*filtering);
    assert_eq!(models[0].id, "beta/new");
    let stay = &models[modal.filtered_model_indices()[*selected_row]];
    assert_eq!(stay.id, "alpha/stay");
    assert!(stay.selected && stay.reasoning && stay.context_window == 200_000);
    assert_eq!(default_model_id.as_deref(), Some("alpha/stay"));
    let retry = open(&mut app);
    app.handle_connect_event(failure(retry));
    let screen = render_to_text(&mut app, 100, 22);
    assert!(
        screen.contains("使用缓存") && screen.contains("beta/new"),
        "{screen}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn acp_slash_command_opens_backend_picker_and_epoch_filters_stale_events() {
    let mut app = App::new(None, "/tmp/sai".into(), None, true, false);
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    app.configure_primary_host(
        ev_tx,
        Vec::new(),
        2,
        "builtin".into(),
        true,
        BuiltinLaunchConfig::default(),
    );

    // 1. `/acp` 无参数打开后端选择器，且内置内核标记为当前项
    app.submit_text("/acp".into());
    let picker = app.picker.as_ref().expect("应弹出 AcpBackend 选择器");
    assert_eq!(picker.kind, PickerKind::AcpBackend);
    assert!(picker.items.iter().any(|i| i.id == "builtin" && i.active));
    assert!(picker.items.iter().any(|i| i.id == "agy"));
    assert!(picker.items.iter().any(|i| i.id == "codex"));
    assert!(picker.items.iter().any(|i| i.id == "claude"));

    // 2. 旧代际（epoch = 1）的 Disconnected 事件必须被静默丢弃，不得污染当前后端状态
    app.connecting = false;
    app.handle_primary_acp_event(1, AcpEvent::Disconnected("stale backend".into()));
    assert!(app.toast.is_none(), "过期代际事件不得触发错误提示");

    // 3. 当前代际（epoch = 2）的 Initialized 事件正常生效
    app.handle_primary_acp_event(
        2,
        AcpEvent::Initialized {
            agent_name: "sai-kernel".into(),
            agent_version: "0.3.0".into(),
        },
    );
    assert!(app.agent_banner.contains("sai-kernel"));
}

#[test]
fn connect_modal_full_flow_paste_tweak_save_and_render() {
    let dir = std::env::temp_dir().join(format!(
        "sai-tui-connect-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::create_dir_all(&dir);
    let models_path = dir.join("models.json");

    let mut app = App::new(None, dir.to_string_lossy().into_owned(), None, true, true);
    let (connect_tx, _connect_rx) = mpsc::unbounded_channel();
    app.configure_connect_channel(connect_tx);
    app.primary_host.builtin_launch.models_path = Some(models_path.clone());

    // 1. `/connect` 打开第 1 步分组供应商列表并渲染无崩溃
    app.submit_text("/connect".into());
    assert!(matches!(
        app.connect_modal.as_ref().map(|m| &m.step),
        Some(ConnectStep::ChoosePreset { .. })
    ));
    let frame1 = render_to_text(&mut app, 110, 32);
    assert!(frame1.contains("接入模型供应商"));
    assert!(frame1.contains("常用供应商"));

    // 2. 选中末尾「自定义」入口并回车进入完整表单（焦点自动落在 Base URL）
    if let Some(modal) = &mut app.connect_modal
        && let ConnectStep::ChoosePreset { rows, selected, .. } = &mut modal.step
    {
        *selected = rows
            .iter()
            .position(|r| matches!(r, ConnectRow::Custom))
            .expect("列表应包含自定义入口");
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(
        app.connect_modal.as_ref().map(|m| &m.step),
        Some(ConnectStep::EditForm(form)) if !form.concise && form.focus == FormSlot::BaseUrl
    ));

    // 3. 粘贴 Base URL 实时推导建议 ID，Tab 切到 API Key 粘贴密钥并测试 Ctrl+R 显隐
    app.handle_paste("https://api.myrelay.dev/v1/chat/completions".into());
    if let Some(ConnectStep::EditForm(form)) = app.connect_modal.as_ref().map(|m| &m.step) {
        assert_eq!(form.auto_id().as_deref(), Some("myrelay"));
    }
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    app.handle_paste("sk-secret-123456".into());
    let frame2_masked = render_to_text(&mut app, 110, 32);
    assert!(
        !frame2_masked.contains("sk-secret-123456"),
        "默认应遮蔽 API Key"
    );

    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    let frame2_shown = render_to_text(&mut app, 110, 32);
    assert!(
        frame2_shown.contains("sk-secret-123456"),
        "Ctrl+R 后应明文显示 API Key"
    );

    // 4. 模拟进入 Fetching 阶段并验证渲染 + 过期 request_id 忽略
    if let Some(modal) = &mut app.connect_modal {
        let ConnectStep::EditForm(mut form) = modal.step.clone() else {
            panic!("预期处于 EditForm");
        };
        form.provider_id = "myrelay".into();
        form.base_url = "https://api.myrelay.dev/v1".into();
        modal.step = ConnectStep::Fetching {
            request_id: 7,
            form,
            started_at: Instant::now(),
            status_text: "正在获取模型…".into(),
        };
    }
    assert!(app.is_connect_fetching());
    let frame_fetch = render_to_text(&mut app, 90, 26);
    assert!(frame_fetch.contains("正在获取模型"));
    assert!(!frame_fetch.contains("models.dev") && !frame_fetch.contains("myrelay.dev"));
    assert_eq!(app.last_hits.overlay.connect_modal.popup.height, 3);

    // 过期 request_id 不应改变状态
    app.handle_connect_event(ConnectEvent::Fetched {
        request_id: 6,
        result: Err(ProbeFailure {
            stage: ProbeFailureStage::Network,
            message: "stale".into(),
            need_model: false,
        }),
    });
    assert!(app.is_connect_fetching());

    // 5. 正确 request_id 返回拉取结果，进入第 3 步模型勾选预览
    app.handle_connect_event(ConnectEvent::Fetched {
        request_id: 7,
        result: Ok(DiscoveredProviderResult {
            provider_id: "myrelay".into(),
            base_url: "https://api.myrelay.dev/v1".into(),
            api: WireApi::OpenAiCompletions,
            catalog_enriched_count: 1,
            models: vec![
                DiscoveredModel {
                    id: "deepseek-r1".into(),
                    name: "DeepSeek R1".into(),
                    context_window: 128_000,
                    max_tokens: 16_384,
                    reasoning: true,
                    thinking_levels: vec![
                        ThinkingLevel::Off,
                        ThinkingLevel::Low,
                        ThinkingLevel::Medium,
                        ThinkingLevel::High,
                    ],
                    supports_images: false,
                    cost: ModelCost::default(),
                    is_non_chat: false,
                    selected: true,
                    ..DiscoveredModel::default()
                },
                DiscoveredModel {
                    id: "text-embedding-3-small".into(),
                    name: "text-embedding-3-small".into(),
                    context_window: 8_192,
                    max_tokens: 1_024,
                    reasoning: false,
                    thinking_levels: Vec::new(),
                    supports_images: false,
                    cost: ModelCost::default(),
                    is_non_chat: true,
                    selected: false,
                    ..DiscoveredModel::default()
                },
            ],
        }),
    });
    assert!(!app.is_connect_fetching());

    // 6. 使用 c 调整上下文（128k -> 200k）、t 扩展思考变体（加入 Max）、d 固定默认模型并渲染验证
    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    let frame3_compact = render_to_text(&mut app, 82, 24);
    assert!(frame3_compact.contains("deepseek-r1"));
    assert!(frame3_compact.contains("200k ctx"));
    assert!(frame3_compact.contains("[默认]"));
    assert!(
        frame3_compact.contains("▣ deepseek-r1") && frame3_compact.contains("□ text-embedding")
    );
    assert!(!frame3_compact.contains("连接成功") && !frame3_compact.contains("myrelay.dev"));
    let narrow = render_to_text(&mut app, 33, 8);
    assert!(
        narrow.contains("[默认]") && narrow.contains("deepseek-r1"),
        "{narrow}"
    );
    assert_eq!(app.last_hits.overlay.connect_modal.list_items.len(), 2);

    // 7. 回车保存写盘并关闭弹窗
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.connect_modal.is_none());

    let doc = read_models_file(&models_path).expect("应已保存至 models.json");
    assert_eq!(doc.default_provider.as_deref(), Some("myrelay"));
    assert_eq!(doc.default_model.as_deref(), Some("deepseek-r1"));
    let prov = doc.providers.get("myrelay").expect("应写入 myrelay 供应商");
    assert_eq!(prov.models.len(), 1, "未勾选的非对话模型不应写入");
    assert_eq!(prov.models[0].context_window, Some(200_000));
    assert!(prov.models[0].thinking_levels.contains(&ThinkingLevel::Max));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn connect_modal_miyu_flow_concise_need_model_save_anyway_catalog_and_delete() {
    let dir = std::env::temp_dir().join(format!(
        "sai-tui-connect-miyu-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::create_dir_all(&dir);
    let models_path = dir.join("models.json");

    let mut app = App::new(None, dir.to_string_lossy().into_owned(), None, true, true);
    let (connect_tx, _connect_rx) = mpsc::unbounded_channel();
    app.configure_connect_channel(connect_tx);
    app.primary_host.builtin_launch.models_path = Some(models_path.clone());

    // 1. 选中精选预设进入简洁表单（默认只露 API Key 与展开高级项按钮）
    app.submit_text("/connect".into());
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    match app.connect_modal.as_ref().map(|m| &m.step) {
        Some(ConnectStep::EditForm(form)) => {
            assert!(form.concise, "精选预设应默认进入简洁表单");
            assert!(form.is_preset);
        }
        other => panic!("预期简洁 EditForm，实际: {other:?}"),
    }

    // 2. 模拟 `/models` 返回 NeedModel（如中转站禁用 `/models`）：自动展开 ModelId 与「仍然保存」按钮
    if let Some(modal) = &mut app.connect_modal
        && let ConnectStep::EditForm(mut form) = modal.step.clone()
    {
        form.api_key = "sk-relay-only".into();
        modal.step = ConnectStep::Fetching {
            request_id: 21,
            form,
            started_at: Instant::now(),
            status_text: "probing".into(),
        };
    }
    app.handle_connect_event(ConnectEvent::Fetched {
        request_id: 21,
        result: Err(ProbeFailure {
            stage: ProbeFailureStage::NeedModel,
            message: "HTTP 404".into(),
            need_model: true,
        }),
    });
    match app.connect_modal.as_ref().map(|m| &m.step) {
        Some(ConnectStep::EditForm(form)) => {
            assert!(form.needs_model, "NeedModel 后应自动展开模型 ID 槽位");
            assert!(form.probe_failed, "失败后应暴露仍然保存按钮");
            assert_eq!(form.focus, FormSlot::ModelId);
            assert!(form.slots().contains(&FormSlot::ActionSaveAnyway));
        }
        other => panic!("预期带 ModelId 的 EditForm，实际: {other:?}"),
    }
    let failed_frame = render_to_text(&mut app, 100, 30);
    assert!(failed_frame.contains("仍然保存"));
    assert!(failed_frame.contains("模型 ID"));
    assert!(!failed_frame.contains("sk-relay-only"));
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let short = render_to_text(&mut app, 30, 5);
    assert!(short.contains("仍然保存"), "{short}");
    assert_eq!(
        app.last_hits.overlay.connect_modal.form_slots[0].1,
        FormSlot::ActionSaveAnyway
    );

    // 3. 填入模型 ID 后通过 ManualEnriched (saved_anyway) 完成保存，再验证已配置列表与删除确认
    if let Some(modal) = &mut app.connect_modal
        && let ConnectStep::EditForm(mut form) = modal.step.clone()
    {
        form.model_id = "gpt-5-mini".into();
        modal.step = ConnectStep::Fetching {
            request_id: 22,
            form,
            started_at: Instant::now(),
            status_text: "enriching".into(),
        };
    }
    app.handle_connect_event(ConnectEvent::ManualEnriched {
        request_id: 22,
        provider_id: "openai".into(),
        base_url: "https://api.openai.com/v1".into(),
        api: WireApi::OpenAiResponses,
        model: DiscoveredModel {
            id: "gpt-5-mini".into(),
            name: "GPT-5 Mini".into(),
            context_window: 128_000,
            max_tokens: 16_384,
            selected: true,
            ..DiscoveredModel::default()
        },
        saved_anyway: true,
    });
    assert!(matches!(
        app.connect_modal.as_ref().map(|m| &m.step),
        Some(ConnectStep::SelectModels {
            probe_kind: ProbeSuccessKind::SavedAnyway,
            ..
        })
    ));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        read_models_file(&models_path)
            .unwrap()
            .providers
            .contains_key("openai")
    );

    // 4. 重开 `/connect` 应置顶展示已配置的 `openai`，按 `d` -> `y` 可内联确认删除
    app.submit_text("/connect".into());
    let reopened_frame = render_to_text(&mut app, 100, 30);
    assert!(reopened_frame.contains("已配置"));
    let ConnectStep::ChoosePreset { rows, .. } = &app.connect_modal.as_ref().unwrap().step else {
        panic!("应返回供应商列表");
    };
    let saved_rows = rows.iter().filter(|row| {
        matches!(row, ConnectRow::Provider(p) if p.provider_id.eq_ignore_ascii_case("openai"))
    });
    assert_eq!(saved_rows.count(), 1);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let saved = render_to_text(&mut app, 92, 24);
    assert!(
        saved.contains("API Key") && saved.contains("展开高级选项"),
        "{saved}"
    );
    assert!(!saved.contains("Base URL") && !saved.contains("sk-relay-only"));
    assert_eq!(app.last_hits.overlay.connect_modal.popup.height, 5);
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let advanced = render_to_text(&mut app, 92, 24);
    assert!(advanced.contains("Base URL") && advanced.contains("收起高级选项"));
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT));
    assert!(matches!(&app.connect_modal.as_ref().unwrap().step,
        ConnectStep::EditForm(form) if form.focus == FormSlot::ApiKey && form.is_existing));
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    let confirm_frame = render_to_text(&mut app, 100, 30);
    assert!(confirm_frame.contains("确认删除"));
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert!(
        !read_models_file(&models_path)
            .unwrap()
            .providers
            .contains_key("openai"),
        "确认删除后应从 models.json 移除该供应商"
    );

    // 5. 打开「更多供应商…」全目录浮层并实时搜索 `groq`
    if let Some(modal) = &mut app.connect_modal
        && let ConnectStep::ChoosePreset { rows, selected, .. } = &mut modal.step
    {
        *selected = rows
            .iter()
            .position(|r| matches!(r, ConnectRow::MoreCatalog))
            .expect("应包含更多供应商入口");
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(
        app.connect_modal.as_ref().map(|m| &m.step),
        Some(ConnectStep::CatalogOverlay(_))
    ));
    for ch in "groq".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let catalog_frame = render_to_text(&mut app, 100, 30);
    assert!(catalog_frame.contains("Groq"));
    assert!(!catalog_frame.contains("models.dev") && !catalog_frame.contains("https://"));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    match app.connect_modal.as_ref().map(|m| &m.step) {
        Some(ConnectStep::EditForm(form)) => {
            assert_eq!(form.provider_id, "groq");
            assert!(form.concise);
        }
        other => panic!("选完目录应进入简洁表单，实际: {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// 【供应商接入】【测试焦点】返回当前供应商的可见下标，断言选中项始终可操作。
fn preset_focus(app: &App) -> usize {
    let modal = app.connect_modal.as_ref().unwrap();
    let ConnectStep::ChoosePreset { rows, selected, .. } = &modal.step else {
        panic!()
    };
    assert!(rows[modal.filtered_preset_row_indices()[*selected]].selectable());
    *selected
}

/// 【供应商接入】【搜索导航】验证空查询跳过标题，有筛选时按原分组循环且不清空查询。
#[test]
fn connect_navigation_uses_visible_rows_and_skips_headers() {
    let mut app = App::new(None, "/tmp/sai".into(), None, true, true);
    app.open_connect_modal("");
    let ConnectStep::ChoosePreset { rows, .. } = &mut app.connect_modal.as_mut().unwrap().step
    else {
        panic!()
    };
    let last = rows.len() - 1;
    for row in &mut *rows {
        if let ConnectRow::Provider(p) = row {
            p.label = "custom match".into();
        }
    }
    let visible = render_to_text(&mut app, 110, 32);
    assert!(visible.contains("Tab 浏览") && visible.contains("Shift+↑↓ 分组"));
    assert!(!visible.contains("1/3") && !visible.contains("https://"));
    assert_eq!(app.last_hits.overlay.connect_modal.popup.width, 80);
    for (code, modifiers, expected) in [
        (KeyCode::Tab, KeyModifiers::NONE, 2),
        (KeyCode::BackTab, KeyModifiers::NONE, 1),
        (KeyCode::Tab, KeyModifiers::SHIFT, last),
        (KeyCode::Up, KeyModifiers::SHIFT, 1),
        (KeyCode::Down, KeyModifiers::SHIFT, last - 1),
        (KeyCode::Down, KeyModifiers::SHIFT, 1),
        (KeyCode::Char('/'), KeyModifiers::NONE, 1),
        (KeyCode::Up, KeyModifiers::NONE, last),
        (KeyCode::Down, KeyModifiers::NONE, 1),
        (KeyCode::Char('u'), KeyModifiers::CONTROL, 1),
        (KeyCode::Char(' '), KeyModifiers::NONE, 1),
        (KeyCode::Down, KeyModifiers::SHIFT, last - 1),
    ] {
        app.handle_key(KeyEvent::new(code, modifiers));
        assert_eq!(preset_focus(&app), expected, "{code:?}");
    }
    app.handle_paste("custom".into());
    let total = app
        .connect_modal
        .as_ref()
        .unwrap()
        .filtered_preset_row_indices()
        .len();
    assert!(total > 2);
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(preset_focus(&app), 1);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
    assert_eq!(preset_focus(&app), total - 1);
    assert!(matches!(&app.connect_modal.as_ref().unwrap().step,
        ConnectStep::ChoosePreset { filter, filtering: true, .. } if filter.trim() == "custom"));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
    assert_eq!(preset_focus(&app), 0);
}

/// 【供应商接入】【选中行对比度】无参数，验证本地供应商操作文字和箭头在各内置主题下均可辨认，无返回值。
#[test]
fn focused_connection_action_uses_contrasting_text() {
    use crate::i18n::UiLang;
    use crate::theme::{self, ThemePreset};

    // 1. 【供应商接入】【本地表单】复现仅有高级选项和测试连接的简洁表单
    let mut app = App::new(None, "/tmp".into(), None, true, true);
    app.open_connect_modal("http://localhost");
    let ConnectStep::EditForm(form) = &mut app.connect_modal.as_mut().unwrap().step else {
        unreachable!()
    };
    form.provider_name = "magpie".into();
    form.is_local = true;
    form.concise = true;
    form.focus = FormSlot::ActionTest;

    // 2. 【供应商接入】【终端配色】从实际缓冲区读取字符，避免仅检查文本时漏掉同色文字
    for &preset in ThemePreset::ALL {
        theme::init(preset, true);
        let palette = theme::palette();
        for (lang, width, label) in [
            (UiLang::Semantic, 96, "Test connection"),
            (UiLang::Zh, 32, "测试连接"),
        ] {
            app.tool_labels = lang;
            let mut term = Terminal::new(TestBackend::new(width, 9)).unwrap();
            term.draw(|frame| app.render(frame)).unwrap();
            let hits = &app.last_hits.overlay.connect_modal;
            let (rect, slot) = hits.form_slots[1];
            assert_eq!(slot, FormSlot::ActionTest);
            let buf = term.backend().buffer();
            let mut text = String::new();
            for x in rect.x..rect.right() {
                let cell = &buf[(x, rect.y)];
                if !cell.symbol().trim().is_empty() {
                    assert_eq!(cell.fg, palette.on_accent, "{preset:?} {cell:?}");
                    assert_eq!(cell.bg, palette.accent);
                    assert_ne!(cell.fg, cell.bg);
                    text.push_str(cell.symbol());
                }
            }
            assert_eq!(text, format!("▸{}", label.replace(' ', "")));
        }
    }
}

/// 【供应商接入】【鼠标导航】根据实际渲染热区在窄屏英文界面选择预设并展开高级表单。
#[test]
fn connect_compact_english_mouse_targets_follow_visible_rows() {
    let mut app = App::new(None, "/tmp/sai".into(), None, true, true);
    app.tool_labels = crate::i18n::UiLang::Semantic;
    app.open_connect_modal("");
    let view = render_to_text(&mut app, 35, 9);
    assert!(
        view.contains("Connect Provider") && view.contains("Search providers"),
        "{view}"
    );
    let hits = &app.last_hits.overlay.connect_modal;
    let (rect, index) = hits.list_items[0];
    assert_eq!(index, 1);
    assert_eq!(rect.y, hits.popup.y + 3);
    let click = |rect: ratatui::layout::Rect| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: rect.x + 1,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    };
    assert!(app.handle_connect_mouse(click(rect)));
    let form = render_to_text(&mut app, 35, 9);
    assert!(form.contains("Show advanced") && !form.contains("Base URL"));
    let rect = app
        .last_hits
        .overlay
        .connect_modal
        .form_slots
        .iter()
        .find(|(_, slot)| *slot == FormSlot::ToggleAdvanced)
        .unwrap()
        .0;
    assert!(app.handle_connect_mouse(click(rect)));
    let advanced = render_to_text(&mut app, 35, 9);
    assert!(advanced.contains("Base URL") && advanced.contains("Hide advanced"));
    assert!(
        app.last_hits
            .overlay
            .connect_modal
            .form_slots
            .iter()
            .all(|(r, _)| r.bottom() <= 9)
    );
}

#[test]
fn yolo_plan_and_mode_slash_commands_toggle_and_render_badge() {
    let mut app = App::new(None, "/tmp/sai".into(), None, true, true);
    app.modes = crate::kernel::agent::hooks::ExecutionMode::all_mode_infos();

    // 1. `/yolo` 切入 YOLO 前必须弹出二次确认（默认选取消，按 N 取消不生效）
    app.submit_text("/yolo".into());
    assert_eq!(
        app.picker.as_ref().map(|p| p.kind),
        Some(crate::ui::overlay::PickerKind::YoloConfirm)
    );
    assert_ne!(app.current_mode, "yolo");
    app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
    assert!(app.picker.is_none());
    assert_ne!(app.current_mode, "yolo");

    // 2. 再次 `/yolo` 并按 `y` 确认进入 YOLO，自动持久化 preferred_mode 并渲染标签无崩溃
    app.submit_text("/yolo".into());
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert!(app.picker.is_none());
    assert_eq!(app.current_mode, "yolo");
    assert_eq!(app.preferred_mode.as_deref(), Some("yolo"));
    assert_eq!(app.mode_label(), "YOLO");
    let frame_yolo = render_to_text(&mut app, 110, 32);
    assert!(frame_yolo.contains("YOLO"));

    // 3. 再次 `/yolo` 直接退出切回 default（退出无需二次确认）并更新持久化
    app.submit_text("/yolo".into());
    assert!(app.picker.is_none());
    assert_eq!(app.current_mode, "default");
    assert_eq!(app.preferred_mode.as_deref(), Some("default"));

    // 4. `/plan` 直接切至 plan；`/mode yolo` 同样走二次确认，选确认项按 Enter 生效
    app.submit_text("/plan".into());
    assert_eq!(app.current_mode, "plan");
    assert_eq!(app.preferred_mode.as_deref(), Some("plan"));
    app.submit_text("/mode yolo".into());
    assert_eq!(
        app.picker.as_ref().map(|p| p.kind),
        Some(crate::ui::overlay::PickerKind::YoloConfirm)
    );
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.current_mode, "yolo");
    assert_eq!(app.preferred_mode.as_deref(), Some("yolo"));

    // 5. `/perm` 主命令同样支持切换执行权限模式
    app.submit_text("/perm default".into());
    assert_eq!(app.current_mode, "default");
    assert_eq!(app.preferred_mode.as_deref(), Some("default"));
}
