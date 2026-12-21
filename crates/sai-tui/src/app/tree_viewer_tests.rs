//! 【会话分支树与 Jev TUI 展示】【端到端回归测试】验证：
//! 1. Jev 路由预选与权限审计在内置内核实时广播 `jev_route`/`jev_audit` 卡片事件，
//!    并在 TUI 正文卡片、展开得分明细、底部流光状态行及历史回放中正确呈现且不误入后台任务；
//! 2. `/tree` 双模命令分发、内置内核树快照导出（穿透内部节点并标记分叉点/激活路径）、
//!    原地跳转分支并回放目标分支时间线、交互视图过滤/搜索/宽窄屏渲染与快捷键跳转/分叉。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};
use unicode_width::UnicodeWidthStr;

use crate::acp::{
    AcpCommand, AcpEvent, SessionTreeNode, SessionTreeNodeKind, SessionTreeSnapshot, SessionUpdate,
};
use crate::backend::BackendHandle;
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmUsage, ModelSpec, StopReason,
    StreamDelta, StreamOptions,
};
use crate::kernel::jev::client::{JevEvaluator, SystemOneReply};
use crate::kernel::jev::{JevAuditConfig, JevConfig};
use crate::kernel::tools::BoxFuture;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};
use crate::theme::{self, ThemePreset};

use super::App;
use super::tree_viewer::{TreeFilterMode, TreeViewerState, VisibleTreeRow};

fn render_text(app: &mut App, w: u16, h: u16) -> String {
    theme::init(ThemePreset::CatppuccinMocha, true);
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut x = 0u16;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        out.push('\n');
    }
    out
}

fn make_sample_tree_snapshot() -> SessionTreeSnapshot {
    SessionTreeSnapshot {
        session_id: "sess-tree-001".into(),
        session_title: "排查分支跳转".into(),
        cwd: "/tmp/repo".into(),
        active_leaf_id: Some("asst-b2".into()),
        total_entries: 7,
        branch_count: 2,
        nodes: vec![
            SessionTreeNode {
                id: "root".into(),
                short_id: "root".into(),
                parent_id: None,
                depth: 0,
                kind: SessionTreeNodeKind::Root,
                has_tool_calls: false,
                timestamp: "2026-12-06T09:00:00Z".into(),
                summary: "会话起点 · 排查分支跳转".into(),
                detail_markdown: "## 会话起点".into(),
                user_text: None,
                is_active_leaf: false,
                on_active_path: true,
                child_count: 1,
            },
            SessionTreeNode {
                id: "user-1".into(),
                short_id: "user-1".into(),
                parent_id: Some("root".into()),
                depth: 1,
                kind: SessionTreeNodeKind::User,
                has_tool_calls: false,
                timestamp: "2026-12-06T09:00:01Z".into(),
                summary: "检查项目编译错误".into(),
                detail_markdown: "## 用户消息\n\n检查项目编译错误".into(),
                user_text: Some("检查项目编译错误".into()),
                is_active_leaf: false,
                on_active_path: true,
                child_count: 2,
            },
            SessionTreeNode {
                id: "asst-a1".into(),
                short_id: "asst-a1".into(),
                parent_id: Some("user-1".into()),
                depth: 2,
                kind: SessionTreeNodeKind::Assistant,
                has_tool_calls: false,
                timestamp: "2026-12-06T09:00:02Z".into(),
                summary: "分支 A：采用方案一修复".into(),
                detail_markdown: "## 助手回复\n\n分支 A：采用方案一修复".into(),
                user_text: None,
                is_active_leaf: false,
                on_active_path: false,
                child_count: 1,
            },
            SessionTreeNode {
                id: "tool-a1".into(),
                short_id: "tool-a1".into(),
                parent_id: Some("asst-a1".into()),
                depth: 3,
                kind: SessionTreeNodeKind::ToolResult,
                has_tool_calls: false,
                timestamp: "2026-12-06T09:00:03Z".into(),
                summary: "bash (成功): ok".into(),
                detail_markdown: "## 工具结果\n\nok".into(),
                user_text: None,
                is_active_leaf: false,
                on_active_path: false,
                child_count: 0,
            },
            SessionTreeNode {
                id: "user-b2".into(),
                short_id: "user-b2".into(),
                parent_id: Some("user-1".into()),
                depth: 2,
                kind: SessionTreeNodeKind::User,
                has_tool_calls: false,
                timestamp: "2026-12-06T09:01:00Z".into(),
                summary: "改用方案二重写".into(),
                detail_markdown: "## 用户消息\n\n改用方案二重写".into(),
                user_text: Some("改用方案二重写".into()),
                is_active_leaf: false,
                on_active_path: true,
                child_count: 1,
            },
            SessionTreeNode {
                id: "asst-b2".into(),
                short_id: "asst-b2".into(),
                parent_id: Some("user-b2".into()),
                depth: 3,
                kind: SessionTreeNodeKind::Assistant,
                has_tool_calls: false,
                timestamp: "2026-12-06T09:01:05Z".into(),
                summary: "分支 B：已完成方案二实现".into(),
                detail_markdown: "## 助手回复\n\n分支 B：已完成方案二实现".into(),
                user_text: None,
                is_active_leaf: true,
                on_active_path: true,
                child_count: 0,
            },
        ],
    }
}

