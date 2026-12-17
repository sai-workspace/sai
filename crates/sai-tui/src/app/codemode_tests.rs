//! 【Code Mode】【TUI 端到端集成测试】校验 `/codemode` 离屏配置页交互、持久化、
//! 快捷子命令、侧栏徽标、流光工作状态与 `exec`/`wait` JS 工具卡片渲染及无损划词复制。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;

use crate::app::App;
use crate::app::codemode_config_ui::sidebar_badge_for_mode;
use crate::app::knowledge_manager::KnowledgeTab;
use crate::i18n::UiLang;
use crate::kernel::config_store::{load_tool_policy, read_models_file};
use crate::kernel::tools::exposure::{DEFAULT_CODE_MODE_YIELD_MS, ToolMode};
use crate::ui::activity::infer_work_status_styled;
use crate::ui::selection::TextSelection;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn render_text(app: &mut App, w: u16, h: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut term = Terminal::new(TestBackend::new(w, h)).expect("init test terminal");
    term.draw(|f| app.render(f)).expect("render frame");
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            let step = UnicodeWidthStr::width(sym).max(1) as u16;
            x = x.saturating_add(step);
        }
        out.push('\n');
    }
    out
}

#[test]
fn codemode_panel_roundtrip_persists_and_renders_bilingual() {
    crate::theme::init(crate::theme::ThemePreset::MiyuLavender, true);
    let root = std::env::temp_dir().join(format!(
        "sai-tui-codemode-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&root);
    let models_path = root.join("models.json");
    std::fs::write(&models_path, r#"{"providers":{}}"#).unwrap();

    let mut app = App::new(None, root.display().to_string(), None, true, false);
    app.primary_host.is_builtin = true;
    app.primary_host.builtin_launch.models_path = Some(models_path.clone());
    app.connecting = false;
    app.transcript.session_id = Some("sess-cm-1".into());

    // 1. `/codemode` 打开离屏管理视图并自动聚焦 `[CodeMode]` 标签页
    app.submit_text("/codemode".into());
    assert_eq!(
        app.knowledge_manager.as_ref().map(|m| m.tab),
        Some(KnowledgeTab::CodeMode)
    );
    let zh_frame = render_text(&mut app, 118, 32);
    assert!(
        zh_frame.contains("CodeMode"),
        "expected CodeMode tab in frame"
    );
    assert!(
        zh_frame.contains("tools.mode"),
        "expected tools.mode preview"
    );

    // 2. Space 循环切换 Direct -> CodeMode -> CodeModeOnly 并实时持久化到 agent.json
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(
        load_tool_policy(Some(&models_path)).mode,
        ToolMode::CodeMode
    );
    assert_eq!(sidebar_badge_for_mode(app.current_code_mode()), Some("CM"));

    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(
        load_tool_policy(Some(&models_path)).mode,
        ToolMode::CodeModeOnly
    );
    assert_eq!(
        sidebar_badge_for_mode(app.current_code_mode()),
        Some("CM-Only")
    );

    // 3. Down 选中 deferNonCore 并切换为 true
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Char(' ')));
    assert!(load_tool_policy(Some(&models_path)).defer_non_core);

    // 4. Down 选中 defaultExecYieldTimeMs，先步进增大再精确输入 15000 保存
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Right));
    assert_eq!(
        load_tool_policy(Some(&models_path)).effective_exec_yield_time_ms(),
        DEFAULT_CODE_MODE_YIELD_MS + 5_000
    );
    app.handle_key(key(KeyCode::Enter));
    assert!(
        app.knowledge_manager
            .as_ref()
            .is_some_and(|m| m.codemode.editor.is_some())
    );
    // 清空原值并输入 15000
    app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    for ch in "15000".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    let _ = render_text(&mut app, 118, 32);
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(
        load_tool_policy(Some(&models_path)).effective_exec_yield_time_ms(),
        15_000
    );

    // 5. 英文模式下渲染无任何残留中文汉字
    app.toast = None;
    app.tool_labels = UiLang::Semantic;
    let en_frame = render_text(&mut app, 118, 32);
    assert!(
        !en_frame
            .chars()
            .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
        "unexpected CJK in EN CodeMode frame:\n{en_frame}"
    );
    let _ = render_text(&mut app, 70, 22);

    // 6. 重置全部字段后 agent.json -> tools 自动清理为 None
    app.handle_key(key(KeyCode::Char('0')));
    app.handle_key(key(KeyCode::Up));
    app.handle_key(key(KeyCode::Char('0')));
    app.handle_key(key(KeyCode::Up));
    app.handle_key(key(KeyCode::Char('0')));
    assert!(read_models_file(&models_path).unwrap().tools.is_none());

    app.handle_key(key(KeyCode::Esc));
    assert!(app.knowledge_manager.is_none());

    // 7. 快捷斜杠命令与别名落盘验证 + 侧栏徽标展示
    app.submit_text("/code-mode only".into());
    assert_eq!(
        load_tool_policy(Some(&models_path)).mode,
        ToolMode::CodeModeOnly
    );
    app.transcript.push_user("hello".into(), Vec::new());
    let main_frame = render_text(&mut app, 140, 32);
    assert!(
        main_frame.contains("CM-Only"),
        "expected CM-Only badge in sidebar:\n{main_frame}"
    );
    app.submit_text("/codemode off".into());
    assert_eq!(load_tool_policy(Some(&models_path)).mode, ToolMode::Direct);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn codemode_tool_card_activity_and_lossless_copy() {
    crate::theme::init(crate::theme::ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/sai-cm-card".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("sess-cm-card".into());
    app.transcript.push_user("inspect repo".into(), Vec::new());

    // 1. 运行中 exec 工具显示 Code Mode 专属流光状态（中英双语）
    let long_js = "// @exec: {\"yield_time_ms\": 15000}\nconst items = await tools.search_files({ pattern: \"src/main.rs\", glob: \"crates/sai-tui/src/ui/rows/code_mode.rs\" });\nconsole.log(items.length);";
    app.transcript.upsert_tool(
        "cm-1".into(),
        Some("exec".into()),
        Some("exec: search_files".into()),
        Some("code_mode".into()),
        Some("in_progress".into()),
        Some(json!({ "code": long_js })),
        None,
        Vec::new(),
    );
    assert_eq!(
        infer_work_status_styled(&app.transcript, UiLang::Zh),
        "Code Mode 编排中"
    );
    assert_eq!(
        infer_work_status_styled(&app.transcript, UiLang::Semantic),
        "Running Code Mode"
    );

    // 2. 完成后展开卡片，校验 JS 徽标、cell-1 标识与 wait 终止卡片渲染
    app.transcript.upsert_tool(
        "cm-1".into(),
        None,
        None,
        None,
        Some("completed".into()),
        None,
        Some("cell-1 completed (12ms)\nstdout:\n3".into()),
        Vec::new(),
    );
    app.transcript.upsert_tool(
        "cm-2".into(),
        Some("wait".into()),
        Some("wait: cell-1".into()),
        Some("code_mode".into()),
        Some("completed".into()),
        Some(json!({ "cell_id": "cell-1", "terminate": true })),
        Some("cell-1 terminated".into()),
        Vec::new(),
    );
    for entry in &mut app.transcript.entries {
        if let crate::transcript::EntryKind::Tool { expanded, .. } = &mut entry.kind {
            *expanded = true;
        }
    }

    let screen = render_text(&mut app, 76, 30);
    assert!(
        screen.contains("JS · 2L"),
        "expected JS line count badge:\n{screen}"
    );
    assert!(
        screen.contains("cell-1"),
        "expected cell-1 badge:\n{screen}"
    );
    assert!(
        screen.contains("@exec · yield=15000ms"),
        "expected pragma summary:\n{screen}"
    );
    assert!(
        screen.contains("终止 Cell"),
        "expected terminate badge:\n{screen}"
    );

    // 3. 划词复制跨越软折行的 JS 代码行时不得丢失任何空格
    let body = app.last_hits.body_text;
    let sel = TextSelection {
        anchor: (body.x, body.y),
        head: (
            body.right().saturating_sub(1),
            body.bottom().saturating_sub(1),
        ),
        zone: body,
    };
    let copied = app.last_hits.extract_selection(sel);
    assert!(
        copied.contains("const items = await tools.search_files({ pattern: \"src/main.rs\", glob: \"crates/sai-tui/src/ui/rows/code_mode.rs\" });"),
        "soft-wrapped JS line lost characters or spaces when copied:\n{copied}"
    );
}
