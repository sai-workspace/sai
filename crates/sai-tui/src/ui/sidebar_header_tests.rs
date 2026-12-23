//! 【终端侧栏】【会话信息】验证模型路由分段、语言切换和侧栏热区。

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
    // 1. 【终端侧栏】【模型切换】显示名称固定，验证供应商取自模型标识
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

/// 【终端侧栏】【紧凑排版】无参数，验证短终端仅保留完整模型路由行，常规高度展开供应商、分组与模型，无返回值。
#[test]
fn compact_header_keeps_full_route_and_normal_height_expands_segments() {
    let mut app = chat();
    let compact = render_model_height(&mut app, "relay/source/model", 130, 26);
    assert!(
        compact
            .iter()
            .any(|s| s.contains("模型路由") && s.contains("relay/source/model"))
    );
    assert!(!compact.iter().any(|s| s.trim_start().starts_with("供应商")));

    let full = render_model_height(&mut app, "relay/source/model", 130, 28);
    assert!(full.iter().any(|s| s.trim_start().starts_with("供应商")));
    assert!(full.iter().any(|s| s.trim_start().starts_with("分组")));
}

/// 【终端侧栏】【模型切换】无参数，验证多级模型标识、双语展示与上下文点击区域同步更新，无返回值。
#[test]
fn provider_follows_the_current_model_and_preserves_context_hits() {
    let mut app = chat();
    app.primary_host.is_builtin = false;
    app.transcript.context_window = 64_000;
    app.tier = Some("Pro".into());

    // 1. 【终端侧栏】【会话信息】裸模型只保留单行模型名，不显示供应商与分组
    let plain = render_model(&mut app, "model", 130);
    assert!(!plain.iter().any(|s| s.contains("供应商")));
    assert!(
        plain
            .iter()
            .any(|s| s.contains("模型") && s.trim_end().ends_with("model"))
    );
    let context_y = app.last_hits.sidebar.context_area.y;
    assert!(context_y > 0);

    // 2. 【终端侧栏】【会话信息】完整模型键与供应商、分组、模型三列对齐显示
    let zh = render_model(&mut app, "relay/source/model", 130);
    assert!(
        zh.iter()
            .any(|s| s.contains("模型路由") && s.contains("relay/source/model"))
    );
    let row = zh
        .iter()
        .find(|s| s.trim_start().starts_with("供应商"))
        .unwrap();
    assert_eq!(
        row.split_whitespace().collect::<Vec<_>>(),
        ["供应商", "relay"]
    );
    let group = zh
        .iter()
        .find(|s| s.trim_start().starts_with("分组"))
        .unwrap();
    assert_eq!(
        group.split_whitespace().collect::<Vec<_>>(),
        ["分组", "source"]
    );
    let model = zh
        .iter()
        .find(|s| s.trim_start().starts_with("模型 "))
        .unwrap();
    assert_eq!(
        model.split_whitespace().collect::<Vec<_>>(),
        ["模型", "model"]
    );
    assert!(zh.iter().any(|s| s.contains("Pro")));
    assert_eq!(app.last_hits.sidebar.context_area.y, context_y + 3);
    assert!(zh[usize::from(context_y + 3)].contains("上下文"));

    // 3. 【终端侧栏】【模型切换】更换供应商或缺少有效标识时清除旧值
    app.tool_labels = UiLang::Semantic;
    let en = render_model(&mut app, "cloud/model", 130);
    assert!(
        en.iter()
            .any(|s| s.contains("Route") && s.contains("cloud/model"))
    );
    assert!(
        en.iter()
            .any(|s| s.trim_start().starts_with("Provider") && s.trim_end().ends_with("cloud"))
    );
    assert!(
        en.iter()
            .any(|s| s.contains("Group") && s.contains("Default"))
    );
    assert!(!en.iter().any(|s| s.contains("relay")));
    for unknown in ["", "model", "/model", "cloud/"] {
        let side = render_model(&mut app, unknown, 130);
        assert!(!side.iter().any(|s| s.contains("Provider")));
    }
}

/// 【终端侧栏】【多级分组】无参数，验证含多段渠道路径的模型只拆分首尾段并完整保留中间分组，无返回值。
#[test]
fn nested_group_keeps_every_middle_segment() {
    let mut app = chat();
    let side = render_model(&mut app, "relay/team/source/model", 130);
    assert!(side.iter().any(|s| s.contains("relay/team/source/model")));
    let group = side.iter().find(|s| s.contains("分组")).unwrap();
    assert_eq!(
        group.split_whitespace().collect::<Vec<_>>(),
        ["分组", "team/source"]
    );
    let model = side
        .iter()
        .find(|s| s.contains("模型") && !s.contains("路由"))
        .unwrap();
    assert_eq!(
        model.split_whitespace().collect::<Vec<_>>(),
        ["模型", "model"]
    );
}

/// 【终端侧栏】【供应商】无参数，验证内置内核的初始供应商不重复显示且不会随切换残留，无返回值。
#[test]
fn builtin_provider_replaces_the_initial_tier_on_model_switch() {
    let mut app = chat();
    app.tier = Some("openai".into());
    let initial = render_model(&mut app, "openai/model", 130);
    assert!(initial.iter().any(|s| s.contains("openai/model")));
    assert_eq!(
        initial
            .iter()
            .filter(|s| s.contains("openai") && !s.contains("模型路由") && !s.contains("供应商"))
            .count(),
        0
    );
    let updated = render_model(&mut app, "relay/model", 130);
    assert!(
        updated
            .iter()
            .any(|s| s.trim_start().starts_with("供应商") && s.contains("relay"))
    );
    assert!(!updated.iter().any(|s| s.contains("openai")));
}

/// 【终端侧栏】【窄屏显示】无参数，验证长供应商名称按显示列宽截断，无返回值。
#[test]
fn long_provider_is_clipped_to_the_sidebar_without_hiding_the_label() {
    let mut app = chat();
    let side = render_model(&mut app, "华北专用模型供应商长名称测试通道/model", 115);
    let row = side
        .iter()
        .find(|s| s.trim_start().starts_with("供应商"))
        .unwrap();
    assert!(
        row.starts_with("供应商 ") && row.contains("华北") && row.trim_end().ends_with('…'),
        "{row}"
    );
    assert_eq!(row.width(), 27);
}
