//! 【终端】【目标交互】验证目标文件、状态管理与历史恢复。
use super::*;

#[test]
fn tui_goal_commands_file_materialization_modal_and_paused_resume_prompt() {
    use crate::acp::{GoalCommandOp, ThreadGoal, ThreadGoalStatus};
    use crate::app::PendingImage;
    use crate::app::goal::{GoalModalMode, format_goal_elapsed_seconds};
    use crate::app::goal_files::{
        GOAL_INLINE_MATERIALIZE_CHARS, load_objective_for_edit, materialize_goal_draft,
    };
    use crate::clipboard::LoadedImage;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    // 1. 超长目标与图片附件自动物化落盘，编辑时透明读回原文
    let tmp = std::env::temp_dir().join(format!(
        "sai-goal-files-test-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&tmp);
    let huge_text = format!(
        "重构整套渲染管线：{}",
        "A".repeat(GOAL_INLINE_MATERIALIZE_CHARS + 50)
    );
    let img = PendingImage {
        label: "[Image #1]".into(),
        image: LoadedImage {
            mime_type: "image/png".into(),
            base64_data: "iVBORw0KGgo=".into(),
            path: None,
            byte_len: 8,
        },
    };
    let materialized = materialize_goal_draft(&tmp, &huge_text, &[img]).unwrap();
    assert!(materialized.starts_with("Read the goal objective file at "));
    assert!(materialized.ends_with(" before continuing."));
    let reloaded = load_objective_for_edit(&materialized);
    assert!(reloaded.contains("重构整套渲染管线："));
    assert!(reloaded.contains("image-1.png"));
    let _ = std::fs::remove_dir_all(&tmp);

    // 2. 时长格式化校验
    assert_eq!(format_goal_elapsed_seconds(45), "45s");
    assert_eq!(format_goal_elapsed_seconds(120), "2m");
    assert_eq!(format_goal_elapsed_seconds(135), "2m 15s");
    assert_eq!(format_goal_elapsed_seconds(3720), "1h 2m");

    // 3. TUI `/goal` 命令派发结构化 GoalOp、弹窗交互、底栏/侧栏渲染及暂停目标恢复提示
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp/sai".into(),
        None,
        true,
        false,
    );
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-goal".into(),
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: Some("Claude".into()),
        tier: None,
        is_load: false,
    });
    while rx.try_recv().is_ok() {}

    app.submit_text("/goal 完成全量迁移 --budget 500k".into());
    match rx.try_recv() {
        Ok(AcpCommand::GoalOp {
            session_id,
            op:
                GoalCommandOp::Configure(crate::acp::GoalDraft {
                    objective,
                    token_budget,
                    ..
                }),
        }) => {
            assert_eq!(session_id, "sess-goal");
            assert_eq!(objective, "完成全量迁移");
            assert_eq!(token_budget, Some(500_000));
        }
        other => panic!("expected GoalOp::Configure, got: {other:?}"),
    }

    // 推送 GoalUpdated 后，底栏徽标、侧栏卡片与 `/goal` 管理弹窗均正常渲染
    let sample_goal = ThreadGoal {
        goal_id: "goal-abc".into(),
        objective: "完成全量迁移".into(),
        status: ThreadGoalStatus::Active,
        token_budget: Some(500_000),
        tokens_used: 125_000,
        time_used_seconds: 95,
        created_at: 1,
        updated_at: 2,
        wake_at: None,
        wake_reason: None,
        continuation: Default::default(),
    };
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-goal".into(),
        update: SessionUpdate::GoalUpdated(Some(sample_goal.clone())),
    });
    assert!(app.current_goal.is_some());

    let backend = ratatui::backend::TestBackend::new(120, 32);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    // 放入一条用户消息进入双栏对话视图以覆盖侧栏 Goal 卡片渲染
    app.transcript.append_user_chunk("start", Vec::new());
    terminal.draw(|f| app.render(f)).unwrap();
    assert!(app.last_hits.footer.goal.width > 0);
    assert!(app.last_hits.sidebar.goal_area.height > 0);

    // 打开 `/goal` 管理弹窗并渲染，再切至 `/goal edit` 表单并渲染
    app.submit_text("/goal".into());
    assert!(matches!(
        app.goal_modal.as_ref().map(|m| &m.mode),
        Some(GoalModalMode::Manage { .. })
    ));
    terminal.draw(|f| app.render(f)).unwrap();
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.goal_modal.is_none());

    app.submit_text("/goal edit".into());
    assert!(matches!(
        app.goal_modal.as_ref().map(|m| &m.mode),
        Some(GoalModalMode::EditForm { is_new: false, .. })
    ));
    terminal.draw(|f| app.render(f)).unwrap();
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    // 恢复含 Paused Goal 的历史会话应自动弹出 ResumePrompt 确认框
    let mut paused = sample_goal;
    paused.status = ThreadGoalStatus::Paused;
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-goal".into(),
        update: SessionUpdate::GoalUpdated(Some(paused)),
    });
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-goal".into(),
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: true,
    });
    assert!(matches!(
        app.goal_modal.as_ref().map(|m| &m.mode),
        Some(GoalModalMode::ResumePrompt { .. })
    ));
    terminal.draw(|f| app.render(f)).unwrap();
    // 回车确认恢复
    while rx.try_recv().is_ok() {}
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    match rx.try_recv() {
        Ok(AcpCommand::GoalOp {
            op:
                GoalCommandOp::Control {
                    status: Some(ThreadGoalStatus::Active),
                    ..
                },
            ..
        }) => {}
        other => panic!("confirming ResumePrompt must send UpdateStatus(Active), got: {other:?}"),
    }

    // 4. 外部 ACP 后端下 `/goal` 不拦截，透传为 Prompt 给后端（例如直接对接 Codex ACP）
    app.primary_host.is_builtin = false;
    app.submit_text("/goal external objective".into());
    match rx.try_recv() {
        Ok(AcpCommand::Prompt { text, .. }) => assert_eq!(text, "/goal external objective"),
        other => panic!("external backend must pass through /goal as Prompt, got: {other:?}"),
    }
}

