//! 【TUI】【国际化基础单元测试】校验语言切换、轮次结束行本地化、横幅/选项本地化与双语命令清单。

use super::commands::{help_rows, local_commands};
use super::{UiLang, is_en, localize_banner, localize_builtin_choice_desc, localize_done_line, t};

/// 判断文本中是否包含任意中文汉字（CJK 统一表意文字）。
pub(crate) fn contains_cjk(text: &str) -> bool {
    text.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

#[test]
fn done_line_and_banner_localize_cleanly_in_english() {
    assert!(!is_en(UiLang::Zh));
    assert!(is_en(UiLang::Semantic));
    assert_eq!(t(UiLang::Zh, "中文", "English"), "中文");
    assert_eq!(t(UiLang::Semantic, "中文", "English"), "English");

    let done = "▣ 14:20 · Gemini 4 · 12.3s · 首字 1.2s · 48.0 tok/s · 已中断";
    let done_en = localize_done_line(done, UiLang::Semantic);
    assert!(done_en.contains("TTFT 1.2s"), "got: {done_en}");
    assert!(done_en.contains("Cancelled"), "got: {done_en}");
    assert!(
        !contains_cjk(&done_en),
        "unexpected CJK in done line: {done_en}"
    );

    for raw in [
        "sai-kernel (内置内核)",
        "等待握手…",
        "连接中…",
        "Demo 预览模式（内置样例）",
        "正在连接 Codex…",
    ] {
        let out = localize_banner(raw, UiLang::Semantic);
        assert!(
            !contains_cjk(&out),
            "unexpected CJK in banner `{raw}` -> `{out}`"
        );
    }
}

#[test]
fn builtin_choice_descriptions_and_command_lists_have_no_cjk_in_english() {
    for raw in [
        "只读自动放行，修改文件与执行命令前请求确认",
        "自动放行文件编辑与写入，执行命令前请求确认",
        "全自动免审批模式，直接放行所有文件修改与命令执行",
        "只读规划模式，禁止修改文件与执行命令",
        "关闭显式推理思考",
        "推理深度 high (budget ~16384)",
        "生效上下文 300k · 模型容量 1M · 甜点推荐",
        "模型最大 200k，实际按 200k 生效",
        "anthropic [anthropic-messages] · 200k ctx · 思考 · 可用",
        "openai [openai-responses] · 400k ctx · 未配置凭据",
    ] {
        let out = localize_builtin_choice_desc(raw, UiLang::Semantic);
        assert!(
            !contains_cjk(&out),
            "unexpected CJK in choice desc `{raw}` -> `{out}`"
        );
    }

    for (cmd, desc) in local_commands(UiLang::Semantic) {
        assert!(!contains_cjk(cmd), "unexpected CJK in cmd `{cmd}`");
        assert!(
            !contains_cjk(desc),
            "unexpected CJK in cmd `{cmd}` desc: `{desc}`"
        );
    }
    assert!(
        local_commands(UiLang::Semantic)
            .iter()
            .any(|(cmd, _)| *cmd == "lang"),
        "expected /lang in LOCAL_COMMANDS_EN"
    );
    assert!(
        !local_commands(UiLang::Zh)
            .iter()
            .any(|(cmd, _)| *cmd == "tools")
            && !local_commands(UiLang::Semantic)
                .iter()
                .any(|(cmd, _)| *cmd == "tools"),
        "language toggle should be unified on /lang without duplicate local /tools entry"
    );

    for (key, desc) in help_rows(UiLang::Semantic) {
        assert!(!contains_cjk(key), "unexpected CJK in help key `{key}`");
        assert!(!contains_cjk(desc), "unexpected CJK in help desc `{desc}`");
    }

    for &owner in super::command_args::ALL_SUBCOMMAND_OWNERS {
        if let Some(cat) = super::command_args::command_category_badge(owner, UiLang::Semantic) {
            assert!(
                !contains_cjk(cat),
                "unexpected CJK in EN category `{cat}` for `{owner}`"
            );
        }
        let specs = super::command_args::command_subcommands(owner);
        assert!(!specs.is_empty(), "expected subcommands for `{owner}`");
        for spec in specs {
            assert!(
                !contains_cjk(spec.args),
                "unexpected CJK in arg `{}`",
                spec.args
            );
            assert!(
                !contains_cjk(spec.description(UiLang::Semantic)),
                "unexpected CJK in EN arg desc for `{owner} {}`: `{}`",
                spec.args,
                spec.description(UiLang::Semantic)
            );
        }
    }
    assert!(!contains_cjk(super::command_args::arg_category_badge(
        UiLang::Semantic
    )));
}

fn render_app_text(app: &mut crate::app::App, width: u16, height: u16) -> String {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
        .expect("init test terminal");
    term.draw(|f| app.render(f)).expect("render frame");
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn make_english_app() -> crate::app::App {
    crate::theme::init(crate::theme::ThemePreset::MiyuLavender, true);
    let mut app = crate::app::App::new(None, "/tmp/sai-i18n-test".into(), None, true, false);
    app.tool_labels = UiLang::Semantic;
    app.connecting = false;
    app.fallback_model_name = "claude-sonnet-4".into();
    app.transcript.session_id = Some("sess-en-01".into());
    app
}

fn submit_line(app: &mut crate::app::App, text: &str) {
    app.editor.clear();
    app.editor.insert_str(text);
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    ));
}