struct MockLlm {
    steps: Mutex<VecDeque<AssistantMessage>>,
}

impl MockLlm {
    fn text_msg(body: &str) -> AssistantMessage {
        AssistantMessage {
            content: vec![ContentBlock::Text { text: body.into() }],
            api: crate::kernel::ai::WireApi::AnthropicMessages,
            provider: "mock".into(),
            model: "mock-model".into(),
            usage: LlmUsage {
                input: 20,
                output: 10,
                total_tokens: 30,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        }
    }

    fn tool_msg(id: &str, name: &str, args: Value) -> AssistantMessage {
        AssistantMessage {
            content: vec![ContentBlock::ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: args,
                raw_arguments: None,
            }],
            api: crate::kernel::ai::WireApi::AnthropicMessages,
            provider: "mock".into(),
            model: "mock-model".into(),
            usage: LlmUsage {
                input: 20,
                output: 10,
                total_tokens: 30,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 1,
        }
    }
}

impl LlmClient for MockLlm {
    fn stream<'a>(
        &'a self,
        _model: &'a ModelSpec,
        _context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, AssistantMessage> {
        let msg = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Self::text_msg("ok"));
        Box::pin(async move {
            if let Some(tx) = delta_tx {
                let text = msg.joined_text();
                if !text.is_empty() {
                    let _ = tx.send(StreamDelta::Text(text));
                }
            }
            msg
        })
    }
}

