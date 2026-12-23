//! 【TUI】【上下文回归】验证快照隔离、双语布局、交互与长内容复制。

use super::*;
use crate::acp::{AcpEvent, ToolDefinitionSnapshot};
use crate::backend::BackendHandle;
use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

/// 【TUI】【上下文样本】无参数，返回有用量、文件与调用结果的离线会话。
fn sample() -> App {
    let mut app = App::new(None, "/workspace".into(), None, true, false);
    app.connecting = false;
    app.tool_labels = UiLang::Zh;
    app.primary_host.is_builtin = true;
    app.fallback_model_name = "example/model".into();
    let tr = &mut app.transcript;
    tr.session_id = Some("test".into());
    tr.push_user("检查工作区里的配置文件".into(), vec![]);
    for (name, path, body) in [
        ("read", "src/lib.rs", "fn report() {}\n".repeat(96)),
        ("bash", "cargo test", "test result: ok".into()),
    ] {
        tr.upsert_tool(
            name.into(),
            Some(name.into()),
            Some(path.into()),
            Some(name.into()),
            Some("completed".into()),
            Some(serde_json::json!({"path":path})),
            Some(body),
            vec![],
        );
    }
    tr.append_assistant("已检查 **项目配置**，测试通过。");
    tr.context_used = 32_000;
    tr.context_window = 128_000;
    tr.total_cached_read = 8_000;
    tr.total_input = 2_000;
    app
}

/// 【TUI】【内核样本】无参数，返回含两类技能和未解锁工具的只读快照。
fn snapshot() -> SystemPromptSnapshot {
    let tool = ToolDefinitionSnapshot {
        name: "read".into(),
        namespace: "fs".into(),
        description: "读取工作区文件".into(),
        parameters_json: "{\"type\":\"object\"}".into(),
        estimated_tokens: 170,
        direct: true,
        unlocked: true,
    };
    SystemPromptSnapshot {
        session_id: "test".into(),
        model_label: "example/model".into(),
        api_protocol: "native".into(),
        execution_mode: "default".into(),
        tool_mode: "direct".into(),
        cwd: "/workspace".into(),
        frozen: true,
        instruction_file: None,
        system_prompt: concat!(
            "## 工作规则\n按项目规范编写代码。\n",
            "<sai_builtin_skills>builtin</sai_builtin_skills>\n",
            "<available_skills>design</available_skills>"
        )
        .into(),
        system_prompt_tokens: 192,
        direct_tools_tokens: 170,
        runtime_contexts: vec!["<runtime-context>项目提醒</runtime-context>".into()],
        direct_tools: vec![tool.clone()],
        deferred_tools: vec![ToolDefinitionSnapshot {
            direct: false,
            unlocked: false,
            name: "unavailable".into(),
            ..tool
        }],
        skills_summary: String::new(),
    }
}

