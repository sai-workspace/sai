//! 【界面评审】【回归测试护栏】验证 Z-Order 键鼠一致、抽屉光标恢复、窄矮屏边界安全、
//! 提问心跳与异步回合保护、Footer 队列双热区、补全离开重绘以及浅色主题动效动态范围。

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use serde_json::json;

use crate::acp::{
    ConfigChoice, ElicitationField, ElicitationFieldKind, ElicitationRequest, PermissionOption,
    PermissionRequest,
};
use crate::app::goal::{GoalModalMode, GoalModalState};
use crate::app::model_config::{ContextDraft, ModelConfigColumn, ModelConfigModalState};
use crate::app::{
    App, ConnectModalState, ConnectStep, ElicitationState, PendingImage, QueuedMessage, QueuedMode,
};
use crate::theme::{self, ThemePreset};
use crate::ui::footer_hits::FooterChip;
use crate::ui::overlay::{PickerItem, PickerKind, PickerState};
use crate::ui::{HoverTarget, motion};

fn screen_text(term: &Terminal<TestBackend>) -> String {
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn rgb_luma(c: Color) -> f64 {
    match c {
        Color::Rgb(r, g, b) => 0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b),
        _ => 0.0,
    }
}

#[test]
fn picker_above_permission_routes_keys_to_picker_not_hidden_drawer() {
    let mut app = App::new(None, "/tmp".into(), None, true, true);
    app.permission = Some((
        PermissionRequest {
            rpc_id: json!(1),
            session_id: String::new(),
            tool_call_id: "c1".into(),
            title: "run bash".into(),
            kind: "execute".into(),
            raw_input: None,
            options: vec![PermissionOption {
                option_id: "allow".into(),
                name: "允许".into(),
                kind: "allow_once".into(),
            }],
            audit_escalation: None,
        },
        0,
    ));
    app.picker = Some(PickerState::new(
        PickerKind::Help,
        "帮助",
        vec![PickerItem {
            id: "k1".into(),
            label: "快捷键".into(),
            detail: "说明".into(),
            meta: String::new(),
            active: false,
            same_cwd: false,
        }],
        0,
    ));

    // 按 Esc 必须仅关闭顶层 picker，底层的 permission 抽屉保持未触发状态
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.picker.is_none(), "Esc should close top picker");
    assert!(
        app.permission.is_some(),
        "Esc must not dismiss or answer hidden permission drawer beneath picker"
    );
}

#[test]
fn elicitation_in_chat_preserves_hardware_cursor_and_blocks_premature_async_finish() {
    let mut app = App::new(None, "/tmp".into(), None, true, true);
    app.async_turn_last_event = Some(Instant::now() - Duration::from_secs(5));
    app.elicitation = Some(ElicitationState::new(ElicitationRequest {
        rpc_id: json!(2),
        session_id: String::new(),
        elicitation_id: "e1".into(),
        message: "请输入目标名称".into(),
        mode: "form".into(),
        url: None,
        fields: vec![ElicitationField {
            key: "target".into(),
            title: "目标名称".into(),
            description: String::new(),
            kind: ElicitationFieldKind::Text {
                default: String::new(),
            },
            required: true,
            other_key: None,
            other_title: String::new(),
        }],
    }));

    assert!(app.has_active_question());
    // 即使静默超过 1.5s，只要提问抽屉尚未回答，异步回合绝不能提前闭合
    app.tick_timers();
    assert!(
        app.async_turn_last_event.is_some(),
        "async turn must stay open while awaiting elicitation response"
    );

    let mut term = Terminal::new(TestBackend::new(100, 26)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        app.last_hits.cursor_pos.is_some(),
        "chat elicitation text field must propagate hardware cursor into FrameHits"
    );
}

