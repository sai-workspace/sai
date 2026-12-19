//! 【知识与能力管理】【`/skills` 与 `/memory` 双模式与离屏界面回归测试】覆盖：
//! 1. `SkillPolicyConfig` 解析、单技能/来源默认覆盖及 `save_skill_policy` 增量写回（保留既有 providers）；
//! 2. 跨会话记忆 `write_memory_by_name` / `delete_memory_by_name` 校验与防路径穿越；
//! 3. 内置内核 `/skills` 与 `/memory` 全量斜杠命令端到端执行与持久化；
//! 4. TUI 无参打开离屏交互管理视图、带参直执子命令、快捷键切暴露档/新建编辑删除记忆、宽窄屏渲染与滚动条拖拽。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmUsage, ModelSpec, StopReason,
    StreamDelta, StreamOptions,
};
use crate::kernel::config_store::{read_models_file, save_skill_policy};
use crate::kernel::tools::BoxFuture;
use crate::kernel::tools::memory::{
    delete_memory_by_name, read_memory_by_name, write_memory_by_name,
};
use crate::kernel::tools::skill_policy::{SkillExposure, SkillPolicyConfig};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};
use crate::ui::overlay_hits::KnowledgeManagerAction;

use super::App;
use super::knowledge_manager::{KnowledgeTab, SkillFilter};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-km-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl_key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn screen_text(term: &Terminal<TestBackend>) -> String {
    let buf = term.backend().buffer();
    let area = buf.area;
    let mut out = String::new();
    for y in area.y..area.bottom() {
        let mut x = area.x;
        while x < area.right() {
            let sym = buf[(x, y)].symbol();
            let w = unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
            out.push_str(sym);
            x = x.saturating_add(w);
        }
        out.push('\n');
    }
    out
}

struct DummyLlm;

impl LlmClient for DummyLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        _context: &'a LlmContext,
        _options: &'a StreamOptions,
        _delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, AssistantMessage> {
        Box::pin(async move {
            AssistantMessage {
                content: vec![ContentBlock::Text {
                    text: "unused".into(),
                }],
                api: model.api,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: LlmUsage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 1,
            }
        })
    }
}

async fn wait_session_ready(rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let evt = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("SessionReady timeout")
            .expect("channel closed");
        if let AcpEvent::SessionReady { session_id, .. } = evt {
            return session_id;
        }
    }
}

async fn run_kernel_slash(
    backend: &BuiltinBackend,
    rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
    sid: &str,
    pid: u64,
    cmd: &str,
) -> String {
    backend.send(AcpCommand::Prompt {
        prompt_id: pid,
        session_id: sid.to_string(),
        text: cmd.to_string(),
        images: Vec::new(),
    });
    let mut text = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let evt = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("PromptFinished timeout")
            .expect("channel closed");
        match evt {
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            } => text.push_str(&chunk),
            AcpEvent::PromptFinished { prompt_id, .. } if prompt_id == pid => return text,
            _ => {}
        }
    }
}

