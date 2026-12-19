//! 【系统提示词检视】【内核导出与离屏阅读器测试】覆盖内置内核 `InspectSystemPrompt` 零副作用导出、
//! 首轮前预览与首轮后冻结对比、外部 ACP 拦截、离屏全屏 TUI 渲染、分页签/折叠/搜索/键盘与鼠标交互。

use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SystemPromptSnapshot, ToolDefinitionSnapshot};
use crate::backend::BackendHandle;
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::adapter::run_builtin_kernel;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmUsage, ModelSpec, StopReason,
    StreamDelta, StreamFuture, StreamOptions,
};
use crate::ui::overlay_hits::PromptViewerAction;

use super::App;
use super::prompt_viewer::PromptViewerTab;

struct StaticReplyLlm;

impl LlmClient for StaticReplyLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        _ctx: &'a LlmContext,
        _opts: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        let api = model.api;
        let provider = model.provider.clone();
        let model_id = model.id.clone();
        Box::pin(async move {
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Text("收到。".into()));
            }
            AssistantMessage {
                content: vec![ContentBlock::Text {
                    text: "收到。".into(),
                }],
                api,
                provider,
                model: model_id,
                usage: LlmUsage {
                    input: 100,
                    output: 10,
                    ..LlmUsage::default()
                },
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 1,
            }
        })
    }
}

fn make_sample_snapshot(frozen: bool) -> SystemPromptSnapshot {
    SystemPromptSnapshot {
        session_id: "sess-sp-01".into(),
        model_label: "anthropic/claude-sonnet-4".into(),
        api_protocol: "anthropic".into(),
        execution_mode: "default".into(),
        tool_mode: "direct".into(),
        cwd: "/repo/sai-agent".into(),
        frozen,
        instruction_file: Some("/repo/rules.md (128 字符)".into()),
        system_prompt: "You are an expert coding assistant.\n\
                        Available tools: read, edit, bash.\n\n\
                        <sai_builtin_skills>\n\
                          <skill source=\"sai-builtin\" exposure=\"index\">\n\
                            <name>sai-help</name>\n\
                          </skill>\n\
                        </sai_builtin_skills>"
            .into(),
        system_prompt_tokens: 120,
        direct_tools_tokens: 240,
        runtime_contexts: vec![
            "<runtime-context kind=\"session_env\">\nLocal date: 2026-12-06\n</runtime-context>"
                .into(),
        ],
        direct_tools: vec![
            ToolDefinitionSnapshot {
                name: "read".into(),
                namespace: "fs".into(),
                description: "Read file lines from disk.".into(),
                parameters_json: "{\n  \"type\": \"object\",\n  \"properties\": {\n    \"path\": { \"type\": \"string\" }\n  }\n}".into(),
                estimated_tokens: 110,
                direct: true,
                unlocked: true,
            },
            ToolDefinitionSnapshot {
                name: "bash".into(),
                namespace: "exec".into(),
                description: "Execute shell command.".into(),
                parameters_json: "{\n  \"type\": \"object\",\n  \"properties\": {\n    \"command\": { \"type\": \"string\" }\n  }\n}".into(),
                estimated_tokens: 130,
                direct: true,
                unlocked: true,
            },
        ],
        deferred_tools: vec![ToolDefinitionSnapshot {
            name: "reload_config".into(),
            namespace: "config".into(),
            description: "Hot-reload models.json and prefs.json.".into(),
            parameters_json: "{\n  \"type\": \"object\",\n  \"properties\": {\n    \"validate_only\": { \"type\": \"boolean\" }\n  }\n}".into(),
            estimated_tokens: 80,
            direct: false,
            unlocked: true,
        }],
        skills_summary: "共 2 (索引 2 · 仅名 0 · Jev路由 0 · 隐藏 0)".into(),
    }
}

