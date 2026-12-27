//! 【终端交互】【浮层测试】覆盖状态、会话、权限、提问与命令补全。

use super::{AcpEvent, MouseButton, MouseEventKind, json, mouse, screen};

/// 验证模态选择器（状态/恢复会话）、权限审批抽屉、代理提问抽屉与补全菜单全面支持鼠标悬停、单击与外部关闭，无参数和返回值。
#[test]
fn overlay_popups_and_drawers_support_mouse_hover_click_and_dismiss() {
    use crate::acp::{
        ElicitationField, ElicitationFieldKind, ElicitationOption, ElicitationRequest,
        PermissionOption, PermissionRequest, SessionSummary,
    };
    use crate::ui::overlay::{PickerKind, ResumeScope};

    let (mut app, mut term) = screen(120, 36);
    app.transcript.session_id = Some("121fe1e7-7919-4e98-983d-03aa2520051e".into());
    app.transcript.context_used = 102_200;
    app.transcript.context_window = 1_000_000;
    app.transcript
        .push_user("测试弹窗鼠标交互".into(), Vec::new());

    // 1. 点击底栏用量进入上下文，从阅读器切换到状态菜单
    term.draw(|f| app.render(f)).unwrap();
    let usage_rect = app.last_hits.footer.usage_cell;
    assert!(usage_rect.width > 0, "usage cell should be clickable");
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        usage_rect.x + 1,
        usage_rect.y,
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        usage_rect.x + 1,
        usage_rect.y,
    );
    assert!(app.context_inspector.is_some());
    app.handle_key(crossterm::event::KeyCode::Char('s').into());
    assert!(
        app.picker
            .as_ref()
            .is_some_and(|p| p.kind == PickerKind::Status)
    );
    term.draw(|f| app.render(f)).unwrap();
    let status_items = app.last_hits.overlay.picker.items.clone();
    let items = &app.picker.as_ref().unwrap().items;
    for id in ["context_info", "stats", "usage"] {
        let index = items
            .iter()
            .position(|row| row.id == id)
            .expect("状态菜单入口");
        assert!(
            status_items.iter().any(|(_, i)| *i == index),
            "{id} 应可点击"
        );
    }
    let third_row = status_items[2].0;
    assert!(mouse(
        &mut app,
        MouseEventKind::Moved,
        third_row.x + 2,
        third_row.y
    ));
    assert_eq!(app.picker.as_ref().unwrap().selected, 2);
    // 点击弹窗外部空白处应直接关闭弹窗
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 0, 0);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 0, 0);
    assert!(
        app.picker.is_none(),
        "clicking outside status picker should close it"
    );

    // 2. 重新通过命令打开状态弹窗并单击「复制完整会话 ID」
    app.submit_text("/status".into());
    term.draw(|f| app.render(f)).unwrap();
    let copy_row = app.last_hits.overlay.picker.items[2].0;
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        copy_row.x + 2,
        copy_row.y,
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        copy_row.x + 2,
        copy_row.y,
    );
    assert!(app.picker.is_none());
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(m, _, _)| m.contains("已复制会话 ID")),
        "clicking copy_id row should execute choice"
    );

    // 2. `/resume` 弹窗：单击顶部范围标签页切换当前目录/全部会话
    app.recent_sessions = vec![
        SessionSummary {
            session_id: "sess-local".into(),
            cwd: app.cwd.clone(),
            title: "当前目录会话".into(),
            updated_at: chrono::Local::now().to_rfc3339(),
            backend: String::new(),
            parent_session_id: None,
        },
        SessionSummary {
            session_id: "sess-other".into(),
            cwd: "/tmp/other-workspace".into(),
            title: "其他目录会话".into(),
            updated_at: chrono::Local::now().to_rfc3339(),
            backend: String::new(),
            parent_session_id: None,
        },
    ];
    app.submit_text("/resume".into());
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.picker.as_ref().unwrap().scope, ResumeScope::CurrentDir);
    let all_tab = app
        .last_hits
        .overlay
        .picker
        .resume_tabs
        .iter()
        .find(|(_, s)| *s == ResumeScope::All)
        .map(|(r, _)| *r)
        .expect("resume All tab hitbox");
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        all_tab.x + 1,
        all_tab.y,
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        all_tab.x + 1,
        all_tab.y,
    );
    assert_eq!(app.picker.as_ref().unwrap().scope, ResumeScope::All);
    app.picker = None;

    // 3. 权限审批抽屉：鼠标悬停切高亮、单击直接确认并关闭抽屉
    app.permission = Some((
        PermissionRequest {
            rpc_id: json!(9),
            session_id: "121fe1e7-7919-4e98-983d-03aa2520051e".into(),
            tool_call_id: "call_perm_1".into(),
            title: "Run cargo test".into(),
            kind: "execute".into(),
            raw_input: Some(json!({ "CommandLine": "cargo test" })),
            options: vec![
                PermissionOption {
                    option_id: "allow_once".into(),
                    name: "允许本次".into(),
                    kind: "allow_once".into(),
                },
                PermissionOption {
                    option_id: "reject".into(),
                    name: "拒绝".into(),
                    kind: "reject".into(),
                },
            ],
            audit_escalation: None,
        },
        0,
    ));
    term.draw(|f| app.render(f)).unwrap();
    let perm_opts = app.last_hits.overlay.permission.options.clone();
    assert_eq!(perm_opts.len(), 2);
    assert!(mouse(
        &mut app,
        MouseEventKind::Moved,
        perm_opts[1].0.x + 2,
        perm_opts[1].0.y
    ));
    assert_eq!(app.permission.as_ref().unwrap().1, 1);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        perm_opts[0].0.x + 2,
        perm_opts[0].0.y,
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        perm_opts[0].0.x + 2,
        perm_opts[0].0.y,
    );
    assert!(
        app.permission.is_none(),
        "clicking permission option should answer and close drawer"
    );

    // 4. 代理提问表单抽屉：单击页签切题 + 单击多选勾选
    app.handle_acp_event(AcpEvent::ElicitationRequested(ElicitationRequest {
        rpc_id: json!(11),
        session_id: "121fe1e7-7919-4e98-983d-03aa2520051e".into(),
        elicitation_id: String::new(),
        mode: "form".into(),
        message: "2 questions".into(),
        url: None,
        fields: vec![
            ElicitationField {
                key: "q0".into(),
                title: "First".into(),
                description: String::new(),
                required: true,
                kind: ElicitationFieldKind::SingleSelect(vec![ElicitationOption {
                    value: "a".into(),
                    label: "Option A".into(),
                    description: String::new(),
                }]),
                other_key: None,
                other_title: String::new(),
            },
            ElicitationField {
                key: "q1".into(),
                title: "Second".into(),
                description: String::new(),
                required: true,
                kind: ElicitationFieldKind::MultiSelect {
                    options: vec![
                        ElicitationOption {
                            value: "x".into(),
                            label: "Check X".into(),
                            description: String::new(),
                        },
                        ElicitationOption {
                            value: "y".into(),
                            label: "Check Y".into(),
                            description: String::new(),
                        },
                    ],
                    min_items: Some(1),
                    max_items: None,
                },
                other_key: None,
                other_title: String::new(),
            },
        ],
    }));
    term.draw(|f| app.render(f)).unwrap();
    let tab2 = app.last_hits.overlay.elicitation.tabs[1].0;
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        tab2.x + 1,
        tab2.y,
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        tab2.x + 1,
        tab2.y,
    );
    assert_eq!(app.elicitation.as_ref().unwrap().active_field, 1);
    term.draw(|f| app.render(f)).unwrap();
    let opt_y = app.last_hits.overlay.elicitation.options[1].0;
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        opt_y.x + 2,
        opt_y.y,
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        opt_y.x + 2,
        opt_y.y,
    );
    assert_eq!(
        app.elicitation.as_ref().unwrap().answers[1].checked,
        vec![false, true]
    );
    app.elicitation = None;

    // 5. 输入框 `/` 补全浮层：鼠标悬停切高亮、单击直接执行命令
    for ch in "/the".chars() {
        app.editor.insert_char(ch);
    }
    term.draw(|f| app.render(f)).unwrap();
    let comp_items = app.last_hits.overlay.completion.items.clone();
    assert!(
        !comp_items.is_empty(),
        "completion menu should have clickable items"
    );
    let theme_row = comp_items[0].0;
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        theme_row.x + 2,
        theme_row.y,
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        theme_row.x + 2,
        theme_row.y,
    );
    assert!(
        app.picker
            .as_ref()
            .is_some_and(|p| p.kind == PickerKind::Theme),
        "clicking /theme in completion menu should open theme picker"
    );
}