#[test]
fn jev_cards_and_live_activity_render_in_tui_without_background_leak() {
    let mut app = App::new(None, "/tmp/sai-jev-ui".into(), None, true, false);
    app.connecting = false;
    app.busy = true;
    app.transcript.session_id = Some("s1".into());
    app.transcript
        .push_user("查看时间并执行修改".into(), Vec::new());

    // 1. 进行中 Jev 路由卡片应同步驱动底部流光「Jev 路由评估中」且不被误归类为后台任务
    app.handle_session_update(SessionUpdate::ToolCall {
        call_id: "jev-route-1".into(),
        name: "jev_route".into(),
        title: "评估 6 项候选（工具 3 · 技能 2 · 记忆 1）".into(),
        kind: "jev_route".into(),
        status: "in_progress".into(),
        raw_input: None,
        output: None,
        diffs: Vec::new(),
        images: Vec::new(),
    });
    assert!(!app.background.has_running());
    let live_route = render_text(&mut app, 110, 26);
    assert!(
        live_route.contains("Jev 路由"),
        "live route card:\n{live_route}"
    );
    assert!(
        live_route.contains("Jev 路由评估中"),
        "expected bottom shimmer for Jev routing:\n{live_route}"
    );

    // 2. 路由完成后展示解锁名称，点击展开可见得分明细
    app.handle_session_update(SessionUpdate::ToolCallUpdate {
        call_id: "jev-route-1".into(),
        name: None,
        title: Some("工具 clock_now (128ms)".into()),
        kind: None,
        status: Some("completed".into()),
        raw_input: None,
        output: Some("阶段: 回合前导预选\n  [工具] clock_now  p=0.93".into()),
        diffs: Vec::new(),
        images: Vec::new(),
    });
    // 3. 进行中 Jev 权限审计应驱动底部流光「Jev 权限审计中」，结束后呈现自动放行/降级标签
    app.handle_session_update(SessionUpdate::ToolCall {
        call_id: "jev-audit-1".into(),
        name: "jev_audit".into(),
        title: "审核 write: out.txt".into(),
        kind: "jev_audit".into(),
        status: "in_progress".into(),
        raw_input: None,
        output: None,
        diffs: Vec::new(),
        images: Vec::new(),
    });
    let live_audit = render_text(&mut app, 110, 26);
    assert!(
        live_audit.contains("Jev 权限审计中"),
        "expected bottom shimmer for Jev auditing:\n{live_audit}"
    );

    app.handle_session_update(SessionUpdate::ToolCallUpdate {
        call_id: "jev-audit-1".into(),
        name: None,
        title: Some("自动放行 write (p=0.96, confidence=0.91 · 84ms)".into()),
        kind: None,
        status: Some("completed".into()),
        raw_input: None,
        output: Some("裁决: 自动放行\n工具: write".into()),
        diffs: Vec::new(),
        images: Vec::new(),
    });
    app.handle_session_update(SessionUpdate::ToolCall {
        call_id: "jev-audit-2".into(),
        name: "jev_audit".into(),
        title: "Jev审计降级 · bash (210ms)".into(),
        kind: "jev_audit".into(),
        status: "escalated".into(),
        raw_input: None,
        output: Some("裁决: 降级转人工确认".into()),
        diffs: Vec::new(),
        images: Vec::new(),
    });
    assert!(!app.background.has_running());

    // 展开第一条 Jev 路由卡片并核验渲染输出
    let route_entry_id = app.transcript.entries[1].id;
    app.transcript.toggle_entry(route_entry_id);
    app.busy = false;
    let done_screen = render_text(&mut app, 110, 28);
    assert!(done_screen.contains("Jev 路由 · 工具 clock_now (128ms)"));
    assert!(done_screen.contains("[工具] clock_now  p=0.93"));
    assert!(done_screen.contains("Jev 审计 · 自动放行 write"));
    assert!(done_screen.contains("△ Jev 审计 · Jev审计降级 · bash"));
}