/// 【TUI】【离屏绘制】按宽高绘制 app，返回按终端列宽还原的纯文本。
fn screen(app: &mut App, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    (0..h)
        .map(|y| {
            let mut line = String::new();
            let mut x = 0;
            while x < w {
                let symbol = buf[(x, y)].symbol();
                line.push_str(symbol);
                x += symbol.width().max(1) as u16;
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 【TUI】【鼠标点击】从 app 查找对应 action 的实际热区并点击，无返回值。
fn click(app: &mut App, action: Action) {
    let rect = app
        .context_inspector
        .as_ref()
        .unwrap()
        .layout
        .targets
        .iter()
        .find(|(_, a)| *a == action)
        .unwrap()
        .0;
    for kind in [
        MouseEventKind::Moved,
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: rect.x,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        });
    }
}

/// 【TUI】【快照与导航】无参数，验证真实命令分派、七分类、点击和折返，无返回值。
#[test]
fn live_snapshot_and_mouse_navigation() {
    let mut app = sample();
    let (tx, mut rx) = mpsc::unbounded_channel();
    app.client = Some(BackendHandle::dummy_for_test(tx));
    app.submit_text("/ctx info".into());
    assert!(
        matches!(rx.try_recv(),Ok(AcpCommand::InspectSystemPrompt{session_id}) if session_id=="test")
    );
    app.handle_acp_event(AcpEvent::SystemPromptSnapshot(snapshot()));
    let text = screen(&mut app, 42, 16);
    assert!(
        text.contains("32k / 128k") && text.contains("46%   360"),
        "{text}"
    );
    let text = screen(&mut app, 112, 20);
    assert!(text.contains("25.0%") && text.contains("80.0%") && text.contains("src/lib.rs"));
    let v = app.context_inspector.as_ref().unwrap();
    assert!(v.report.sums.iter().all(|n| *n > 0));
    assert!(!text.contains("系统提示词  系统提示词"));
    assert!(text.contains("32,000 / 128,000") && text.contains("96,000"));
    assert!(
        text.lines()
            .any(|s| s.contains("读取文件") && s.contains("46%   360"))
    );
    assert!(
        text.lines()
            .any(|s| s.contains("记忆与提醒") && s.contains("2%    13"))
    );
    assert_eq!(v.report.sums[Category::Tools as usize], 170);
    assert_eq!(
        v.report
            .items
            .iter()
            .filter(|i| i.category == Category::Skills)
            .count(),
        2
    );
    assert!(
        !v.report
            .items
            .iter()
            .any(|i| i.category == Category::System && i.text.contains("skills>"))
    );
    click(&mut app, Action::Category(5));
    screen(&mut app, 112, 20);
    click(&mut app, Action::Entry(0));
    assert!(screen(&mut app, 112, 20).contains("fn report()"));
    click(&mut app, Action::Next);
    assert!(app.context_inspector.as_ref().unwrap().detail.offset > 0);
    screen(&mut app, 112, 20);
    click(&mut app, Action::Back);
    screen(&mut app, 112, 20);
    click(&mut app, Action::Close);
    assert!(app.context_inspector.is_none() && app.prompt_viewer.is_none());
    assert!(rx.try_recv().is_err());
}

/// 【TUI】【迟到快照】无参数，验证关闭后或其他会话的回包不会弹出系统提示词，无返回值。
#[test]
fn delayed_snapshot_never_opens_a_reader() {
    let mut app = sample();
    let (tx, _rx) = mpsc::unbounded_channel();
    app.client = Some(BackendHandle::dummy_for_test(tx));
    app.submit_text("/context info".into());
    app.handle_key(KeyCode::Esc.into());
    app.handle_acp_event(AcpEvent::SystemPromptSnapshot(snapshot()));
    assert!(app.context_inspector.is_none() && app.prompt_viewer.is_none());
    app.submit_text("/ctx info".into());
    app.transcript.session_id = Some("other".into());
    app.handle_acp_event(AcpEvent::SystemPromptSnapshot(snapshot()));
    screen(&mut app, 80, 24);
    assert!(app.context_inspector.is_none() && app.prompt_viewer.is_none());
}

/// 【TUI】【窄屏检视】无参数，验证英文界面、搜索、粘贴隔离、超长内容翻页与复制，无返回值。
#[test]
fn narrow_external_search_and_long_content() {
    let mut app = sample();
    app.primary_host.is_builtin = false;
    app.tool_labels = UiLang::Semantic;
    let original = "中文\n".repeat(12_345);
    app.transcript.push_user(original.clone(), vec![]);
    let size = app.transcript.entries.len();
    app.editor.insert_char('x');
    app.submit_text("/context info".into());
    let text = screen(&mut app, 42, 16);
    assert!(text.contains("Visible history") && text.contains("Messages"));
    assert!(!text.contains('…'));
    assert!(text.contains("32k / 128k"));
    app.handle_key(KeyCode::Char('r').into());
    let refreshed = screen(&mut app, 42, 16);
    assert!(refreshed.contains("Refreshed") && refreshed.contains("/ Search"));
    app.handle_key(KeyCode::Char('/').into());
    app.handle_paste("中文".into());
    app.handle_key(KeyCode::Enter.into());
    assert_eq!(app.context_inspector.as_ref().unwrap().matches.len(), 1);
    app.handle_key(KeyCode::Enter.into());
    screen(&mut app, 42, 16);
    app.handle_key(KeyCode::End.into());
    screen(&mut app, 42, 16);
    let v = app.context_inspector.as_ref().unwrap();
    assert!(v.detail.pages > 1 && v.detail.page + 1 == v.detail.pages);
    assert_eq!(v.copy_text(), Some(original.as_str()));
    for (w, h) in [(1, 1), (24, 6), (28, 8), (90, 14), (180, 40)] {
        screen(&mut app, w, h);
    }
    app.handle_key(KeyCode::Char('q').into());
    assert_eq!(app.editor.text(), "x");
    assert_eq!(app.transcript.entries.len(), size);
}

/// 【TUI】【状态入口】无参数，验证状态菜单可往返浏览且快速刷新不会排队请求，无返回值。
#[test]
fn status_round_trip_and_refresh() {
    let mut app = sample();
    let (tx, mut rx) = mpsc::unbounded_channel();
    app.client = Some(BackendHandle::dummy_for_test(tx));
    app.submit_text("/status".into());
    let picker = app.picker.as_mut().unwrap();
    picker.selected = picker
        .items
        .iter()
        .position(|item| item.id == "context_info")
        .unwrap();
    app.handle_key(KeyCode::Enter.into());
    assert!(screen(&mut app, 90, 20).contains("正在读取内核快照"));
    app.handle_key(KeyCode::Char('r').into());
    assert!(rx.try_recv().is_ok() && rx.try_recv().is_err());
    app.handle_key(KeyCode::Char('s').into());
    assert!(app.picker.is_some() && app.context_inspector.is_none());
    app.handle_acp_event(AcpEvent::SystemPromptSnapshot(snapshot()));
    assert!(app.prompt_viewer.is_none());
    app.handle_key(KeyCode::Esc.into());
    app.submit_text("/system-prompt".into());
    assert!(matches!(
        rx.try_recv(),
        Ok(AcpCommand::InspectSystemPrompt { .. })
    ));
    app.handle_acp_event(AcpEvent::SystemPromptSnapshot(snapshot()));
    assert!(app.prompt_viewer.is_some());
}

/// 【TUI】【超时重试】无参数，验证重复回包不会累加明细或误开提示词阅读器，无返回值。
#[test]
fn expired_request_can_be_retried_without_duplicate_content() {
    let mut app = sample();
    let (tx, mut rx) = mpsc::unbounded_channel();
    app.client = Some(BackendHandle::dummy_for_test(tx));
    app.submit_text("/ctx info".into());
    let sent = Instant::now() - PROMPT_TIMEOUT;
    app.context_inspector.as_mut().unwrap().loading = Some(sent);
    app.context_requests.values_mut().next().unwrap().sent = sent;
    assert!(screen(&mut app, 90, 20).contains("快照超时"));
    app.handle_key(KeyCode::Char('r').into());
    assert!(rx.try_recv().is_ok() && rx.try_recv().is_ok());
    app.handle_acp_event(AcpEvent::SystemPromptSnapshot(snapshot()));
    app.handle_key(KeyCode::Char('q').into());
    app.handle_acp_event(AcpEvent::SystemPromptSnapshot(snapshot()));
    assert!(app.prompt_viewer.is_none() && app.context_requests.is_empty());
}
/// 【TUI】【对话折叠】无参数，验证上下文对话区仅展示用户与最终助手正文，工具细节折叠进过程项。
///
/// 输入:
/// - 无
///
/// 输出:
/// - 无
#[test]
fn context_conversation_shows_user_and_final_reply_with_folded_process() {
    let mut app = sample();
    app.primary_host.is_builtin = false;
    let tr = &mut app.transcript;
    tr.push_user("请检查配置并运行测试".into(), vec![]);
    tr.append_thought("先读取配置文件".into());
    tr.upsert_tool(
        "fold-t1".into(),
        Some("read".into()),
        Some("read src/lib.rs".into()),
        Some("read".into()),
        Some("completed".into()),
        Some(serde_json::json!({"path":"src/lib.rs","marker":"raw-arg-secret"})),
        Some("fn report() {}".into()),
        vec![],
    );
    tr.append_assistant("中间回复：先看一下测试结果。".into());
    tr.upsert_tool(
        "fold-t2".into(),
        Some("bash".into()),
        Some("cargo test".into()),
        Some("execute".into()),
        Some("completed".into()),
        Some(serde_json::json!({"command":"cargo test"})),
        Some("ok".into()),
        vec![],
    );
    tr.append_assistant("最终答复：配置与测试均已通过。".into());
    app.submit_text("/context info".into());
    let v = app.context_inspector.as_ref().unwrap();
    let conversation: Vec<_> = v
        .report
        .items
        .iter()
        .filter(|item| item.category == Category::Conversation)
        .collect();
    assert!(
        conversation
            .iter()
            .any(|item| item.title.contains("用户") && item.title.contains("请检查配置")),
        "用户消息应直接展示"
    );
    assert!(
        conversation
            .iter()
            .any(|item| item.title.contains("助手") && item.title.contains("最终答复")),
        "最终助手正文应直接展示"
    );
    assert!(
        !conversation
            .iter()
            .any(|item| item.title.contains("中间回复") && item.title.contains("助手")),
        "中间助手回复不应作为独立可见条目"
    );
    let folded = conversation
        .iter()
        .find(|item| item.title.contains("过程") && item.title.contains("已折叠"))
        .expect("工具调用与中间过程应汇聚为折叠过程项");
    assert!(
        folded.text.contains("raw-arg-secret") && folded.text.contains("中间回复："),
        "折叠过程详情仍应保留工具参数与中间回复以便点开查看"
    );
}

/// 【TUI】【趋势曲线】无参数，验证上下文变化曲线渲染、请求悬停与请求详情文本。
///
/// 输入:
/// - 无
///
/// 输出:
/// - 无
#[test]
fn context_trend_curve_renders_and_hover_shows_request_detail() {
    let mut app = sample();
    app.primary_host.is_builtin = false;
    for used in [8_000_u64, 16_000, 32_000, 24_000] {
        app.transcript.record_context_usage(used, 128_000);
    }
    app.submit_text("/context info".into());
    let text = screen(&mut app, 100, 26);
    assert!(
        text.contains("上下文变化") && text.contains("4 个请求"),
        "趋势面板应展示标题与请求数量:
{text}"
    );
    assert!(
        text.chars()
            .any(|ch| ('\u{2800}'..='\u{28ff}').contains(&ch)),
        "趋势曲线应使用盲文点阵绘制:
{text}"
    );
    let rect = app
        .context_inspector
        .as_ref()
        .unwrap()
        .layout
        .targets
        .iter()
        .find_map(|(rect, action)| (*action == Action::TrendPoint(1)).then_some(*rect))
        .expect("趋势曲线请求点应注册悬停命中区");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: rect.x,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    });
    let hovered = screen(&mut app, 100, 26);
    assert!(
        hovered.contains("第 2 个请求") && hovered.contains("16k / 128k"),
        "悬停趋势点应展示该请求的上下文用量详情:
{hovered}"
    );
}

