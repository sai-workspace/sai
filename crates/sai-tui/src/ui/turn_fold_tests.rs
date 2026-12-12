//! 【TUI 测试】【回合过程自动折叠】验证 AI 完成最终答复后自动折叠最后一条正文前的全部过程，
//! 以及点击展开/收起、多轮隔离、无最终正文不折叠、Ctrl+O 切换、侧栏自动展开与历史回放折叠。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

use crate::acp::{AcpEvent, PlanItem, SessionUpdate};
use crate::app::App;
use crate::theme::{self, ThemePreset};
use crate::ui::rows::ToolLabelStyle;

/// 将 `TestBackend` 缓冲区转为多行纯文本，便于断言终端实际渲染结果。
fn render_text(app: &mut App, w: u16, h: u16) -> String {
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        out.push('\n');
    }
    out
}

/// 在指定终端坐标触发一次完整左键点击（按下 + 抬起）。
fn click_at(app: &mut App, col: u16, row: u16) {
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }
}

#[test]
fn finish_turn_collapses_everything_before_final_assistant_body_and_toggles_on_click() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/sai-turn-fold".into(), None, true, false);
    app.connecting = false;
    app.auto_follow = false;
    app.scroll = 0;

    // 1. 构造仍在流式进行中的完整回合：用户提问 + 计划 + 思考 + 读取工具 + 中间回复 + 命令工具 + 最终正文
    app.transcript.push_user("请检查配置并给出最终结论".into(), Vec::new());
    app.transcript.update_plan(vec![
        PlanItem {
            content: "读取配置文件".into(),
            status: "completed".into(),
        },
        PlanItem {
            content: "执行测试验证".into(),
            status: "completed".into(),
        },
    ]);
    app.transcript.append_thought("先检查 Cargo.toml 与 main.rs 中的配置项");
    app.transcript.finish_open_thoughts();
    app.transcript.upsert_tool(
        "c_read_1".into(),
        Some("read_file".into()),
        Some("Cargo.toml".into()),
        Some("read".into()),
        Some("completed".into()),
        None,
        Some("[package]\nname = \"sai\"".into()),
        Vec::new(),
    );
    app.transcript.upsert_tool(
        "c_read_2".into(),
        Some("read_file".into()),
        Some("src/main.rs".into()),
        Some("read".into()),
        Some("completed".into()),
        None,
        Some("fn main() {}".into()),
        Vec::new(),
    );
    app.transcript.append_assistant("已读完两个关键文件，接下来运行编译校验。");
    app.transcript.upsert_tool(
        "c_cmd".into(),
        Some("run_command".into()),
        Some("cargo check".into()),
        Some("execute".into()),
        Some("completed".into()),
        None,
        Some("Finished dev".into()),
        Vec::new(),
    );
    app.transcript.append_assistant("最终结论：所有配置与编译检查均已通过。");

    // 2. 回合尚未结束（流式阶段）时不得提前折叠，过程与最终正文均应实时可见
    let live_view = render_text(&mut app, 120, 40);
    assert!(
        live_view.contains("已读完两个关键文件") && live_view.contains("cargo check"),
        "process entries must remain visible while turn is still streaming:\n{live_view}"
    );
    assert!(
        !live_view.contains("已折叠过程"),
        "must not emit collapsed turn bar before finish_turn:\n{live_view}"
    );

    // 3. AI 完成最终答复后，自动折叠最后一条正文前的所有内容，仅保留用户提问、单行折叠摘要与最终正文
    app.transcript.finish_turn("Gemini 4", "end_turn", None);
    let anchor_id = app.transcript.entries.last().unwrap().id;
    assert!(
        app.transcript.is_turn_fold_collapsed(anchor_id),
        "completed turn with final assistant body must auto-collapse preceding process"
    );

    let collapsed_view = render_text(&mut app, 120, 40);
    assert!(
        collapsed_view.contains("请检查配置并给出最终结论"),
        "user prompt must stay visible:\n{collapsed_view}"
    );
    assert!(
        collapsed_view.contains("已折叠过程")
            && collapsed_view.contains("1 次思考")
            && collapsed_view.contains("3 次工具")
            && collapsed_view.contains("1 份计划")
            && collapsed_view.contains("1 段中间回复"),
        "collapsed summary bar should reflect full turn process stats:\n{collapsed_view}"
    );
    assert!(
        !collapsed_view.contains("已读完两个关键文件")
            && !collapsed_view.contains("cargo check")
            && !collapsed_view.contains("Cargo.toml"),
        "preceding interim assistant text and tools must be hidden when collapsed:\n{collapsed_view}"
    );
    assert!(
        collapsed_view.contains("最终结论：所有配置与编译检查均已通过。") && collapsed_view.contains("▣"),
        "final assistant reply and done line must remain visible:\n{collapsed_view}"
    );

    // 4. 点击折叠摘要条后原地展开全部过程，并在顶/底均提供可点击的收起控制条
    let (&fold_row_y, &hit_anchor) = app
        .last_hits
        .turn_fold_rows
        .iter()
        .next()
        .expect("collapsed summary bar must register turn_fold_rows hitbox");
    assert_eq!(hit_anchor, anchor_id);
    let body_x = app.last_hits.body.x;
    click_at(&mut app, body_x + 3, fold_row_y);
    assert!(
        !app.transcript.is_turn_fold_collapsed(anchor_id),
        "clicking collapsed bar should expand turn process"
    );

    let expanded_view = render_text(&mut app, 120, 40);
    assert!(
        expanded_view.contains("执行过程")
            && expanded_view.contains("▴ 收起过程")
            && expanded_view.contains("已读完两个关键文件")
            && expanded_view.contains("cargo check")
            && expanded_view.contains("最终结论：所有配置与编译检查均已通过。"),
        "expanded view must show header, inner process, footer collapse bar, and final body:\n{expanded_view}"
    );

    // 5. 点击底部「▴ 收起过程」控制条再次折叠（无需回滚到顶部）
    let mut fold_rows: Vec<u16> = app.last_hits.turn_fold_rows.keys().copied().collect();
    fold_rows.sort_unstable();
    assert_eq!(
        fold_rows.len(),
        2,
        "expanded turn process should expose both top header and bottom collapse hitboxes"
    );
    let bottom_collapse_y = *fold_rows.last().unwrap();
    let body_x = app.last_hits.body.x;
    click_at(&mut app, body_x + 2, bottom_collapse_y);
    assert!(
        app.transcript.is_turn_fold_collapsed(anchor_id),
        "clicking bottom collapse bar must re-collapse turn process"
    );
    let recollapsed_view = render_text(&mut app, 120, 40);
    assert!(
        recollapsed_view.contains("已折叠过程") && !recollapsed_view.contains("已读完两个关键文件"),
        "re-collapsed view must hide process details again:\n{recollapsed_view}"
    );
}

