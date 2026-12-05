//! 【供应商接入与后端切换】【TUI 状态机与渲染单元测试】覆盖 `/acp` 选择器与代际隔离、
//! `/connect` 四阶段交互流、剪贴板粘贴、上下文/思考变体快捷微调与渲染零崩验证。

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc;

use crate::acp::AcpEvent;
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::ai::{ModelCost, ThinkingLevel, WireApi};
use crate::kernel::config_store::read_models_file;
use crate::kernel::discovery::{DiscoveredModel, DiscoveredProviderResult, ProtocolChoice};
use crate::ui::overlay::PickerKind;

use super::{App, ConnectEvent, ConnectStep};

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

    // 1. `/connect` 打开第 1 步预设选择器并渲染无崩溃
    app.submit_text("/connect".into());
    assert!(matches!(
        app.connect_modal.as_ref().map(|m| &m.step),
        Some(ConnectStep::ChoosePreset { .. })
    ));
    let frame1 = render_to_text(&mut app, 110, 32);
    assert!(frame1.contains("接入模型供应商"));

    // 2. 回车进入第 2 步表单（首项为自定义中转站，焦点自动落在 Base URL）
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(
        app.connect_modal.as_ref().map(|m| &m.step),
        Some(ConnectStep::EditForm { focused: 2, .. })
    ));

    // 3. 粘贴 Base URL 自动推导供应商 ID，Tab 切到 API Key 粘贴密钥并测试 Ctrl+R 显隐
    app.handle_paste("https://api.myrelay.dev/v1/chat/completions".into());
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    app.handle_paste("sk-secret-123456".into());
    let frame2_masked = render_to_text(&mut app, 110, 32);
    assert!(!frame2_masked.contains("sk-secret-123456"), "默认应遮蔽 API Key");

    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    let frame2_shown = render_to_text(&mut app, 110, 32);
    assert!(frame2_shown.contains("sk-secret-123456"), "Ctrl+R 后应明文显示 API Key");

    // 4. 模拟进入 Fetching 阶段并验证渲染 + 过期 request_id 忽略
    if let Some(modal) = &mut app.connect_modal {
        modal.step = ConnectStep::Fetching {
            request_id: 7,
            provider_id: "myrelay".into(),
            protocol: ProtocolChoice::Auto,
            base_url: "https://api.myrelay.dev/v1".into(),
            api_key: "sk-secret-123456".into(),
            started_at: Instant::now(),
            status_text: "正在拉取模型并补全元数据…".into(),
        };
    }
    assert!(app.is_connect_fetching());
    let frame_fetch = render_to_text(&mut app, 90, 26);
    assert!(frame_fetch.contains("正在拉取模型"));

    // 过期 request_id 不应改变状态
    app.handle_connect_event(ConnectEvent::Fetched {
        request_id: 6,
        result: Err("stale".into()),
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

    // 6. 使用 c 调整上下文（128k -> 200k）与 t 扩展思考变体（加入 Max），并验证小终端渲染无崩溃
    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    let frame3_compact = render_to_text(&mut app, 76, 22);
    assert!(frame3_compact.contains("deepseek-r1"));
    assert!(frame3_compact.contains("200k ctx"));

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
}