#[test]
fn lang_slash_command_switches_language_without_cjk_in_english() {
    let mut app = make_english_app();
    app.tool_labels = UiLang::Zh;

    // 1. `/lang en` 切到英文且提示语无中文残留
    submit_line(&mut app, "/lang en");
    assert_eq!(app.tool_labels, UiLang::Semantic);
    let en_screen = render_app_text(&mut app, 110, 32);
    assert!(
        !contains_cjk(&en_screen),
        "CJK leaked on home screen after `/lang en`:\n{en_screen}"
    );

    // 2. `/lang toggle` 切回中文，`/language en` 再次切回英文
    submit_line(&mut app, "/lang toggle");
    assert_eq!(app.tool_labels, UiLang::Zh);
    submit_line(&mut app, "/language en");
    assert_eq!(app.tool_labels, UiLang::Semantic);
}

#[test]
fn english_home_chat_and_drawers_render_without_cjk_leaks() {
    use crate::acp::{
        AcpEvent, ElicitationField, ElicitationFieldKind, ElicitationOption, ElicitationRequest,
        PermissionOption, PermissionRequest, SessionSummary,
    };

    // 1. 首页（含最近会话列表与连接中态）
    let mut home_app = make_english_app();
    home_app.recent_sessions = vec![SessionSummary {
        session_id: "sess-prev-1".into(),
        cwd: "/tmp/sai-i18n-test".into(),
        title: "Refactor auth middleware".into(),
        updated_at: "2026-12-06T00:00:00Z".into(),
        backend: "builtin".into(),
        parent_session_id: None,
    }];
    let home_idle = render_app_text(&mut home_app, 110, 34);
    assert!(
        !contains_cjk(&home_idle),
        "CJK leaked on English home:\n{home_idle}"
    );

    home_app.connecting = true;
    let home_conn = render_app_text(&mut home_app, 110, 34);
    assert!(
        !contains_cjk(&home_conn),
        "CJK leaked on English connecting home:\n{home_conn}"
    );

    // 2. 斜杠命令补全抽屉
    home_app.connecting = false;
    home_app.editor.insert_str("/");
    let comp_screen = render_app_text(&mut home_app, 110, 34);
    assert!(
        !contains_cjk(&comp_screen),
        "CJK leaked in English completion menu:\n{comp_screen}"
    );
    home_app.editor.clear();

    // 3. 对话时间线（含用户消息、思考、工具卡片、中断结束行、侧边栏、底栏与待发队列）
    let mut chat_app = make_english_app();
    chat_app.transcript.title = Some("Fix TUI i18n".into());
    chat_app
        .transcript
        .push_user("Please verify tests".into(), Vec::new());
    chat_app.transcript.append_thought("Checking module layout");
    chat_app.transcript.upsert_tool(
        "call-1".into(),
        Some("read_file".into()),
        Some("src/main.rs".into()),
        Some("read".into()),
        Some("completed".into()),
        Some(serde_json::json!({"path": "src/main.rs"})),
        Some("fn main() {}".into()),
        Vec::new(),
    );
    chat_app
        .transcript
        .append_assistant("All checks are green.");
    chat_app
        .transcript
        .finish_turn("claude-sonnet-4", "cancelled", None);
    let chat_screen = render_app_text(&mut chat_app, 120, 36);
    assert!(
        !contains_cjk(&chat_screen),
        "CJK leaked in English chat screen:\n{chat_screen}"
    );
    assert!(
        chat_screen.contains("Cancelled"),
        "expected localized Cancelled done_line in:\n{chat_screen}"
    );

    // 4. 权限确认抽屉与代理提问抽屉
    chat_app.handle_acp_event(AcpEvent::PermissionRequested(PermissionRequest {
        rpc_id: serde_json::json!(1),
        session_id: "sess-en-01".into(),
        tool_call_id: "call-perm".into(),
        title: "Run cargo test".into(),
        kind: "execute".into(),
        raw_input: Some(serde_json::json!({"command": "cargo test"})),
        options: vec![
            PermissionOption {
                option_id: "allow".into(),
                name: "Allow once".into(),
                kind: "allow_once".into(),
            },
            PermissionOption {
                option_id: "deny".into(),
                name: "Deny".into(),
                kind: "reject_once".into(),
            },
        ],
        audit_escalation: None,
    }));
    let perm_screen = render_app_text(&mut chat_app, 110, 34);
    assert!(
        !contains_cjk(&perm_screen),
        "CJK leaked in English permission drawer:\n{perm_screen}"
    );
    chat_app.permission = None;

    chat_app.handle_acp_event(AcpEvent::ElicitationRequested(ElicitationRequest {
        rpc_id: serde_json::json!(2),
        session_id: "sess-en-01".into(),
        elicitation_id: "el-1".into(),
        mode: "form".into(),
        message: "Choose target".into(),
        url: None,
        fields: vec![ElicitationField {
            key: "env".into(),
            title: "Target environment".into(),
            description: "Pick one option".into(),
            required: true,
            kind: ElicitationFieldKind::SingleSelect(vec![ElicitationOption {
                value: "staging".into(),
                label: "Staging".into(),
                description: "Pre-production cluster".into(),
            }]),
            other_key: None,
            other_title: String::new(),
        }],
    }));
    let elic_screen = render_app_text(&mut chat_app, 110, 34);
    assert!(
        !contains_cjk(&elic_screen),
        "CJK leaked in English elicitation drawer:\n{elic_screen}"
    );
}