#[test]
fn multi_turn_async_followup_isolation_and_ctrl_o_global_toggle() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/sai-multi-turn".into(), None, true, false);
    app.connecting = false;
    app.auto_follow = false;
    app.scroll = 0;

    // 1. 第一轮常规对话
    app.transcript.push_user("第一轮提问".into(), Vec::new());
    app.transcript.append_thought("第一轮思考内容");
    app.transcript.append_assistant("第一轮最终答复");
    app.transcript.finish_turn("Gemini 4", "end_turn", None);
    let turn1_anchor = app.transcript.entries.last().unwrap().id;

    // 2. 无新 User 条目的异步续答回合（前置 Notice 不应被误吞）
    app.transcript.push_notice("系统技能提示", false);
    app.transcript.upsert_tool(
        "c_async".into(),
        Some("run_command".into()),
        Some("echo async_done".into()),
        Some("execute".into()),
        Some("completed".into()),
        None,
        Some("async_done".into()),
        Vec::new(),
    );
    app.transcript.append_assistant("异步续答最终正文");
    app.transcript.finish_turn("Gemini 4", "end_turn", None);
    let async_anchor = app.transcript.entries.last().unwrap().id;

    // 3. 第二轮包含失败工具的对话
    app.transcript.push_user("第二轮提问".into(), Vec::new());
    app.transcript.upsert_tool(
        "c_fail".into(),
        Some("run_command".into()),
        Some("false".into()),
        Some("execute".into()),
        Some("failed".into()),
        None,
        Some("exit 1".into()),
        Vec::new(),
    );
    app.transcript.append_assistant("第二轮最终答复");
    app.transcript.finish_turn("Gemini 4", "end_turn", None);
    let turn2_anchor = app.transcript.entries.last().unwrap().id;

    assert!(app.transcript.is_turn_fold_collapsed(turn1_anchor));
    assert!(app.transcript.is_turn_fold_collapsed(async_anchor));
    assert!(app.transcript.is_turn_fold_collapsed(turn2_anchor));

    // 4. 三轮的最终答复与前置 Notice 均保持独立可见，且第二轮显示失败计数
    let view = render_text(&mut app, 120, 42);
    assert!(
        view.contains("第一轮最终答复")
            && view.contains("系统技能提示")
            && view.contains("异步续答最终正文")
            && view.contains("第二轮最终答复")
            && view.contains("1 失败"),
        "all turn final replies and leading notice must stay visible:\n{view}"
    );
    assert!(
        !view.contains("第一轮思考内容") && !view.contains("echo async_done"),
        "each turn's process entries must be folded:\n{view}"
    );

    // 5. 单独展开第一轮不影响异步回合与第二轮
    assert!(app.transcript.toggle_turn_fold(turn1_anchor));
    assert!(!app.transcript.is_turn_fold_collapsed(turn1_anchor));
    assert!(app.transcript.is_turn_fold_collapsed(async_anchor));
    assert!(app.transcript.is_turn_fold_collapsed(turn2_anchor));

    // 6. Ctrl+O 批量展开全部过程，再次按下重新折叠全部过程
    app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    assert!(!app.transcript.is_turn_fold_collapsed(turn1_anchor));
    assert!(!app.transcript.is_turn_fold_collapsed(async_anchor));
    assert!(!app.transcript.is_turn_fold_collapsed(turn2_anchor));

    app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    assert!(app.transcript.is_turn_fold_collapsed(turn1_anchor));
    assert!(app.transcript.is_turn_fold_collapsed(async_anchor));
    assert!(app.transcript.is_turn_fold_collapsed(turn2_anchor));
}