#[test]
fn skill_policy_mutations_and_models_json_persistence_preserve_existing_fields() {
    let root = temp_dir("policy-save");
    let models_path = root.join("models.json");
    std::fs::write(
        &models_path,
        r#"{
  "defaultProvider": "openai",
  "defaultModel": "gpt-5",
  "contextLimits": { "openai/gpt-5": 200000 }
}"#,
    )
    .unwrap();

    // 1. 解析中英文及别名
    assert_eq!(SkillExposure::parse("index"), Some(SkillExposure::Index));
    assert_eq!(
        SkillExposure::parse("name-only"),
        Some(SkillExposure::NameOnly)
    );
    assert_eq!(SkillExposure::parse("jev"), Some(SkillExposure::JevRoute));
    assert_eq!(SkillExposure::parse("隐藏"), Some(SkillExposure::Hidden));
    assert_eq!(SkillExposure::Index.cycle_next(), SkillExposure::NameOnly);

    // 2. 设置单技能覆写与来源默认并写盘，确认不丢失既有 defaultModel / contextLimits
    let mut policy = SkillPolicyConfig::default();
    policy.deny_skills.push("demo-skill".into());
    policy.set_skill_override("demo-skill", SkillExposure::JevRoute);
    assert!(policy.deny_skills.is_empty(), "覆写应清除冲突黑名单项");
    assert_eq!(
        policy.resolve_exposure("demo-skill", false, false),
        SkillExposure::JevRoute
    );
    policy.set_source_default(false, Some(SkillExposure::NameOnly));
    save_skill_policy(&models_path, &policy).unwrap();

    let reloaded = read_models_file(&models_path).expect("reloaded models.json");
    assert_eq!(reloaded.default_model.as_deref(), Some("gpt-5"));
    assert_eq!(reloaded.context_limits.get("openai/gpt-5"), Some(&200_000));
    let saved_skills = reloaded.skills.expect("skills section persisted");
    assert_eq!(saved_skills.external_default, Some(SkillExposure::NameOnly));
    assert_eq!(
        saved_skills.resolve_exposure("demo-skill", false, false),
        SkillExposure::JevRoute
    );

    // 3. 全部清除回缺省态时，models.json 自动省略空 skills 键
    let mut cleared = saved_skills;
    assert!(cleared.clear_skill_override("demo-skill"));
    cleared.set_source_default(false, None);
    save_skill_policy(&models_path, &cleared).unwrap();
    let reloaded_clean = read_models_file(&models_path).unwrap();
    assert!(reloaded_clean.skills.is_none());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn memory_sync_crud_enforces_name_safety_append_and_delete() {
    let dir = temp_dir("mem-crud");
    assert!(write_memory_by_name(&dir, "../escape", "bad", false).is_err());
    assert!(write_memory_by_name(&dir, "a/b", "bad", false).is_err());

    let (key, path) = write_memory_by_name(&dir, "release-notes.md", "# Release\nline1", false)
        .expect("write memory");
    assert_eq!(key, "release-notes");
    assert!(path.is_file());

    write_memory_by_name(&dir, "release-notes", "line2", true).expect("append memory");
    let body = read_memory_by_name(&dir, "release-notes").unwrap();
    assert_eq!(body, "# Release\nline1\nline2");

    let deleted = delete_memory_by_name(&dir, "release-notes").expect("delete memory");
    assert_eq!(deleted, "release-notes");
    assert!(read_memory_by_name(&dir, "release-notes").is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn kernel_skills_and_memory_slash_commands_work_end_to_end() {
    let root = temp_dir("kernel-cmds");
    let ws = root.join("ws");
    let mem_dir = root.join("memories");
    let models_path = root.join("models.json");
    let skill_dir = ws.join(".agents/skills/deploy-flow");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: deploy-flow\ndescription: Standard production rollout\n---\n# Deploy Flow\nRun canary first.",
    )
    .unwrap();
    std::fs::write(&models_path, "{}").unwrap();

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_client(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            models_path: Some(models_path.clone()),
            memories_dir: Some(mem_dir.clone()),
            default_mode: Some(ExecutionMode::Yolo),
            ..Default::default()
        },
        Arc::new(DummyLlm),
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    // 1. `/skills` 列表、查看全文、设置档位、重置与默认档调整
    let list_out = run_kernel_slash(&backend, &mut ev_rx, &sid, 1, "/skills").await;
    assert!(list_out.contains("sai-help") && list_out.contains("deploy-flow"));

    let show_out =
        run_kernel_slash(&backend, &mut ev_rx, &sid, 2, "/skills show deploy-flow").await;
    assert!(show_out.contains("Run canary first."));

    let set_out = run_kernel_slash(
        &backend,
        &mut ev_rx,
        &sid,
        3,
        "/skills set deploy-flow jev_route",
    )
    .await;
    assert!(set_out.contains("jev_route"));
    let persisted = read_models_file(&models_path).unwrap().skills.unwrap();
    assert_eq!(
        persisted.resolve_exposure("deploy-flow", false, false),
        SkillExposure::JevRoute
    );

    let reset_out =
        run_kernel_slash(&backend, &mut ev_rx, &sid, 4, "/skills reset deploy-flow").await;
    assert!(reset_out.contains("重置"));

    // 2. `/memory` 新增、追加、检索、查看与删除
    let add_out = run_kernel_slash(
        &backend,
        &mut ev_rx,
        &sid,
        5,
        "/memory add rust-prefs 统一使用 cargo test 验证变更",
    )
    .await;
    assert!(add_out.contains("rust-prefs"));

    let append_out = run_kernel_slash(
        &backend,
        &mut ev_rx,
        &sid,
        6,
        "/memory append rust-prefs 禁止引入 warn 日志",
    )
    .await;
    assert!(append_out.contains("追加"));

    let search_out = run_kernel_slash(&backend, &mut ev_rx, &sid, 7, "/memory search cargo").await;
    assert!(search_out.contains("rust-prefs"));

    let mem_show = run_kernel_slash(&backend, &mut ev_rx, &sid, 8, "/memory show rust-prefs").await;
    assert!(mem_show.contains("禁止引入 warn 日志"));

    let del_out =
        run_kernel_slash(&backend, &mut ev_rx, &sid, 9, "/memory delete rust-prefs").await;
    assert!(del_out.contains("已删除"));
    assert!(read_memory_by_name(&mem_dir, "rust-prefs").is_err());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn tui_dual_mode_offscreen_manager_interactive_flows_and_wide_narrow_render() {
    let root = temp_dir("tui-km");
    let ws = root.join("ws");
    let mem_dir = root.join("memories");
    let models_path = root.join("models.json");
    let skill_dir = ws.join(".claude/skills/alpha-guide");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        format!(
            "---\nname: alpha-guide\ndescription: Alpha workflow guide\n---\n# Alpha Guide\n\n```rust\nfn main() {{}}\n```\n{}",
            (0..60)
                .map(|i| format!("- Step line {i}: verify alpha workflow detail"))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    )
    .unwrap();
    std::fs::write(&models_path, "{}").unwrap();

    let mut app = App::new(None, ws.to_string_lossy().into_owned(), None, true, false);
    app.primary_host.is_builtin = false;
    app.primary_host.builtin_launch.models_path = Some(models_path.clone());
    app.primary_host.builtin_launch.memories_dir = Some(mem_dir.clone());

    // 1. 带参子命令直接执行（不弹出离屏视图）
    app.submit_text("/memory add team-rule 使用 pnpm 管理前端依赖".into());
    assert!(app.knowledge_manager.is_none());
    assert!(
        crate::kernel::tools::memory::read_scoped_memory(
            &mem_dir,
            Some(&ws.to_string_lossy()),
            "team-rule",
            None
        )
        .is_ok()
    );

    app.submit_text("/skills set alpha-guide name_only".into());
    assert!(app.knowledge_manager.is_none());
    let saved = read_models_file(&models_path).unwrap().skills.unwrap();
    assert_eq!(
        saved.resolve_exposure("alpha-guide", false, false),
        SkillExposure::NameOnly
    );

    // 2. 无参 `/skills` 打开全屏离屏交互管理视图，校验宽屏渲染、快捷键切档与滚动条拖拽
    app.submit_text("/skills".into());
    assert_eq!(
        app.knowledge_manager.as_ref().map(|m| m.tab),
        Some(KnowledgeTab::Skills)
    );
    app.knowledge_manager
        .as_mut()
        .unwrap()
        .focus_item_by_name("alpha-guide");

    let mut wide_term = Terminal::new(TestBackend::new(130, 32)).unwrap();
    wide_term.draw(|f| app.render(f)).unwrap();
    let wide_frame = screen_text(&wide_term);
    assert!(wide_frame.contains("SAI · 管理"), "应渲染顶栏标题");
    assert!(wide_frame.contains("alpha-guide"), "应展示工作区技能");
    assert!(
        wide_frame.contains("Alpha Guide"),
        "应展示右侧 Markdown 预览"
    );

    // 快捷键 `3` 将 alpha-guide 切到 JevRoute 并落盘
    app.handle_key(key(KeyCode::Char('3')));
    let after_key3 = read_models_file(&models_path).unwrap().skills.unwrap();
    assert_eq!(
        after_key3.resolve_exposure("alpha-guide", false, false),
        SkillExposure::JevRoute
    );

    // 鼠标拖拽右侧滚动条到底部
    let sb = app.last_hits.overlay.knowledge_manager.preview_scrollbar;
    assert!(
        sb.width > 0 && sb.height > 2,
        "长文档应渲染右侧可交互滚动条"
    );
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: sb.x,
        row: sb.bottom().saturating_sub(1),
        modifiers: KeyModifiers::NONE,
    });
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: sb.x,
        row: sb.bottom().saturating_sub(1),
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        app.knowledge_manager.as_ref().unwrap().preview_scroll > 0,
        "点击滚动条底端应向下滚动预览"
    );

    // 筛选芯片点击测试
    let jev_chip = app
        .last_hits
        .overlay
        .knowledge_manager
        .actions
        .iter()
        .find(|(_, a)| *a == KnowledgeManagerAction::SetSkillFilter(SkillFilter::JevRoute))
        .map(|(r, _)| *r)
        .expect("Jev filter chip hit");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: jev_chip.x,
        row: jev_chip.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(
        app.knowledge_manager.as_ref().unwrap().skill_filter,
        SkillFilter::JevRoute
    );

    // 3. `Tab` 切到 Memory 标签页：内联新建 -> 保存 -> 内联删除确认 -> 窄屏渲染 -> Esc 退出
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(
        app.knowledge_manager.as_ref().unwrap().tab,
        KnowledgeTab::Memory
    );
    app.handle_key(key(KeyCode::Char('n')));
    assert!(app.knowledge_manager.as_ref().unwrap().editor.is_some());
    for ch in "new-note".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Tab));
    for ch in "hello memory".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    wide_term.draw(|f| app.render(f)).unwrap();
    let editor_frame = screen_text(&wide_term);
    assert!(editor_frame.contains("新建跨会话记忆"));

    app.handle_key(ctrl_key('s'));
    assert!(app.knowledge_manager.as_ref().unwrap().editor.is_none());
    let ws_str = ws.to_string_lossy().into_owned();
    let (_, _, saved_body) =
        crate::kernel::tools::memory::read_scoped_memory(&mem_dir, Some(&ws_str), "new-note", None)
            .unwrap();
    assert_eq!(saved_body, "hello memory");

    // 内联二次删除确认
    app.handle_key(key(KeyCode::Char('d')));
    assert_eq!(
        app.knowledge_manager
            .as_ref()
            .unwrap()
            .confirm_delete
            .as_ref()
            .map(|(_, n)| n.as_str()),
        Some("new-note")
    );
    wide_term.draw(|f| app.render(f)).unwrap();
    assert!(screen_text(&wide_term).contains("确认删除"));
    app.handle_key(key(KeyCode::Char('y')));
    assert!(
        crate::kernel::tools::memory::read_scoped_memory(&mem_dir, Some(&ws_str), "new-note", None)
            .is_err()
    );

    // 窄屏渲染（72x24）列表与预览切换不崩溃
    let mut narrow_term = Terminal::new(TestBackend::new(72, 24)).unwrap();
    narrow_term.draw(|f| app.render(f)).unwrap();
    app.handle_key(key(KeyCode::Enter));
    assert!(app.knowledge_manager.as_ref().unwrap().narrow_preview_open);
    narrow_term.draw(|f| app.render(f)).unwrap();
    // Esc 先退回窄屏列表，再 Esc 关闭离屏管理视图
    app.handle_key(key(KeyCode::Esc));
    assert!(!app.knowledge_manager.as_ref().unwrap().narrow_preview_open);
    app.handle_key(key(KeyCode::Esc));
    assert!(app.knowledge_manager.is_none());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn offscreen_markdown_emits_native_math_images_and_draws_both_scrollbars() {
    let root = temp_dir("km-math-sb");
    let ws = root.join("ws");
    let mem_dir = root.join("memories");
    let models_path = root.join("models.json");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(&models_path, "{}").unwrap();

    // 1. 创建大量技能以确保左侧列表超出可视高度，同时在目标技能中写入行内与块级 LaTeX 公式
    for idx in 0..32 {
        let dir = ws.join(format!(".agents/skills/skill-{idx:02}"));
        std::fs::create_dir_all(&dir).unwrap();
        let body = if idx == 0 {
            format!(
                "---\nname: skill-00\ndescription: Formula test\n---\n# 公式校验\n\n单价 $P_{{eff}}$ 计算：\n\n$$\nT_{{total}} = \\frac{{B}}{{P_{{eff}}}}\n$$\n\n{}",
                (0..40)
                    .map(|i| format!("- line {i}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        } else {
            format!("---\nname: skill-{idx:02}\ndescription: filler\n---\nbody {idx}")
        };
        std::fs::write(dir.join("SKILL.md"), body).unwrap();
    }

    crate::term_image::probe::test_override::set(Some(crate::term_image::ImageProtocol::Kitty));

    let mut app = App::new(None, ws.to_string_lossy().into_owned(), None, true, false);
    app.primary_host.is_builtin = false;
    app.primary_host.builtin_launch.models_path = Some(models_path);
    app.primary_host.builtin_launch.memories_dir = Some(mem_dir);
    app.open_knowledge_manager(KnowledgeTab::Skills, Some("skill-00"));

    let mut term = Terminal::new(TestBackend::new(130, 26)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let frame = screen_text(&term);

    // 2. 校验 Kitty 模式下行内/块级公式均成功生成原生 ImagePlacement，且不残留暗色半块像素
    assert!(
        app.last_hits.image_placements.len() >= 2,
        "离屏 Markdown 预览应输出行内与块级公式原生图像放置，实际 {}",
        app.last_hits.image_placements.len()
    );
    assert!(
        !frame.contains('▀') && !frame.contains('▄'),
        "原生图形模式下块级公式应已清除半块占位像素，避免暗色色块残留"
    );

    // 3. 校验左右两栏均实际绘制了竖向滚动条 (`┃` / `│`) 且支持点击跳转
    let list_sb = app.last_hits.overlay.knowledge_manager.list_scrollbar;
    let prev_sb = app.last_hits.overlay.knowledge_manager.preview_scrollbar;
    assert!(
        list_sb.width > 0 && prev_sb.width > 0,
        "双栏超长时均应具备滚动条热区"
    );
    assert!(
        frame.contains('┃'),
        "画面中应实际绘制出滚动条滑块 `┃`，修复 draw_scrollbar_styled 参数错位"
    );
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: list_sb.x,
        row: list_sb.bottom().saturating_sub(1),
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        app.knowledge_manager.as_ref().unwrap().list_scroll > 0,
        "点击左侧列表滚动条底端应向下滚动列表"
    );

    crate::term_image::probe::test_override::set(None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn mode_persistence_roundtrips_prefs_and_restores_on_session_ready() {
    // 1. `UserPrefs` 序列化与反序列化完整保留 `execution_mode`
    let prefs = super::UserPrefs {
        execution_mode: Some("plan".into()),
        ..Default::default()
    };
    let raw = serde_json::to_string(&prefs).unwrap();
    let parsed: super::UserPrefs = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed.execution_mode.as_deref(), Some("plan"));

    // 2. SessionReady 时若存在持久模式偏好且与当前模式不同，自动下发 SetMode 恢复
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = crate::backend::BackendHandle::dummy_for_test(tx);
    let mut app = App::new(Some(handle), "/tmp/sai-mode".into(), None, true, false);
    app.apply_reloaded_user_prefs(parsed);
    assert_eq!(app.preferred_mode.as_deref(), Some("plan"));

    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-mode-1".into(),
        config_options: Vec::new(),
        modes: crate::kernel::agent::hooks::ExecutionMode::all_mode_infos(),
        current_mode: Some("default".into()),
        current_model_name: Some("test-model".into()),
        tier: None,
        is_load: false,
    });
    assert_eq!(app.current_mode, "plan");
    let mut sent_plan = false;
    while let Ok(cmd) = rx.try_recv() {
        if matches!(cmd, AcpCommand::SetMode { ref mode_id, .. } if mode_id == "plan") {
            sent_plan = true;
        }
    }
    assert!(sent_plan, "SessionReady 应向后端同步持久化模式 `plan`");

    // 3. `cycle_mode` 轮到 `yolo` 时必须弹出二次确认而不是静默切入
    app.current_mode = "accept-edits".into();
    app.cycle_mode();
    assert_eq!(
        app.picker.as_ref().map(|p| p.kind),
        Some(crate::ui::overlay::PickerKind::YoloConfirm)
    );
    assert_eq!(app.current_mode, "accept-edits");
}

#[test]
fn tui_memory_dual_scope_filter_rescope_auto_distill_and_english_ui() {
    use crate::kernel::config_store::load_memory_distill_config;
    use crate::kernel::tools::memory::{read_scoped_memory, write_scoped_memory};
    use crate::kernel::tools::memory_scope::MemoryScope;

    use super::knowledge_manager::MemoryScopeFilter;

    let root = temp_dir("dual-scope-tui");
    let ws = root.join("demo-ws");
    let mem_dir = root.join("memories");
    let models_path = root.join("models.json");
    std::fs::create_dir_all(ws.join(".git")).unwrap();
    let cwd_s = ws.to_string_lossy().into_owned();

    write_scoped_memory(
        &mem_dir,
        Some(&cwd_s),
        MemoryScope::Project,
        "repo-build",
        "# Repo Build\n- Run cargo test",
        false,
    )
    .unwrap();
    write_scoped_memory(
        &mem_dir,
        Some(&cwd_s),
        MemoryScope::Global,
        "global-style",
        "# Style\n- Concise output",
        false,
    )
    .unwrap();

    let mut app = App::new(None, cwd_s.clone(), None, true, false);
    app.primary_host.is_builtin = false;
    app.primary_host.builtin_launch.models_path = Some(models_path.clone());
    app.primary_host.builtin_launch.memories_dir = Some(mem_dir.clone());
    app.open_knowledge_manager(KnowledgeTab::Memory, None);

    // 1. 校验双作用域列表与 1/2/3 筛选快捷键
    assert_eq!(app.knowledge_manager.as_ref().unwrap().memories.len(), 2);
    app.handle_key(key(KeyCode::Char('2')));
    {
        let mgr = app.knowledge_manager.as_ref().unwrap();
        assert_eq!(mgr.memory_scope_filter, MemoryScopeFilter::Project);
        assert_eq!(mgr.visible_count(), 1);
        assert_eq!(mgr.selected_memory().unwrap().summary.name, "repo-build");
    }
    app.handle_key(key(KeyCode::Char('3')));
    {
        let mgr = app.knowledge_manager.as_ref().unwrap();
        assert_eq!(mgr.memory_scope_filter, MemoryScopeFilter::Global);
        assert_eq!(mgr.visible_count(), 1);
        assert_eq!(mgr.selected_memory().unwrap().summary.name, "global-style");
    }
    app.handle_key(key(KeyCode::Char('1')));

    // 【终端搜索】【记忆正文】名称和正文分别命中，排除词可以过滤全文
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_paste("rpbd crgtst".into());
    assert_eq!(app.knowledge_manager.as_ref().unwrap().visible_count(), 1);
    app.handle_paste(" !test".into());
    assert_eq!(app.knowledge_manager.as_ref().unwrap().visible_count(), 0);
    assert!(app.editor.is_empty());
    app.handle_key(key(KeyCode::Esc));

    // 2. 编辑 `repo-build` 并按 Ctrl+T 切换作用域为 Global，保存后旧项目文件已迁移删除
    app.knowledge_manager
        .as_mut()
        .unwrap()
        .focus_memory_by_key("project:repo-build");
    app.handle_key(key(KeyCode::Char('e')));
    app.handle_key(ctrl_key('t'));
    app.handle_key(ctrl_key('s'));
    assert!(
        read_scoped_memory(
            &mem_dir,
            Some(&cwd_s),
            "repo-build",
            Some(MemoryScope::Project)
        )
        .is_err()
    );
    assert!(
        read_scoped_memory(
            &mem_dir,
            Some(&cwd_s),
            "repo-build",
            Some(MemoryScope::Global)
        )
        .is_ok()
    );

    // 3. 按 `a` 翻转压缩后自动记忆提炼开关并验证持久化至 models.json
    assert!(
        app.knowledge_manager
            .as_ref()
            .unwrap()
            .memory_distill
            .auto_distill_on_compaction
    );
    app.handle_key(key(KeyCode::Char('a')));
    assert!(
        !app.knowledge_manager
            .as_ref()
            .unwrap()
            .memory_distill
            .auto_distill_on_compaction
    );
    assert!(!load_memory_distill_config(Some(&models_path)).auto_distill_on_compaction);

    // 4. 英文界面渲染宽屏 Memory 标签页，确认无中文泄露且显示 Project/Global/Auto-Distill
    app.tool_labels = crate::i18n::UiLang::Semantic;
    let mut term = Terminal::new(TestBackend::new(130, 26)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let frame = screen_text(&term);
    assert!(frame.contains("[Project]") && frame.contains("[Global]"));
    assert!(frame.contains("Auto-Distill:Off"));

    let _ = std::fs::remove_dir_all(&root);
}