/// 【TUI】【滚动条】无参数，验证条目列表与正文详情绘制滚动条并支持点击、拖拽定位，无返回值。
#[test]
fn content_scrollbar_renders_and_drags_scroll_position() {
    let mut app = sample();
    app.primary_host.is_builtin = false;
    for i in 0..30 {
        app.transcript.push_user(format!("额外消息 {i}"), vec![]);
    }
    app.transcript
        .push_user("长文段落内容\n".repeat(160), vec![]);
    app.submit_text("/context info".into());
    screen(&mut app, 96, 20);

    // 1. 【TUI】【条目滚动条】全部条目超过可见行时显示轨道，点击底部跳到列表末尾
    app.handle_key(KeyCode::Char('0').into());
    let list = screen(&mut app, 96, 20);
    assert!(
        list.contains('┃') && list.contains('│'),
        "条目列表应显示滚动条:\n{list}"
    );
    let bar = app.context_inspector.as_ref().unwrap().layout.content_bar;
    assert!(bar.height > 4 && bar.width == 1);
    let bottom = bar.y + bar.height - 1;
    for (kind, row) in [
        (MouseEventKind::Down(MouseButton::Left), bottom),
        (MouseEventKind::Up(MouseButton::Left), bottom),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: bar.x,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }
    assert!(app.context_inspector.as_ref().unwrap().selected > 10);

    // 2. 【TUI】【拖拽】按住滑块拖回顶部后选中项回到首行
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: bar.x,
            row: bar.y,
            modifiers: KeyModifiers::NONE,
        });
    }
    assert_eq!(app.context_inspector.as_ref().unwrap().selected, 0);

    // 3. 【TUI】【详情滚动条】超长正文在详情页显示滚动条，点击底部可滚到末尾
    app.handle_key(KeyCode::Char('/').into());
    app.handle_paste("长文段落内容".into());
    app.handle_key(KeyCode::Enter.into());
    assert_eq!(app.context_inspector.as_ref().unwrap().matches.len(), 1);
    app.handle_key(KeyCode::Enter.into());
    let detail = screen(&mut app, 96, 20);
    assert!(
        detail.contains('┃') && detail.contains('│'),
        "详情正文应显示滚动条:\n{detail}"
    );
    let bar = app.context_inspector.as_ref().unwrap().layout.content_bar;
    let bottom = bar.y + bar.height - 1;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: bar.x,
        row: bottom,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: bar.x,
        row: bottom,
        modifiers: KeyModifiers::NONE,
    });
    assert!(app.context_inspector.as_ref().unwrap().detail.offset > 0);
    let after = screen(&mut app, 96, 20);
    assert!(after.contains("长文段落内容"));
}