#[test]
fn edge_cases_do_not_fold_pure_reply_tool_only_or_cancelled_turns() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/sai-fold-edges".into(), None, true, false);
    app.connecting = false;
    app.auto_follow = false;
    app.scroll = 0;

    // 1. 纯正文回复（前方无任何过程条目）：不得出现空折叠条
    app.transcript.push_user("你好".into(), Vec::new());
    app.transcript.append_assistant("你好，有什么可以帮你的？");
    app.transcript.finish_turn("Gemini 4", "end_turn", None);
    assert!(app.transcript.active_turn_folds().is_empty());

    // 2. 仅工具结尾（无最终正文）：不得折叠唯一可见的工具记录
    app.transcript.push_user("仅执行检查".into(), Vec::new());
    app.transcript.append_thought("准备检查");
    app.transcript.upsert_tool(
        "c_only".into(),
        Some("run_command".into()),
        Some("cargo test".into()),
        Some("execute".into()),
        Some("completed".into()),
        None,
        None,
        Vec::new(),
    );
    app.transcript.finish_turn("Gemini 4", "end_turn", None);
    assert!(app.transcript.active_turn_folds().is_empty());

    // 3. 被用户手动中断（cancelled）：不得自动折叠，保留排查现场
    app.transcript.push_user("长任务".into(), Vec::new());
    app.transcript.append_thought("分析中");
    app.transcript.append_assistant("输出到一半");
    app.transcript.finish_turn("Gemini 4", "cancelled", None);
    assert!(app.transcript.active_turn_folds().is_empty());

    let view = render_text(&mut app, 120, 40);
    assert!(
        !view.contains("已折叠过程") && view.contains("cargo test") && view.contains("输出到一半"),
        "pure reply, tool-only, and cancelled turns must not be auto-folded:\n{view}"
    );
}

