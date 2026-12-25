//! 【终端侧栏】【模型信息】验证精简后的单行模型展示、语言切换和侧栏热区。

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

use crate::acp::{AcpEvent, ConfigChoice, ConfigOption, SessionUpdate};
use crate::app::App;
use crate::i18n::UiLang;
use crate::theme::{self, ThemePreset};

/// 【终端侧栏】【会话信息】无参数，返回已进入对话界面且开启侧栏的测试会话。
fn chat() -> App {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/project".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("test".into());
    app.transcript.push_user("检查项目".into(), Vec::new());
    app.tool_labels = UiLang::Zh;
    app
}

/// 【终端侧栏】【会话信息】用模型标识 value 更新 app，按 width 列渲染并返回侧栏内容。
fn render_model(app: &mut App, value: &str, width: u16) -> Vec<String> {
    render_model_height(app, value, width, 28)
}

/// 【终端侧栏】【会话信息】用模型标识 value 更新 app，按 width 列与 height 行渲染并返回侧栏内容。
fn render_model_height(app: &mut App, value: &str, width: u16, height: u16) -> Vec<String> {
    // 1. 【终端侧栏】【模型切换】显示名称固定，验证模型名称取自模型标识末段
    app.handle_acp_event(AcpEvent::Update {
        session_id: "test".into(),
        update: SessionUpdate::ConfigOptions(vec![ConfigOption {
            id: "custom_model".into(),
            name: "Model".into(),
            category: "model".into(),
            current_value: value.into(),
            options: vec![ConfigChoice {
                value: value.into(),
                name: "Shared model".into(),
                description: String::new(),
            }],
        }]),
    });

    // 2. 【终端侧栏】【会话信息】只检查侧栏，排除底栏和正文的干扰
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let area = app.last_hits.sidebar.area;
    (area.y..area.bottom())
        .map(|y| {
            app.last_hits
                .screen_snapshot
                .slice_row_text(y, area.x + 2, area.right() - 1)
        })
        .collect()
}

/// 【终端侧栏】【紧凑排版】无参数，验证紧凑与常规高度均展示模型名、供应商与分组，无返回值。
#[test]
fn compact_and_normal_headers_render_model_provider_and_group() {
    let mut app = chat();
    let compact = render_model_height(&mut app, "relay/source/deepseek-v4", 130, 26);
    assert!(
        compact
            .iter()
            .any(|s| s.trim_start().starts_with("模型 ") && s.contains("deepseek-v4")),
        "compact header should show single model line: {compact:?}"
    );
    assert!(
        compact
            .iter()
            .any(|s| s.trim_start().starts_with("供应商 ") && s.contains("relay"))
    );
    assert!(
        compact
            .iter()
            .any(|s| s.trim_start().starts_with("分组 ") && s.contains("source"))
    );
    assert!(!compact.iter().any(|s| s.contains("模型路由")));

    let full = render_model_height(&mut app, "relay/source/deepseek-v4", 130, 28);
    let model_rows: Vec<&String> = full
        .iter()
        .filter(|s| s.trim_start().starts_with("模型 "))
        .collect();
    assert_eq!(model_rows.len(), 1, "only one model row expected: {full:?}");
    assert!(model_rows[0].contains("deepseek-v4"));
    assert!(full.iter().any(|s| s.contains("relay")));
    assert!(full.iter().any(|s| s.contains("source")));
    assert!(!full.iter().any(|s| s.contains("relay/source/deepseek-v4")));
}