#[test]
fn interactive_tree_viewer_filters_searches_renders_and_dispatches_jump_and_fork() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let backend = BackendHandle::dummy_for_test(tx);
    let mut app = App::new(Some(backend), "/tmp/repo".into(), None, false, false);
    app.connecting = false;
    app.transcript.session_id = Some("sess-tree-001".into());
    app.transcript.push_user("旧分支消息".into(), Vec::new());

    // 1. 无参 `/tree` 向内置内核请求分支树快照
    app.submit_text("/tree".into());
    match rx.try_recv().expect("should dispatch InspectSessionTree") {
        AcpCommand::InspectSessionTree { session_id } => assert_eq!(session_id, "sess-tree-001"),
        other => panic!("unexpected cmd: {other:?}"),
    }

    // 2. 收到快照后自动打开离屏树视图并高亮当前激活叶 `asst-b2`
    app.handle_acp_event(AcpEvent::SessionTreeSnapshot(make_sample_tree_snapshot()));
    let tv = app.tree_viewer.as_ref().expect("tree viewer should open");
    assert_eq!(tv.filter, TreeFilterMode::Dialogue);
    assert_eq!(tv.selected_node().map(|n| n.id.as_str()), Some("asst-b2"));
    // Dialogue 默认将 ToolResult `tool-a1` 折叠进工具分组，仅展示用户与最终回复
    assert!(
        tv.visible_rows
            .iter()
            .filter(|r| r.tool_group.is_none())
            .all(|r| tv.snapshot.nodes[r.node_idx].id != "tool-a1")
    );
    assert!(
        tv.visible_rows.iter().any(|r| {
            r.tool_group.as_ref().is_some_and(|g| {
                g.node_indices
                    .iter()
                    .any(|&idx| tv.snapshot.nodes[idx].id == "tool-a1")
            })
        }),
        "ToolResult should be folded into an expandable tool group"
    );

    // 宽屏与窄屏渲染均无崩溃且展示分支信息与动作栏
    let wide = render_text(&mut app, 120, 30);
    assert!(wide.contains("会话分支树"), "wide frame:\n{wide}");
    assert!(wide.contains("分支 B：已完成方案二实现"));
    assert!(wide.contains("+2支"));
    let narrow = render_text(&mut app, 64, 22);
    assert!(narrow.contains("会话分支树"), "narrow frame:\n{narrow}");

    // 3. 切至「全部节点」(按键 `3`) 应显示 `tool-a1`；切「仅用户」(按键 `2`) 仅留 root + 2 个 user
    app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
    assert!(
        app.tree_viewer
            .as_ref()
            .unwrap()
            .visible_rows
            .iter()
            .any(|r| r.node_idx == 3)
    );
    app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    assert_eq!(app.tree_viewer.as_ref().unwrap().visible_rows.len(), 3);

    // 【终端搜索】【节点搜索】先按类别限制节点，再跨字段匹配节点标识和摘要
    app.handle_key(KeyCode::Char('/').into());
    app.handle_paste("usr 检错".into());
    assert_eq!(app.tree_viewer.as_ref().unwrap().visible_rows.len(), 1);
    assert!(app.editor.is_empty());
    app.handle_key(KeyCode::Esc.into());

    // 4. 切回对话主干并用 `/` 搜索定位 `asst-a1`，按 `f` 分叉，再按 `Enter` 派发跳转
    app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    for ch in "方案一".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        app.tree_viewer
            .as_ref()
            .unwrap()
            .selected_node()
            .map(|n| n.id.as_str()),
        Some("asst-a1")
    );

    app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
    match rx.try_recv().expect("should dispatch ForkSessionFromNode") {
        AcpCommand::ForkSessionFromNode {
            session_id,
            target_id,
        } => {
            assert_eq!(session_id, "sess-tree-001");
            assert_eq!(target_id.as_deref(), Some("asst-a1"));
        }
        other => panic!("unexpected fork cmd: {other:?}"),
    }

    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    match rx.try_recv().expect("should dispatch NavigateSessionTree") {
        AcpCommand::NavigateSessionTree {
            session_id,
            target_id,
        } => {
            assert_eq!(session_id, "sess-tree-001");
            assert_eq!(target_id, "asst-a1");
        }
        other => panic!("unexpected navigate cmd: {other:?}"),
    }
}

#[test]
fn tree_viewer_ignores_empty_and_invalid_snapshots_during_rendering() {
    let mut app = App::new(None, "/tmp/repo".into(), None, false, false);
    app.connecting = false;
    app.transcript.session_id = Some("sess-tree-empty".into());

    app.handle_acp_event(AcpEvent::SessionTreeSnapshot(SessionTreeSnapshot {
        session_id: "sess-tree-empty".into(),
        session_title: String::new(),
        cwd: "/tmp/repo".into(),
        active_leaf_id: None,
        total_entries: 0,
        branch_count: 0,
        nodes: Vec::new(),
    }));
    let _ = render_text(&mut app, 80, 20);

    let mut state = TreeViewerState::new(make_sample_tree_snapshot());
    state.visible_rows = vec![VisibleTreeRow {
        node_idx: usize::MAX,
        tree_prefix: String::new(),
        visible_children: 0,
        tool_group: None,
        in_tool_group: false,
    }];
    app.tree_viewer = Some(state);
    let _ = render_text(&mut app, 80, 20);
}