/// 【终端】【持续模式与轮次】窄屏仍可点击状态，替换需要明确确认，编辑不重置暂停状态。
#[test]
fn goal_narrow_footer_and_guarded_replacement() {
    use crate::acp::{ConfigOption, GoalCommandOp as Op, ThreadGoal, ThreadGoalStatus as Status};
    use crate::app::goal::GoalModalMode;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp/sai".into(),
        None,
        true,
        false,
    );
    app.tool_labels = crate::i18n::UiLang::Zh;
    let sid = "goal-narrow".to_string();
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: sid.clone(),
        config_options: vec![],
        modes: vec![],
        current_mode: None,
        current_model_name: Some("long-name-which-normally-takes-up-the-entire-footer".into()),
        tier: None,
        is_load: false,
    });
    while rx.try_recv().is_ok() {}
    app.submit_text("/persistent on".into());
    assert!(
        matches!(rx.try_recv(),Ok(AcpCommand::SetConfigOption{session_id,config_id,value}) if session_id==sid && config_id=="persistent" && value=="on")
    );
    app.handle_acp_event(AcpEvent::Update {
        session_id: sid.clone(),
        update: SessionUpdate::ConfigOptions(vec![ConfigOption {
            id: "persistent".into(),
            name: "Persistent".into(),
            category: "persistent".into(),
            current_value: "on".into(),
            options: vec![],
        }]),
    });
    app.transcript.append_user_chunk("开始", vec![]);
    let mut term = Terminal::new(TestBackend::new(42, 15)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let screen = screen_text(&term);
    assert!(screen.contains("持续 · 待命"), "{screen}");
    let mut goal = ThreadGoal {
        goal_id: "kept".into(),
        objective: "原目标".into(),
        status: Status::Paused,
        token_budget: Some(123456),
        tokens_used: 123,
        time_used_seconds: 9,
        created_at: 1,
        updated_at: 1,
        wake_at: None,
        wake_reason: None,
        continuation: Default::default(),
    };
    goal.continuation.max_turns = Some(4);
    goal.continuation.run_turns = 4;
    app.handle_acp_event(AcpEvent::Update {
        session_id: sid,
        update: SessionUpdate::GoalUpdated(Some(goal)),
    });
    term.draw(|f| app.render(f)).unwrap();
    assert!(screen_text(&term).contains("已达轮次上限"));
    assert!(app.last_hits.footer.goal.width > 0);
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    app.submit_text("/goal edit".into());
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.last_hits.overlay.goal_modal.items.len(), 3);
    app.handle_key(key(KeyCode::BackTab));
    app.handle_key(key(KeyCode::Backspace));
    app.handle_key(key(KeyCode::Char('0')));
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(
        app.goal_modal.as_ref().map(|m| &m.mode),
        Some(GoalModalMode::EditForm { error: Some(_), .. })
    ));
    app.handle_key(key(KeyCode::Backspace));
    app.handle_key(key(KeyCode::Char('7')));
    app.handle_key(key(KeyCode::Enter));
    assert!(
        matches!(rx.try_recv(),Ok(AcpCommand::GoalOp{op:Op::Configure(d),..}) if !d.replace && d.status==Status::Paused && d.max_turns==Some(7) && d.token_budget==Some(123456))
    );
    app.submit_text("/goal 新目标 --max-turns 3".into());
    term.draw(|f| app.render(f)).unwrap();
    assert!(screen_text(&term).contains("替换未完成的目标"));
    app.handle_key(key(KeyCode::Enter));
    assert!(rx.try_recv().is_err());
    app.submit_text("/goal 新目标 --max-turns 3".into());
    app.handle_key(key(KeyCode::Up));
    app.handle_key(key(KeyCode::Enter));
    assert!(
        matches!(rx.try_recv(),Ok(AcpCommand::GoalOp{op:Op::Configure(d),..}) if d.replace && d.max_turns==Some(3) && d.expected_goal_id.as_deref()==Some("kept"))
    );
}