#[test]
fn session_resume_replay_folds_completed_turns_and_sidebar_jump_expands_hidden_entry() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/sai-replay-fold".into(), None, true, false);
    app.tool_labels = ToolLabelStyle::Semantic;
    app.connecting = true;
    app.pending_resume = Some("sess-hist-1".into());
    app.auto_follow = false;
    app.scroll = 0;

    // 1. 模拟加载历史会话逐条回放两轮记录（第 1 轮已完成最终答复，第 2 轮停留在工具调用未收尾）
    let replay = [
        SessionUpdate::UserMessageChunk {
            text: "Inspect src/lib.rs".into(),
            images: Vec::new(),
        },
        SessionUpdate::AgentThoughtChunk("Reading lib.rs first".into()),
        SessionUpdate::ToolCall {
            call_id: "hist_t1".into(),
            name: "read_file".into(),
            title: "src/lib.rs".into(),
            kind: "read".into(),
            status: "completed".into(),
            raw_input: None,
            output: Some("pub fn demo() {}".into()),
            diffs: Vec::new(),
            images: Vec::new(),
        },
        SessionUpdate::Plan(vec![PlanItem {
            content: "Review exported API".into(),
            status: "completed".into(),
        }]),
        SessionUpdate::AgentMessageChunk("Summary: lib.rs exports demo().".into()),
        SessionUpdate::UserMessageChunk {
            text: "Run smoke check".into(),
            images: Vec::new(),
        },
        SessionUpdate::ToolCall {
            call_id: "hist_t2".into(),
            name: "run_command".into(),
            title: "cargo check".into(),
            kind: "execute".into(),
            status: "completed".into(),
            raw_input: None,
            output: Some("ok".into()),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    ];
    for update in replay {
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-hist-1".into(),
            update,
        });
    }
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-hist-1".into(),
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: true,
    });

    // 2. 第 1 轮已完成最终答复应自动收起（英文 Semantic 文案），第 2 轮无最终正文保持展开可见
    let folds = app.transcript.active_turn_folds();
    assert_eq!(folds.len(), 1, "only completed turn with final assistant body should fold");
    assert!(folds[0].collapsed);
    let plan_entry_id = app.transcript.latest_plan_entry_id.expect("plan entry id");

    let view = render_text(&mut app, 130, 36);
    assert!(
        view.contains("Collapsed process")
            && view.contains("1 thought")
            && view.contains("1 tool")
            && view.contains("1 plan")
            && view.contains("Summary: lib.rs exports demo().")
            && view.contains("cargo check"),
        "replayed session should render English collapsed process bar and preserve incomplete turn:\n{view}"
    );
    assert!(
        !view.contains("Reading lib.rs first"),
        "folded historical thought should stay hidden before expanding:\n{view}"
    );

    // 3. 模拟点击侧栏任务条目跳转：自动展开所属折叠回合，使被隐藏条目立即可见
    assert!(app.transcript.set_entry_expanded(plan_entry_id, true));
    assert!(
        !app.transcript.is_turn_fold_collapsed(folds[0].anchor_id),
        "expanding an entry inside a collapsed turn must auto-expand its turn fold"
    );
    let expanded = render_text(&mut app, 130, 36);
    assert!(
        expanded.contains("Process")
            && expanded.contains("Collapse process")
            && expanded.contains("Review exported API"),
        "auto-expanded turn must show plan detail and semantic collapse controls:\n{expanded}"
    );
}