#[tokio::test]
async fn builtin_kernel_emits_jev_tui_events_and_navigates_tree_with_branch_replay() {
    let ws = std::env::temp_dir().join(format!(
        "sai-tree-jev-e2e-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&ws);

    let llm = Arc::new(MockLlm {
        steps: Mutex::new(VecDeque::from([
            MockLlm::tool_msg(
                "w1",
                "write",
                json!({ "path": "audit_ok.txt", "content": "ok" }),
            ),
            MockLlm::text_msg("分支一回答"),
            MockLlm::text_msg("分支二回答"),
        ])),
    });

    // 为 Jev 注入：第 1 次路由命中 clock_now，第 2 次审计自动放行 write
    let jev_scripted = Arc::new(ScriptedJev {
        call_idx: Mutex::new(0),
    });

    let mut jev_cfg = JevConfig::default();
    jev_cfg.routing.enabled = true;
    jev_cfg.routing.threshold = 0.7;
    jev_cfg.audit = JevAuditConfig {
        enabled: true,
        minimum_probability: 0.90,
        minimum_confidence: 0.80,
        ..JevAuditConfig::default()
    };

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            models_path: Some(ws.join("models.json")),
            default_mode: Some(ExecutionMode::Default),
            jev: Some(jev_cfg),
            ..BuiltinLaunchConfig::default()
        },
        llm,
        Some(jev_scripted),
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } =
            tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
                .await
                .unwrap()
                .unwrap()
        {
            break session_id;
        }
    };

    // 1. 回合 1：验证内核实时广播 jev_route 与 jev_audit 卡片事件
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "请写入文件并查看时间".into(),
        images: Vec::new(),
    });
    let mut saw_jev_route_done = false;
    let mut saw_jev_audit_allow = false;
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(8), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        match &ev {
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCallUpdate {
                        call_id,
                        status: Some(st),
                        title: Some(t),
                        ..
                    },
                ..
            } => {
                if call_id.starts_with("jev-route-") && st == "completed" && t.contains("clock_now")
                {
                    saw_jev_route_done = true;
                }
                if call_id.starts_with("jev-audit-") && st == "completed" && t.contains("自动放行")
                {
                    saw_jev_audit_allow = true;
                }
            }
            AcpEvent::PromptFinished { prompt_id: 1, .. } => break,
            _ => {}
        }
    }
    assert!(
        saw_jev_route_done,
        "回合前导预选必须向 TUI 广播 jev_route 完成卡片"
    );
    assert!(
        saw_jev_audit_allow,
        "Jev 权限自动放行必须向 TUI 广播 jev_audit 完成卡片"
    );

    // 2. 导出会话树并跳转回首条用户节点，再发送第二轮产生分叉，然后切回分支一并验证时间线回放
    backend.send(AcpCommand::InspectSessionTree {
        session_id: sid.clone(),
    });
    let snap1 = loop {
        if let AcpEvent::SessionTreeSnapshot(s) =
            tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
                .await
                .unwrap()
                .unwrap()
        {
            break s;
        }
    };
    assert!(
        snap1
            .nodes
            .iter()
            .any(|n| n.kind == SessionTreeNodeKind::Assistant && n.has_tool_calls),
        "kernel tree snapshot should mark assistant tool-call nodes"
    );
    let first_user_id = snap1
        .nodes
        .iter()
        .find(|n| n.kind == SessionTreeNodeKind::User)
        .expect("should have first user node")
        .id
        .clone();
    assert_eq!(
        snap1
            .nodes
            .iter()
            .find(|n| n.id == first_user_id)
            .and_then(|n| n.user_text.as_deref()),
        Some("请写入文件并查看时间")
    );
    let branch1_leaf_id = snap1
        .active_leaf_id
        .clone()
        .expect("should have branch 1 leaf");

    // 跳回第一条用户节点
    backend.send(AcpCommand::NavigateSessionTree {
        session_id: sid.clone(),
        target_id: first_user_id.clone(),
    });
    let nav1 = loop {
        if let AcpEvent::SessionTreeNavigated(n) =
            tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
                .await
                .unwrap()
                .unwrap()
        {
            break n;
        }
    };
    assert_eq!(nav1.target_leaf_id.as_deref(), Some(first_user_id.as_str()));

    // 在第一条用户节点下发新消息创建分叉分支二
    backend.send(AcpCommand::Prompt {
        prompt_id: 2,
        session_id: sid.clone(),
        text: "第二分支追问".into(),
        images: Vec::new(),
    });
    loop {
        if matches!(
            tokio::time::timeout(Duration::from_secs(8), ev_rx.recv())
                .await
                .unwrap()
                .unwrap(),
            AcpEvent::PromptFinished { prompt_id: 2, .. }
        ) {
            break;
        }
    }

    // 再次导出树应出现 2 条分支，跳回分支一叶节点后回放正文必须包含「分支一回答」且不含「分支二回答」
    backend.send(AcpCommand::InspectSessionTree {
        session_id: sid.clone(),
    });
    let snap2 = loop {
        if let AcpEvent::SessionTreeSnapshot(s) =
            tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
                .await
                .unwrap()
                .unwrap()
        {
            break s;
        }
    };
    assert!(snap2.branch_count >= 2, "expected >=2 branches: {snap2:?}");

    backend.send(AcpCommand::NavigateSessionTree {
        session_id: sid,
        target_id: branch1_leaf_id,
    });
    let nav2 = loop {
        if let AcpEvent::SessionTreeNavigated(n) =
            tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
                .await
                .unwrap()
                .unwrap()
        {
            break n;
        }
    };

    let mut app = App::new(None, ws.to_string_lossy().into_owned(), None, false, false);
    app.connecting = false;
    app.transcript.session_id = Some(nav2.session_id.clone());
    app.apply_session_tree_navigated(nav2);
    let joined: String = app
        .transcript
        .entries
        .iter()
        .map(|e| e.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("分支一回答"),
        "branch 1 replay missing:\n{joined}"
    );
    assert!(
        !joined.contains("分支二回答"),
        "branch 2 leaked into branch 1:\n{joined}"
    );
    // 历史回放中同样应保留 Jev 预选折叠卡片
    assert!(
        app.transcript.entries.iter().any(|e| matches!(
            &e.kind,
            crate::transcript::EntryKind::Tool { kind, .. } if kind == "jev_route"
        )),
        "expected replayed jev_route card after branch navigation"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

struct ScriptedJev {
    call_idx: Mutex<usize>,
}

impl JevEvaluator for ScriptedJev {
    fn evaluate<'a>(
        &'a self,
        _state: &'a Value,
        questions: Map<String, Value>,
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<SystemOneReply>> {
        let idx = {
            let mut g = self.call_idx.lock().unwrap();
            let cur = *g;
            *g += 1;
            cur
        };
        let reply = if questions.contains_key("permission") {
            let mut answers = Map::new();
            answers.insert(
                "permission".into(),
                json!({
                    "type": "choice",
                    "choice": "allow",
                    "confidence": 0.92,
                    "probabilities": { "allow": 0.96, "deny": 0.02, "abstain": 0.02 }
                }),
            );
            SystemOneReply {
                answers,
                model: Some("mock-jev".into()),
            }
        } else {
            let answers = questions
                .iter()
                .map(|(k, v)| {
                    let name = v["instructions"]["capability"]["name"]
                        .as_str()
                        .unwrap_or("");
                    let p = if idx == 0 && name == "clock_now" {
                        0.93
                    } else {
                        0.05
                    };
                    (k.clone(), json!({ "noul": p }))
                })
                .collect();
            SystemOneReply {
                answers,
                model: Some("mock-jev".into()),
            }
        };
        Box::pin(async move { Ok(reply) })
    }
}