/// 【终端侧栏】【模型切换】无参数，验证模型行随当前模型更新、双语标签正确且上下文点击区域可用，无返回值。
#[test]
fn model_line_follows_current_model_and_preserves_context_hits() {
    let mut app = chat();
    app.primary_host.is_builtin = false;
    app.transcript.context_window = 64_000;
    app.tier = Some("Pro".into());

    // 1. 【终端侧栏】【会话信息】裸模型只显示单行模型名
    let plain = render_model(&mut app, "model-a", 130);
    assert!(
        plain
            .iter()
            .any(|s| s.trim_start().starts_with("模型 ") && s.contains("model-a"))
    );
    let context_y = app.last_hits.sidebar.context_area.y;
    assert!(context_y > 0);

    // 2. 【终端侧栏】【会话信息】带供应商与分组的模型展示模型名、供应商与分组
    let zh = render_model(&mut app, "relay/source/model-b", 130);
    assert!(
        zh.iter()
            .any(|s| s.trim_start().starts_with("模型 ") && s.contains("model-b"))
    );
    assert!(
        zh.iter()
            .any(|s| s.trim_start().starts_with("供应商 ") && s.contains("relay"))
    );
    assert!(
        zh.iter()
            .any(|s| s.trim_start().starts_with("分组 ") && s.contains("source"))
    );
    assert!(zh.iter().any(|s| s.contains("Pro")));
    assert!(app.last_hits.sidebar.context_area.y >= context_y);

    // 3. 【终端侧栏】【模型切换】切换语言后显示英文 Model，且不再出现旧模型名
    app.tool_labels = UiLang::Semantic;
    let en = render_model(&mut app, "cloud/model-c", 130);
    assert!(
        en.iter()
            .any(|s| s.trim_start().starts_with("Model ") && s.contains("model-c"))
    );
    assert!(!en.iter().any(|s| s.contains("Route")));
    assert!(
        en.iter()
            .any(|s| s.trim_start().starts_with("Provider ") && s.contains("cloud"))
    );
    assert!(
        en.iter()
            .any(|s| s.trim_start().starts_with("Group ") && s.contains("Default"))
    );
    assert!(!en.iter().any(|s| s.contains("relay")));
    for unknown in ["", "model", "/model", "cloud/"] {
        let side = render_model(&mut app, unknown, 130);
        assert!(!side.iter().any(|s| s.contains("Provider")));
        assert!(!side.iter().any(|s| s.contains("Route")));
    }
}

/// 【终端侧栏】【多级分组】无参数，验证多段渠道路径只展示供应商与分组，不展示完整路由，无返回值。
#[test]
fn nested_group_is_shown_without_full_route() {
    let mut app = chat();
    let side = render_model(&mut app, "relay/team/source/model-x", 130);
    assert!(
        side.iter()
            .any(|s| s.trim_start().starts_with("模型 ") && s.contains("model-x"))
    );
    assert!(
        side.iter()
            .any(|s| s.trim_start().starts_with("分组 ") && s.contains("team/source"))
    );
    assert!(!side.iter().any(|s| s.contains("relay/team/source/model-x")));
}

/// 【终端侧栏】【模型更新】无参数，验证模型行替换旧模型名且不残留初始 tier 供应商，无返回值。
#[test]
fn model_line_replaces_previous_model_and_tier_provider() {
    let mut app = chat();
    app.tier = Some("openai".into());
    let initial = render_model(&mut app, "openai/gpt-a", 130);
    assert!(initial.iter().any(|s| s.contains("gpt-a")));
    let updated = render_model(&mut app, "relay/claude-b", 130);
    assert!(updated.iter().any(|s| s.contains("claude-b")));
    assert!(!updated.iter().any(|s| s.contains("gpt-a")));
    assert!(!updated.iter().any(|s| s.contains("openai")));
}

/// 【终端侧栏】【窄屏显示】无参数，验证超长模型名按侧栏内宽截断并保留省略号，无返回值。
#[test]
fn long_model_name_is_clipped_to_the_sidebar() {
    let mut app = chat();
    let side = render_model(&mut app, "relay/华北专用模型供应商长名称测试模型", 115);
    let row = side
        .iter()
        .find(|s| s.trim_start().starts_with("模型 "))
        .expect("model row should exist");
    assert!(
        row.starts_with("模型 ") && row.contains("华北") && row.trim_end().ends_with('…'),
        "{row}"
    );
    assert!(
        row.width() <= 27,
        "model row width {} exceeds sidebar",
        row.width()
    );
}