#[test]
fn async_goal_code_mode_turn_does_not_split_after_slow_exec_and_folds_all_nested_tools() {
    use std::time::{Duration, Instant};

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/sai-cm-goal".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("sess-cm-1".into());
    app.auto_follow = false;
    app.scroll = 0;

    // 1. 用户下发 /goal 指令并结束首轮指令回执，随后进入无 PromptFinished 的异步自动续跑
    app.transcript
        .push_user("/goal 审计 Code Mode 工具".into(), Vec::new());
    app.transcript.append_assistant("已启动长程目标。");
    app.transcript.finish_turn("Gemini 4", "end_turn", None);

    // 2. 异步续跑触发 Code Mode exec + 嵌套 bash/read，模拟 exec 耗时 4 秒返回终态
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-cm-1".into(),
        update: SessionUpdate::AgentThoughtChunk("准备通过 Code Mode 批量执行审计脚本".into()),
    });
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-cm-1".into(),
        update: SessionUpdate::ToolCall {
            call_id: "cm_1".into(),
            name: "exec".into(),
            title: "exec: const r = await tools.bash(...)".into(),
            kind: "code_mode".into(),
            status: "in_progress".into(),
            raw_input: Some(serde_json::json!({ "code": "const r = await tools.bash({ command: \"echo ok\" });" })),
            output: None,
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-cm-1".into(),
        update: SessionUpdate::ToolCall {
            call_id: "cm_1__cm_1".into(),
            name: "bash".into(),
            title: "echo ok".into(),
            kind: "execute".into(),
            status: "completed".into(),
            raw_input: Some(serde_json::json!({ "command": "echo ok" })),
            output: Some("ok".into()),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    // 模拟 exec 已运行 4s 后返回终态，紧接着模型思考首字等待 3s（必须不能中途切出空 done_line）
    app.async_turn_last_event = Some(Instant::now() - Duration::from_secs(4));
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-cm-1".into(),
        update: SessionUpdate::ToolCallUpdate {
            call_id: "cm_1".into(),
            name: None,
            title: None,
            kind: None,
            status: Some("completed".into()),
            raw_input: None,
            output: Some("ok".into()),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    app.async_turn_last_event = Some(Instant::now() - Duration::from_secs(3));
    assert!(
        !app.tick_timers(),
        "post-tool LLM TTFT gap (3s) must not prematurely close async Code Mode turn"
    );

    // 3. 模型输出最终结论与 Usage，静默 600ms 后自动收尾并整段折叠 Code Mode exec 与嵌套工具
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-cm-1".into(),
        update: SessionUpdate::AgentMessageChunk("审计完成：所有 Code Mode 检查均通过。".into()),
    });
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-cm-1".into(),
        update: SessionUpdate::Usage {
            used: 18_000,
            size: 1_000_000,
        },
    });
    app.async_turn_last_event = Some(Instant::now() - Duration::from_millis(600));
    assert!(app.tick_timers(), "async Code Mode turn should settle after Usage + 500ms");

    let anchor_id = app.transcript.entries.last().unwrap().id;
    assert!(
        app.transcript.is_turn_fold_collapsed(anchor_id),
        "Code Mode exec and nested tools must collapse into turn fold once final reply settles"
    );
    let view = render_text(&mut app, 120, 36);
    assert!(
        view.contains("已折叠过程")
            && view.contains("2 次工具")
            && view.contains("审计完成：所有 Code Mode 检查均通过。"),
        "collapsed view should summarize both Code Mode exec and nested tool:\n{view}"
    );
    assert!(
        !view.contains("echo ok"),
        "nested tool inside Code Mode should be hidden when collapsed:\n{view}"
    );
}

#[test]
fn partial_failure_in_turn_fold_uses_yellow_checkmark_instead_of_warning_icon() {
    use crate::theme;
    use crate::transcript::{ToolLabelStyle, Transcript};
    use crate::ui::rows::{MdCache, build_body};

    // 1. 构造含 1 次成功工具与 1 次失败工具的已完成回合（部分失败）
    let mut tr = Transcript::new();
    tr.push_user("检查两个文件并给出结论".into(), Vec::new());
    tr.upsert_tool(
        "t1".into(),
        Some("read_file".into()),
        Some("read_file src/ok.rs".into()),
        Some("read".into()),
        Some("completed".into()),
        None,
        Some("ok".into()),
        Vec::new(),
    );
    tr.upsert_tool(
        "t2".into(),
        Some("bash".into()),
        Some("cargo check".into()),
        Some("execute".into()),
        Some("failed".into()),
        None,
        Some("exit 1".into()),
        Vec::new(),
    );
    tr.append_assistant("已完成排查并定位失败原因。");
    tr.finish_turn("DeepSeek", "end_turn", None);

    let mut cache = MdCache::new();
    let built = build_body(&tr, &[], 100, false, 0, ToolLabelStyle::default(), &mut cache);
    let fold_row = built
        .rows
        .iter()
        .find(|r| r.action == crate::ui::rows::RowAction::ToggleTurnFold)
        .expect("应生成回合过程折叠摘要行");

    let full_text: String = fold_row.spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(
        full_text.starts_with("✓ "),
        "部分失败的回合工作过程折叠条应使用对勾 `✓` 而非警告图标：{full_text}"
    );
    assert!(
        !full_text.starts_with("△ "),
        "部分失败不应出现警告三角图标：{full_text}"
    );
    assert_eq!(
        fold_row.spans[0].style,
        theme::warn(),
        "部分失败对勾应使用黄色/琥珀警告色调 theme::warn()"
    );
    assert!(
        full_text.contains("1 失败") || full_text.contains("1 failed"),
        "部分失败仍应保留失败计数提示：{full_text}"
    );
}