fn render_screen_text(app: &mut App, width: u16, height: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("create test terminal");
    terminal.draw(|f| app.render(f)).expect("render app");
    let buf = terminal.backend().buffer();
    let mut rows = Vec::with_capacity(usize::from(height));
    for y in 0..height {
        let mut line = String::new();
        let mut x = 0u16;
        while x < width {
            let sym = buf[(x, y)].symbol();
            line.push_str(sym);
            let step = u16::try_from(sym.width().max(1)).unwrap_or(1);
            x = x.saturating_add(step);
        }
        rows.push(line);
    }
    rows.join("\n")
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[tokio::test]
async fn kernel_inspect_system_prompt_is_non_mutating_before_turn_one_and_frozen_after() {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        ephemeral: true,
        models_path: Some(std::env::temp_dir().join("sai-prompt-viewer-isolated-models.json")),
        ..BuiltinLaunchConfig::default()
    };
    let handle = tokio::spawn(run_builtin_kernel(
        "/tmp".into(),
        Vec::new(),
        launch,
        Arc::new(StaticReplyLlm),
        cmd_rx,
        ev_tx,
    ));

    // 1. 等待初始化并创建会话
    let _ = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
        .await
        .expect("init event");
    cmd_tx
        .send(AcpCommand::NewSession { cwd: "/tmp".into() })
        .unwrap();
    let session_id = loop {
        let ev = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
            .await
            .expect("session ready timeout")
            .expect("channel open");
        if let AcpEvent::SessionReady { session_id, .. } = ev {
            break session_id;
        }
    };

    // 2. 首轮对话前调用 InspectSystemPrompt：应返回未冻结预览且包含直连/延迟工具定义
    cmd_tx
        .send(AcpCommand::InspectSystemPrompt {
            session_id: session_id.clone(),
        })
        .unwrap();
    let snap1 = loop {
        let ev = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
            .await
            .expect("inspect timeout")
            .expect("channel open");
        if let AcpEvent::SystemPromptSnapshot(s) = ev {
            break s;
        }
    };
    assert!(!snap1.frozen);
    assert!(snap1.system_prompt.contains("Available tools:"));
    assert!(snap1.system_prompt.contains("sai-help"));
    assert!(snap1.direct_tools.iter().any(|t| t.name == "read"));
    assert!(snap1.direct_tools.iter().any(|t| t.name == "bash"));
    assert!(
        snap1
            .deferred_tools
            .iter()
            .any(|t| t.name == "reload_config")
    );
    assert!(!snap1.runtime_contexts.is_empty());

    // 3. 切换执行模式为 plan 后再次预览，证明首次检视未提前冻结上下文
    cmd_tx
        .send(AcpCommand::SetMode {
            session_id: session_id.clone(),
            mode_id: "plan".into(),
        })
        .unwrap();
    cmd_tx
        .send(AcpCommand::InspectSystemPrompt {
            session_id: session_id.clone(),
        })
        .unwrap();
    let snap2 = loop {
        let ev = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
            .await
            .expect("inspect 2 timeout")
            .expect("channel open");
        if let AcpEvent::SystemPromptSnapshot(s) = ev {
            break s;
        }
    };
    assert!(!snap2.frozen);
    assert_eq!(snap2.execution_mode, "plan");

    // 4. 完成首轮对话后再次检视，确认已进入冻结态并保留真实写入的运行期上下文
    cmd_tx
        .send(AcpCommand::Prompt {
            prompt_id: 1,
            session_id: session_id.clone(),
            text: "你好".into(),
            images: Vec::new(),
        })
        .unwrap();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
            .await
            .expect("turn timeout")
            .expect("channel open");
        if matches!(ev, AcpEvent::PromptFinished { prompt_id: 1, .. }) {
            break;
        }
    }
    cmd_tx
        .send(AcpCommand::InspectSystemPrompt {
            session_id: session_id.clone(),
        })
        .unwrap();
    let snap3 = loop {
        let ev = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
            .await
            .expect("inspect 3 timeout")
            .expect("channel open");
        if let AcpEvent::SystemPromptSnapshot(s) = ev {
            break s;
        }
    };
    assert!(snap3.frozen);
    assert!(
        snap3
            .runtime_contexts
            .iter()
            .any(|c| c.contains("<runtime-context"))
    );

    let _ = cmd_tx.send(AcpCommand::Shutdown);
    let _ = handle.await;
}