#[test]
fn narrow_and_short_modals_keep_cursor_within_terminal_bounds() {
    // 1. 极窄终端双栏 model_config_modal 优雅降级为单栏，光标绝不越界
    {
        let mut app = App::new(None, "/tmp".into(), None, false, true);
        let mut ctx = ContextDraft::new(None, 1_000_000);
        ctx.index = crate::app::model_config::CONTEXT_CUSTOM_INDEX;
        ctx.input = "320k".into();
        app.model_config_modal = Some(ModelConfigModalState {
            model_label: "test-model".into(),
            thinking_config_id: Some("thought_level".into()),
            thinking_choices: vec![
                ConfigChoice {
                    value: "low".into(),
                    name: "Low".into(),
                    description: String::new(),
                },
                ConfigChoice {
                    value: "high".into(),
                    name: "High".into(),
                    description: String::new(),
                },
            ],
            thinking_index: 0,
            context_config_id: "context_limit".into(),
            context: ctx,
            focused: ModelConfigColumn::Context,
        });
        let mut term = Terminal::new(TestBackend::new(24, 10)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        if let Some((cx, cy)) = app.last_hits.cursor_pos {
            assert!(cx < 24 && cy < 10, "cursor out of bounds: ({cx}, {cy})");
        }
    }

    // 2. 极矮终端 connect_modal 开启模型 ID 输入与错误提示，光标保持在可视边界内
    {
        let mut app = App::new(None, "/tmp".into(), None, false, true);
        let mut form = crate::app::EditFormState::new_custom(Vec::new(), crate::i18n::UiLang::Zh);
        form.provider_id = "demo".into();
        form.base_url = "https://api.example.com/v1".into();
        form.api_key = "sk-test".into();
        form.needs_model = true;
        form.model_id = "gpt-5".into();
        form.probe_failed = true;
        form.error = Some("示例错误".into());
        form.focus = crate::app::FormSlot::ModelId;
        app.connect_modal = Some(ConnectModalState {
            hidden: Default::default(),
            request_panel: None,
            next_request_id: 1,
            step: ConnectStep::EditForm(Box::new(form)),
            local_services: Vec::new(),
            catalog_cache: None,
        });
        let mut term = Terminal::new(TestBackend::new(50, 10)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        if let Some((cx, cy)) = app.last_hits.cursor_pos {
            assert!(
                cx < 50 && cy < 10,
                "connect cursor out of bounds: ({cx}, {cy})"
            );
        }
    }

    // 3. 极矮终端 goal_modal EditForm 底部提示不覆写预算输入，且光标安全
    {
        let mut app = App::new(None, "/tmp".into(), None, false, true);
        app.goal_modal = Some(GoalModalState {
            expected: None,
            mode: GoalModalMode::EditForm {
                is_new: true,
                focused: 1,
                fields: ["完成评审".into(), "500k".into(), "3".into()],
                error: None,
            },
        });
        let mut term = Terminal::new(TestBackend::new(50, 7)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let text = screen_text(&term);
        assert!(
            text.contains("500k"),
            "budget field must not be overwritten:\n{text}"
        );
        if let Some((cx, cy)) = app.last_hits.cursor_pos {
            assert!(cx < 50 && cy < 7, "goal cursor out of bounds: ({cx}, {cy})");
        }
    }

    // 4. 极矮终端首页不产生越界布局或越界光标
    {
        let mut app = App::new(None, "/tmp".into(), None, false, false);
        let mut term = Terminal::new(TestBackend::new(40, 3)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        if let Some((cx, cy)) = app.last_hits.cursor_pos {
            assert!(cx < 40 && cy < 3, "home cursor out of bounds: ({cx}, {cy})");
        }
    }
}

#[test]
fn footer_queue_mode_and_count_have_distinct_non_overlapping_hitboxes() {
    let mut app = App::new(None, "/tmp".into(), None, false, true);
    app.queued_mode = QueuedMode::SendImmediately;
    app.queued_messages.push_back(QueuedMessage {
        text: "后续问题".into(),
        images: Vec::<PendingImage>::new(),
        already_displayed: false,
        from_user: true,
    });

    let mut term = Terminal::new(TestBackend::new(110, 24)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let f = &app.last_hits.footer;
    assert!(f.queue_mode.width > 0, "queue_mode chip hitbox missing");
    assert!(f.queue.width > 0, "queue count chip hitbox missing");
    assert!(
        f.queue_mode.right() <= f.queue.x,
        "queue_mode and queue hitboxes must not overlap: {:?} vs {:?}",
        f.queue_mode,
        f.queue
    );
    assert_eq!(
        f.hit_chip(f.queue_mode.x, f.queue_mode.y),
        Some(FooterChip::QueueMode)
    );
    assert_eq!(f.hit_chip(f.queue.x, f.queue.y), Some(FooterChip::Queue));
}

#[test]
fn completion_hover_clears_and_requests_redraw_when_leaving_menu() {
    let mut app = App::new(None, "/tmp".into(), None, false, true);
    app.editor.insert_str("/");
    let mut term = Terminal::new(TestBackend::new(100, 26)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let comp = app.last_hits.overlay.completion.clone();
    assert!(comp.area.width > 0 && !comp.footer_actions.is_empty());

    // 1. 悬停补全顶栏按钮
    let (btn_rect, _) = comp.footer_actions[0];
    let moved_in = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: btn_rect.x,
        row: btn_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(moved_in);
    assert!(matches!(app.hover, HoverTarget::OverlayAction(_)));

    // 2. 移出补全菜单到正文空白处，必须清除悬停并返回 true 触发重绘
    let moved_out = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: 2,
        row: 2,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        moved_out,
        "leaving completion header to blank space must request redraw"
    );
    assert_eq!(app.hover, HoverTarget::None);
}

#[test]
fn motion_light_theme_preserves_meaningful_luminance_range() {
    theme::init(ThemePreset::MiyuDay, true);
    let low_fg = motion::ask_indicator(960).style.fg.expect("rgb fg");
    let high_fg = motion::ask_indicator(64).style.fg.expect("rgb fg");
    let delta_y = (rgb_luma(low_fg) - rgb_luma(high_fg)).abs();
    assert!(
        delta_y >= 40.0,
        "light theme motion ramp should have wide luminance contrast (got ΔY={delta_y:.1})"
    );
    theme::init(ThemePreset::MiyuLavender, true);
}

#[test]
fn todo_bar_degraded_to_single_row_shows_collapsed_hint_and_geometric_icon() {
    let mut app = App::new(None, "/tmp".into(), None, false, true);
    app.todo_bar_expanded = true;
    app.transcript.latest_plan = vec![
        crate::acp::PlanItem {
            content: "步骤一".into(),
            status: "completed".into(),
        },
        crate::acp::PlanItem {
            content: "步骤二进行中".into(),
            status: "in_progress".into(),
        },
    ];
    // 14 行极矮高度会使 todo_bar 降级为 1 行
    let mut term = Terminal::new(TestBackend::new(80, 14)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let text = screen_text(&term);
    assert!(
        text.contains("□ "),
        "todo bar should use geometric □ icon:\n{text}"
    );
    assert!(
        !text.contains("▫ "),
        "todo bar must not contain Extended_Pictographic ▫:\n{text}"
    );
}