#[test]
fn live_steer_mid_turn_collapses_both_pre_steer_and_post_steer_process_segments() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/sai-steer-fold".into(), None, true, false);
    app.connecting = false;
    app.auto_follow = false;
    app.scroll = 0;

    // 1. 首条请求执行多步思考、中间回复、提问与命令，随后在回合未收尾前收到用户并发插话（live steer）
    app.transcript.push_user("安装并配置 Funnel".into(), Vec::new());
    app.transcript.append_thought("先检查本地服务状态");
    app.transcript.upsert_tool(
        "c1".into(),
        Some("bash".into()),
        Some("systemctl --user status devshell".into()),
        Some("execute".into()),
        Some("completed".into()),
        None,
        Some("ok".into()),
        Vec::new(),
    );
    app.transcript.append_assistant("本地部分已就绪，需要确认 Funnel 是否开启。");
    app.transcript.upsert_tool(
        "c_ask".into(),
        Some("ask_user".into()),
        Some("Funnel 是否已在管理台启用？".into()),
        Some("question".into()),
        Some("completed".into()),
        None,
        Some("Custom: 你自己调查一下".into()),
        Vec::new(),
    );
    app.transcript.append_thought("用户让我自行调查 Funnel 状态");
    app.transcript.upsert_tool(
        "c2".into(),
        Some("bash".into()),
        Some("tailscale funnel status".into()),
        Some("execute".into()),
        Some("completed".into()),
        None,
        Some("running".into()),
        Vec::new(),
    );

    // 并发插话落入当前未收尾回合，插话前并无 done_line
    app.transcript.push_user("Tailscale Funnel is ready to use".into(), Vec::new());
    let steer_user_id = app.transcript.entries.last().unwrap().id;

    // 2. 插话后继续执行工具并给出最终答复
    app.transcript.append_thought("验证公网端点可用性");
    app.transcript.upsert_tool(
        "c3".into(),
        Some("bash".into()),
        Some("tailscale status --json".into()),
        Some("execute".into()),
        Some("completed".into()),
        None,
        Some("online".into()),
        Vec::new(),
    );
    app.transcript.append_assistant("已完成：公网 MCP 端点已验证可用。");
    let final_asst_id = app.transcript.entries.last().unwrap().id;

    app.transcript.finish_turn("Gemini 4", "end_turn", None);

    // 3. 插话前段（以 steer_user_id 为边界锚点）与插话后段（以 final_asst_id 为正文锚点）必须全部自动折叠
    assert!(
        app.transcript.is_turn_fold_collapsed(steer_user_id),
        "live steer 之前未闭合的思考、工具、中间回复与提问过程必须一并自动收起"
    );
    assert!(
        app.transcript.is_turn_fold_collapsed(final_asst_id),
        "live steer 之后最终正文前的过程也必须自动收起"
    );
    assert_eq!(app.transcript.active_turn_folds().len(), 2);

    let collapsed_view = render_text(&mut app, 120, 40);
    assert!(
        collapsed_view.contains("安装并配置 Funnel")
            && collapsed_view.contains("Tailscale Funnel is ready to use")
            && collapsed_view.contains("已完成：公网 MCP 端点已验证可用。"),
        "两条用户消息与最终答复必须保持可见:\n{collapsed_view}"
    );
    assert!(
        !collapsed_view.contains("本地部分已就绪")
            && !collapsed_view.contains("tailscale funnel status")
            && !collapsed_view.contains("tailscale status --json"),
        "插话前后的过程条目与中间回复都应处于折叠隐藏状态:\n{collapsed_view}"
    );

    // 4. 点击插话前段折叠条可独立展开并保留插话气泡与后段收起态
    let pre_steer_row = app
        .last_hits
        .turn_fold_rows
        .iter()
        .find_map(|(&y, &id)| (id == steer_user_id).then_some(y))
        .expect("插话前段折叠条必须注册点击热区");
    let body_x = app.last_hits.body.x;
    click_at(&mut app, body_x + 3, pre_steer_row);
    assert!(!app.transcript.is_turn_fold_collapsed(steer_user_id));
    assert!(app.transcript.is_turn_fold_collapsed(final_asst_id));

    let expanded_view = render_text(&mut app, 120, 48);
    assert!(
        expanded_view.contains("本地部分已就绪")
            && expanded_view.contains("tailscale funnel status")
            && expanded_view.contains("Tailscale Funnel is ready to use")
            && !expanded_view.contains("tailscale status --json"),
        "展开前段后应仅显示前段过程明细并保持后段收起:\n{expanded_view}"
    );

    // 5. 历史回放调用 collapse_completed_turns 时同样应折叠前段被插话打断的过程
    app.transcript.collapse_completed_turns();
    assert!(app.transcript.is_turn_fold_collapsed(steer_user_id));
    assert!(app.transcript.is_turn_fold_collapsed(final_asst_id));
}