#[test]
fn command_dispatches_inspect_on_builtin_rejects_external_and_opens_demo() {
    // 1. 内置内核：发送 InspectSystemPrompt 且不向对话时间线写入任何消息
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/repo".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-builtin".into());
    app.submit_text("/system-prompt".into());
    assert!(app.transcript.entries.is_empty());
    match rx.try_recv().expect("should dispatch InspectSystemPrompt") {
        AcpCommand::InspectSystemPrompt { session_id } => {
            assert_eq!(session_id, "sess-builtin");
        }
        other => panic!("unexpected command: {other:?}"),
    }

    // 2. 外部 ACP 后端：给出清晰错误提示，不发命令也不打开空阅读器
    app.primary_host.is_builtin = false;
    app.primary_host.current_spec = "codex".into();
    app.submit_text("/system-prompt".into());
    assert!(rx.try_recv().is_err());
    assert!(app.prompt_viewer.is_none());
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(m, is_err, _)| *is_err && m.contains("外部 ACP"))
    );

    // 3. 离线演示模式：直接打开示例快照离屏阅读器
    let mut demo_app = App::new(None, "/repo".into(), None, true, true);
    demo_app.submit_text("/system-prompt".into());
    assert!(demo_app.prompt_viewer.is_some());
}

#[test]
fn offscreen_reader_renders_fullscreen_supports_tabs_fold_search_keyboard_and_mouse() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/repo".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-sp-01".into());
    app.transcript
        .push_user("这条聊天记录不应泄漏到离屏阅读器".into(), Vec::new());

    // 1. 接收快照并渲染全屏离屏阅读器：确认独立接管整屏、走 Markdown 表格/标题渲染且聊天正文未穿透
    app.handle_acp_event(AcpEvent::SystemPromptSnapshot(make_sample_snapshot(true)));
    assert!(app.prompt_viewer.is_some());
    let screen = render_screen_text(&mut app, 120, 32);
    assert!(screen.contains("系统提示词与工具定义 (/system-prompt)"));
    assert!(screen.contains("[已冻结]"));
    assert!(screen.contains("[1] 全部"));
    assert!(screen.contains("You are an expert coding assistant."));
    assert!(!screen.contains("这条聊天记录不应泄漏到离屏阅读器"));

    // 1.5 验证系统提示词中的 XML 区块（`<sai_builtin_skills>`）走围栏代码块保留且带词法着色
    app.handle_key(key(KeyCode::Char('2')));
    let sp_screen = render_screen_text(&mut app, 120, 36);
    assert!(sp_screen.contains("<sai_builtin_skills>"));
    assert!(sp_screen.contains("<runtime-context"));
    assert!(sp_screen.contains("xml"));

    // 2. 切换至「工具定义」页签，验证 JSON Schema 走 markdown/code 词法着色（键名与值具有不同前景色）且支持折叠/展开
    app.handle_key(key(KeyCode::Char('3')));
    assert_eq!(
        app.prompt_viewer.as_ref().unwrap().active_tab,
        PromptViewerTab::DirectTools
    );
    let tools_expanded = render_screen_text(&mut app, 120, 32);
    assert!(tools_expanded.contains("\"properties\""));
    assert!(tools_expanded.contains("json"));
    let json_fg_colors: std::collections::HashSet<_> = app
        .prompt_viewer
        .as_ref()
        .unwrap()
        .cached_doc
        .lines
        .iter()
        .flat_map(|line| line.folded.spans.iter())
        .filter(|s| s.content.contains("\"type\"") || s.content.contains("\"object\""))
        .filter_map(|s| s.style.fg)
        .collect();
    assert!(
        json_fg_colors.len() >= 2,
        "JSON Schema keys and values should receive distinct syntax-highlighted colors: {json_fg_colors:?}"
    );

    app.handle_key(key(KeyCode::Char('s')));
    let tools_collapsed = render_screen_text(&mut app, 120, 32);
    assert!(tools_collapsed.contains("已折叠"));
    app.handle_key(key(KeyCode::Char('s')));

    // 3. 切换至「延迟工具」页签并测试 `/` 增量搜索、Enter 确认与两段 Esc（先清搜索，再关阅读器）
    app.handle_key(key(KeyCode::Char('4')));
    assert_eq!(
        app.prompt_viewer.as_ref().unwrap().active_tab,
        PromptViewerTab::DeferredTools
    );
    app.handle_key(key(KeyCode::Char('/')));
    assert!(app.prompt_viewer.as_ref().unwrap().search_mode);
    for ch in "reload_config".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    let v = app.prompt_viewer.as_ref().unwrap();
    assert!(!v.search_mode);
    assert!(!v.match_lines.is_empty());
    let search_screen = render_screen_text(&mut app, 120, 32);
    assert!(search_screen.contains("reload_config"));

    // 【终端搜索】【文档查找】跳字查询命中同一工具名，不重排正文
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    app.handle_paste("rldcfg".into());
    app.handle_key(key(KeyCode::Enter));
    let v = app.prompt_viewer.as_ref().unwrap();
    assert!(
        v.match_lines
            .iter()
            .any(|&i| v.cached_doc.plain_lines[i].contains("reload_config"))
    );
    assert!(v.match_lines.is_sorted());

    // 首次按 Esc 仅清除搜索高亮，不关闭阅读器
    app.handle_key(key(KeyCode::Esc));
    assert!(app.prompt_viewer.is_some());
    assert!(app.prompt_viewer.as_ref().unwrap().search_query.is_empty());

    // 4. 鼠标点击顶栏页签、滚轮滚动、以及右侧滚动条悬停/点击/拖拽定位与 `[q] 返回` 关闭
    let _ = render_screen_text(&mut app, 120, 32);
    let tab_all_rect = app
        .last_hits
        .overlay
        .prompt_viewer
        .actions
        .iter()
        .find(|(_, a)| *a == PromptViewerAction::SelectTab(PromptViewerTab::All))
        .map(|(r, _)| *r)
        .expect("All tab hit rect");
    let _ = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: tab_all_rect.x,
        row: tab_all_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(
        app.prompt_viewer.as_ref().unwrap().active_tab,
        PromptViewerTab::All
    );
    let _ = render_screen_text(&mut app, 120, 12);
    let _ = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 10,
        row: 6,
        modifiers: KeyModifiers::NONE,
    });
    assert!(app.prompt_viewer.as_ref().unwrap().scroll > 0);

    // 4.5 测试滚动条悬停、按下跳转底部、拖拽回顶部并松开释放
    let sb = app.last_hits.overlay.prompt_viewer.scrollbar;
    assert!(
        sb.width > 0 && sb.height >= 2,
        "scrollbar hit rect should be active"
    );
    let _ = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: sb.x,
        row: sb.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.hover, crate::ui::HoverTarget::Scrollbar);

    let _ = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: sb.x,
        row: sb.bottom().saturating_sub(1),
        modifiers: KeyModifiers::NONE,
    });
    let viewer_after_down = app.prompt_viewer.as_ref().unwrap();
    assert!(viewer_after_down.dragging_scrollbar);
    assert_eq!(viewer_after_down.scroll, viewer_after_down.max_scroll);

    let _ = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: sb.x,
        row: sb.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.prompt_viewer.as_ref().unwrap().scroll, 0);

    let mid_row = sb.y + sb.height / 2;
    let _ = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: sb.x,
        row: mid_row,
        modifiers: KeyModifiers::NONE,
    });
    let viewer_after_up = app.prompt_viewer.as_ref().unwrap();
    assert!(!viewer_after_up.dragging_scrollbar);
    assert!(viewer_after_up.scroll > 0 && viewer_after_up.scroll < viewer_after_up.max_scroll);

    let close_rect = app
        .last_hits
        .overlay
        .prompt_viewer
        .actions
        .iter()
        .find(|(_, a)| *a == PromptViewerAction::Close)
        .map(|(r, _)| *r)
        .expect("Close button hit rect");
    let _ = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: close_rect.x,
        row: close_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(app.prompt_viewer.is_none());
}