#[test]
fn english_pickers_modals_and_viewers_render_without_cjk_leaks() {
    let mut app = make_english_app();

    // 1. 常用选择器弹窗（help / status / theme / resume / queue / acp）
    for cmd in ["/help", "/status", "/theme", "/resume", "/queue", "/acp"] {
        submit_line(&mut app, cmd);
        let screen = render_app_text(&mut app, 110, 34);
        assert!(
            !contains_cjk(&screen),
            "CJK leaked in English picker `{cmd}`:\n{screen}"
        );
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ));
    }

    // 2. `/connect` 向导第 1 步、全目录浮层、第 2 步简洁/失败态与第 3 步模型列表
    submit_line(&mut app, "/connect");
    let conn_step1 = render_app_text(&mut app, 110, 34);
    assert!(conn_step1.contains("Connect Provider") && conn_step1.contains("Search providers"));
    assert!(
        !contains_cjk(&conn_step1),
        "CJK leaked in English /connect step 1:\n{conn_step1}"
    );
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    ));
    let conn_step2 = render_app_text(&mut app, 110, 34);
    assert!(conn_step2.contains("Show advanced") && !conn_step2.contains("Base URL"));
    assert!(
        !contains_cjk(&conn_step2),
        "CJK leaked in English /connect step 2:\n{conn_step2}"
    );
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('e'),
        crossterm::event::KeyModifiers::CONTROL,
    ));
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('m'),
        crossterm::event::KeyModifiers::CONTROL,
    ));
    let conn_step2_adv = render_app_text(&mut app, 110, 34);
    assert!(conn_step2_adv.contains("Hide advanced") && conn_step2_adv.contains("Model ID"));
    assert!(
        !contains_cjk(&conn_step2_adv),
        "CJK leaked in English /connect step 2 advanced:\n{conn_step2_adv}"
    );
    if let Some(modal) = &mut app.connect_modal {
        modal.step = crate::app::ConnectStep::SelectModels {
            origin_form: None,
            provider_id: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            api: crate::kernel::ai::WireApi::OpenAiResponses,
            api_key: "sk-demo".into(),
            models: vec![crate::kernel::discovery::DiscoveredModel {
                id: "gpt-5".into(),
                name: "GPT-5".into(),
                context_window: 256_000,
                max_tokens: 16_384,
                reasoning: true,
                thinking_levels: vec![
                    crate::kernel::ai::ThinkingLevel::Off,
                    crate::kernel::ai::ThinkingLevel::High,
                ],
                supports_images: true,
                selected: true,
                ..crate::kernel::discovery::DiscoveredModel::default()
            }],
            default_model_id: Some("gpt-5".into()),
            selected_row: 0,
            filter: String::new(),
            filtering: false,
            probe_kind: crate::app::ProbeSuccessKind::Listed { total: 1 },
        };
    }
    let conn_step3 = render_app_text(&mut app, 110, 34);
    assert!(conn_step3.contains("Models 1/1") && conn_step3.contains("[Default]"));
    assert!(
        !contains_cjk(&conn_step3),
        "CJK leaked in English /connect step 3:\n{conn_step3}"
    );
    app.connect_modal = None;

    // 3. `/goal` 表单弹窗
    submit_line(&mut app, "/goal");
    let goal_screen = render_app_text(&mut app, 110, 34);
    assert!(
        !contains_cjk(&goal_screen),
        "CJK leaked in English /goal modal:\n{goal_screen}"
    );
    app.goal_modal = None;

    // 4. `/system-prompt` 离屏阅读器
    submit_line(&mut app, "/system-prompt");
    let prompt_screen = render_app_text(&mut app, 110, 34);
    assert!(
        !contains_cjk(&prompt_screen),
        "CJK leaked in English /system-prompt viewer:\n{prompt_screen}"
    );
    app.prompt_viewer = None;

    // 5. `/jev` 离屏管理视图
    submit_line(&mut app, "/jev");
    let jev_screen = render_app_text(&mut app, 110, 34);
    assert!(
        !contains_cjk(&jev_screen),
        "CJK leaked in English /jev manager:\n{jev_screen}"
    );
    app.knowledge_manager = None;
}