#[test]
fn trailing_whitespace_chunks_and_post_prose_plan_still_collapse_process_before_final_reply() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/sai-trailing-fold".into(), None, true, false);
    app.connecting = false;
    app.auto_follow = false;
    app.scroll = 0;

    // 1. 最终正文后若模型补发空白思考/空白正文块，不得新建空条目破坏末尾锚点
    app.transcript.push_user("排查端口监听".into(), Vec::new());
    app.transcript.append_thought("先检查本地端口");
    app.transcript.upsert_tool(
        "t1".into(),
        Some("bash".into()),
        Some("ss -tlnp".into()),
        Some("execute".into()),
        Some("completed".into()),
        None,
        Some("127.0.0.1:17890".into()),
        Vec::new(),
    );
    app.transcript.append_assistant("端口 17890 监听正常。");
    let prose_id_1 = app.transcript.entries.last().unwrap().id;
    app.transcript.append_thought("");
    app.transcript.append_thought("   \n\t  ");
    app.transcript.finish_turn("Gemini 4", "end_turn", None);
    assert!(
        app.transcript.is_turn_fold_collapsed(prose_id_1),
        "尾部空白思考块不应阻止最终正文前的过程折叠"
    );

    // 2. 最终正文后若紧跟 Plan 更新（导致 entries.last() 不再是 Assistant），finish_turn 仍应折叠最终正文前的过程
    app.transcript.push_user("继续校验配置并更新计划".into(), Vec::new());
    app.transcript.append_thought("读取配置文件");
    app.transcript.upsert_tool(
        "t2".into(),
        Some("read_file".into()),
        Some("Cargo.toml".into()),
        Some("read".into()),
        Some("completed".into()),
        None,
        Some("[package]".into()),
        Vec::new(),
    );
    app.transcript.append_assistant("校验完成，配置无误。");
    let prose_id_2 = app.transcript.entries.last().unwrap().id;
    app.transcript.update_plan(vec![PlanItem {
        content: "校验配置".into(),
        status: "completed".into(),
    }]);
    app.transcript.finish_turn("Gemini 4", "end_turn", None);
    assert!(
        app.transcript.is_turn_fold_collapsed(prose_id_2),
        "最终正文后紧跟 Plan 时仍应自动折叠最终正文前置过程"
    );

    let view = render_text(&mut app, 120, 40);
    assert!(
        view.contains("端口 17890 监听正常。")
            && view.contains("校验完成，配置无误。")
            && !view.contains("ss -tlnp")
            && !view.contains("先检查本地端口"),
        "两轮的前置思考与工具均应处于折叠态:\n{view}"
    );
}
