//! 【Personal Agent】【M3 TUI/CLI/微信适配器单测】验证 CLI 命令闭环、全屏控制中心键盘状态迁移、
//! ratatui 渲染冒烟，以及微信入站文本触发 `/inbox` 与 `/approve` 回写收件箱。

use std::path::PathBuf;

use chrono::Utc;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use sai_core::kernel::personal::{
    BotConfig, BotPermissionMode, BotRuntimeScheduler, BotStore, InboxStore, SecretsBroker,
    execute_channel_action, parse_channel_inbox_command, short_inbox_id,
};

use super::bot_chat::{WechatBotDirective, parse_wechat_bot_directive};
use super::cli::{
    BotCliAction, BotCliArgs, InboxCliAction, InboxCliArgs, ScheduleCliArgs, execute_bot_cli,
    execute_inbox_cli, execute_schedule_cli,
};
use super::input::{PersonalHubOutcome, handle_personal_hub_key};
use super::state::{PersonalHubState, PersonalTab};
use super::view;

#[path = "interaction_tests.rs"]
mod interactions;

fn temp_tui_personal_dir(tag: &str) -> PathBuf {
    let mut bytes = [0u8; 4];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    let dir = std::env::temp_dir().join(format!("sai-tui-personal-{tag}-{}", hex::encode(bytes)));
    std::fs::create_dir_all(&dir).expect("创建测试目录");
    dir
}

fn make_scheduler(dir: &std::path::Path) -> BotRuntimeScheduler {
    BotRuntimeScheduler::new(
        BotStore::new(dir.join("bots")),
        InboxStore::new(dir.join("inbox.json")),
        SecretsBroker::new(dir.join("secrets.json")),
    )
}

#[test]
fn cli_bot_import_secrets_inbox_and_schedule_end_to_end() {
    let dir = temp_tui_personal_dir("cli-e2e");
    let sched = make_scheduler(&dir);

    // 1. 通过 CLI 创建 Bot 并确认默认工作区编辑模式
    let created = execute_bot_cli(
        &sched,
        BotCliArgs {
            action: BotCliAction::Create {
                id: "daily-helper".into(),
                name: Some("Daily Helper".into()),
                desc: "日常巡检助手".into(),
            },
        },
    )
    .unwrap();
    assert!(created.contains("AcceptEdits"));

    // 2. 写入隔离密钥并校验列表绝不回显明文
    let secret_msg = execute_bot_cli(
        &sched,
        BotCliArgs {
            action: BotCliAction::SecretSet {
                scope: "daily-helper".into(),
                key: "GH_TOKEN".into(),
                value: "ghp_supersecretvalue123456".into(),
            },
        },
    )
    .unwrap();
    assert!(!secret_msg.contains("ghp_supersecretvalue"));
    let list_msg = execute_bot_cli(
        &sched,
        BotCliArgs {
            action: BotCliAction::SecretList {
                scope: Some("daily-helper".into()),
            },
        },
    )
    .unwrap();
    assert!(list_msg.contains("GH_TOKEN"));
    assert!(!list_msg.contains("ghp_supersecretvalue"));

    // 3. 投递一条只读巡检建议并用 CLI 采纳
    let item = sched
        .enqueue_look_around_suggestion(
            "daily-helper",
            "Daily Helper",
            "发现过期的依赖锁文件",
            "建议执行依赖检查",
            None,
        )
        .unwrap();
    let short = short_inbox_id(&item.id).to_owned();
    let inbox_out = execute_inbox_cli(
        &sched,
        InboxCliArgs {
            action: Some(InboxCliAction::List {
                bot: None,
                cards: true,
            }),
        },
    )
    .unwrap();
    assert!(inbox_out.contains(&short));

    let accept_out = execute_inbox_cli(
        &sched,
        InboxCliArgs {
            action: Some(InboxCliAction::Accept { id: short }),
        },
    )
    .unwrap();
    assert!(accept_out.contains("已处理"));
    assert!(
        sched
            .inbox
            .list_pending(None, Utc::now())
            .unwrap()
            .is_empty()
    );

    // 4. 查询 Up Next 队列（默认启用 Look around / Memory upkeep）
    let schedule_out = execute_schedule_cli(&sched, ScheduleCliArgs { due_only: false }).unwrap();
    assert!(schedule_out.contains("Daily Helper"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tui_hub_keyboard_state_transitions_and_render_smoke() {
    let dir = temp_tui_personal_dir("hub-ui");
    let sched = make_scheduler(&dir);
    let mut cfg = BotConfig::new_safe("code-bot", "Code Bot", "代码助手").unwrap();
    cfg.look_around.enabled = true;
    sched
        .bots
        .create_bot(cfg, "你负责代码审查", "初始记忆")
        .unwrap();
    sched
        .bots
        .update_memory_with_backup("code-bot", "更新后的记忆", 5)
        .unwrap();
    sched
        .enqueue_look_around_suggestion("code-bot", "Code Bot", "CI 存在警告", "建议修复", None)
        .unwrap();

    let mut hub = PersonalHubState::open_with_scheduler(sched.clone(), PersonalTab::Bots);
    assert_eq!(hub.bots.len(), 1);
    assert_eq!(hub.inbox_items.len(), 1);

    // 1. 按 m 切换权限模式 Ask -> AcceptEdits，按 u 保持记忆不变，按 Enter 发起对话
    assert_eq!(
        handle_personal_hub_key(
            &mut hub,
            KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE)
        ),
        PersonalHubOutcome::KeepOpen
    );
    assert_eq!(
        hub.bots[0].config.permission_mode,
        BotPermissionMode::AcceptEdits
    );
    assert_eq!(
        handle_personal_hub_key(
            &mut hub,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE)
        ),
        PersonalHubOutcome::KeepOpen
    );
    assert_eq!(hub.bots[0].memory.trim(), "更新后的记忆");
    assert_eq!(
        handle_personal_hub_key(&mut hub, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        PersonalHubOutcome::StartChat("code-bot".into())
    );

    // 2. 按 Tab 切到 Needs You 并按 a 采纳建议
    handle_personal_hub_key(&mut hub, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(hub.active_tab, PersonalTab::Inbox);

    // 3. 离屏渲染冒烟（验证三标签渲染均不 panic 且无截断崩溃）
    let backend = TestBackend::new(100, 28);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| {
            view::draw(f, f.area(), &hub, &[]);
        })
        .expect("PersonalHub 渲染成功");

    handle_personal_hub_key(
        &mut hub,
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
    );
    assert!(hub.inbox_items.is_empty());

    // 4. 按 Esc 请求退出面板
    assert_eq!(
        handle_personal_hub_key(&mut hub, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        PersonalHubOutcome::Close
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bot_chat_binding_wechat_directives_and_proactive_needs_you_push() {
    let dir = temp_tui_personal_dir("bot-chat-wx");
    let sched = make_scheduler(&dir);
    let cfg = BotConfig::new_safe("ops-bot", "Ops Bot", "运维值守助手").unwrap();
    sched.bots.create_bot(cfg, "你是运维值守助手", "").unwrap();

    // 1. 解析微信端 /bot <id>、/bot off 与 @<bot_id> <任务>，同时不误拦截普通 @路径
    assert_eq!(
        parse_wechat_bot_directive("/bot ops-bot", &sched.bots),
        Some(WechatBotDirective::SwitchBot("ops-bot".into()))
    );
    assert_eq!(
        parse_wechat_bot_directive("/bot off", &sched.bots),
        Some(WechatBotDirective::ClearBot)
    );
    assert_eq!(
        parse_wechat_bot_directive("@ops-bot 检查今日 CI 告警", &sched.bots),
        Some(WechatBotDirective::DirectChat {
            bot_id: "ops-bot".into(),
            prompt: "检查今日 CI 告警".into(),
        })
    );
    assert_eq!(
        parse_wechat_bot_directive("@src/main.rs 帮我看下这行", &sched.bots),
        None
    );

    // 2. App 绑定 Bot 会向后端下发 __bind_bot__ 且更新 active_bot
    let (acp_tx, mut acp_rx) = tokio::sync::mpsc::unbounded_channel();
    let backend = crate::backend::BackendHandle::dummy_for_test(acp_tx);
    let mut app = crate::app::App::new(
        Some(backend),
        dir.to_string_lossy().into_owned(),
        None,
        false,
        false,
    );
    app.transcript.session_id = Some("sess-bot-1".into());
    app.connecting = false;

    let bound = app
        .bind_active_bot_with_store(Some("ops-bot"), &sched.bots)
        .unwrap();
    assert_eq!(bound, Some(("ops-bot".into(), "Ops Bot".into())));
    assert_eq!(app.active_bot, Some(("ops-bot".into(), "Ops Bot".into())));
    match acp_rx.try_recv().unwrap() {
        crate::acp::AcpCommand::SetConfigOption {
            session_id,
            config_id,
            value,
        } => {
            assert_eq!(session_id, "sess-bot-1");
            assert_eq!(config_id, "__bind_bot__");
            assert_eq!(value, "ops-bot");
        }
        other => panic!("预期 SetConfigOption(__bind_bot__)，收到 {other:?}"),
    }

    // 3. 当新 Needs You 条目进入收件箱且微信桥接开启时，自动向微信推送审批/建议卡片
    let (wx_tx, mut wx_rx) = tokio::sync::mpsc::unbounded_channel();
    app.wechat.enabled = true;
    app.wechat.bridge = Some(crate::wechat::WechatBridgeHandle::dummy_for_test(wx_tx));
    let item = sched
        .enqueue_look_around_suggestion(
            "ops-bot",
            "Ops Bot",
            "发现失败工作流",
            "build-win 失败",
            None,
        )
        .unwrap();
    app.handle_personal_runtime_event_with_store(
        sai_core::kernel::personal::PersonalRuntimeEvent::InboxPendingUpdated {
            pending_count: 1,
            latest_pending_id: Some(item.id.clone()),
        },
        &sched.inbox,
    );
    assert_eq!(app.personal_live.pending_inbox_count, 1);
    match wx_rx.try_recv().unwrap() {
        crate::wechat::ipc::ClientToBroker::SendOutbound { kind, text } => {
            assert_eq!(kind, crate::wechat::OutboundKind::PermissionCard);
            assert!(text.contains("发现失败工作流"));
            assert!(text.contains("/accept"));
        }
        other => panic!("预期微信出站 SendOutbound，收到 {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wechat_inbound_channel_commands_resolve_inbox() {
    let dir = temp_tui_personal_dir("wx-channel");
    let sched = make_scheduler(&dir);
    let item = sched
        .enqueue_look_around_suggestion(
            "ops-bot",
            "Ops Bot",
            "磁盘占用高于 85%",
            "建议清理缓存",
            None,
        )
        .unwrap();
    let short = short_inbox_id(&item.id).to_owned();

    let list_action = parse_channel_inbox_command("/inbox").expect("识别 /inbox");
    let list_reply = execute_channel_action(&sched, list_action, "wechat").unwrap();
    assert!(list_reply.contains(&short));

    let dismiss_action =
        parse_channel_inbox_command(&format!("/dismiss {short}")).expect("识别 /dismiss");
    let dismiss_reply = execute_channel_action(&sched, dismiss_action, "wechat").unwrap();
    assert!(dismiss_reply.contains("已处理"));
    assert!(
        sched
            .inbox
            .list_pending(None, Utc::now())
            .unwrap()
            .is_empty()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_bot_lifecycle_subcommands_and_tui_sessions_rpc_work() {
    use crate::cli_args::{Cli, RootCommand};
    use crate::worker::{WorkerControlCall, WorkerRpcRequest, WorkerRpcResponse};
    use clap::Parser;

    // 1. 验证 sai bot start / stop / status / chat 及 --bot --local 参数解析
    let c_start = Cli::try_parse_from(["sai", "bot", "start", "chief"]).unwrap();
    assert!(matches!(
        c_start.command,
        Some(RootCommand::Bot(BotCliArgs { action: BotCliAction::Start { ref id } })) if id == "chief"
    ));
    let c_stop = Cli::try_parse_from(["sai", "bot", "stop", "chief"]).unwrap();
    assert!(matches!(
        c_stop.command,
        Some(RootCommand::Bot(BotCliArgs { action: BotCliAction::Stop { ref id } })) if id == "chief"
    ));
    let c_status = Cli::try_parse_from(["sai", "bot", "status"]).unwrap();
    assert!(matches!(
        c_status.command,
        Some(RootCommand::Bot(BotCliArgs {
            action: BotCliAction::Status
        }))
    ));
    let c_local = Cli::try_parse_from(["sai", "--bot", "chief", "--local"]).unwrap();
    assert_eq!(c_local.bot.as_deref(), Some("chief"));
    assert!(c_local.local);

    // 2. 验证 TUI 本地 WorkerRpcRequest::Sessions 返回活跃会话摘要
    let mut app = crate::app::App::new(None, "/tmp/repo".into(), None, false, false);
    app.transcript.session_id = Some("tui-fg-1".into());
    app.transcript.title = Some("主会话".into());
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    app.handle_worker_control_call(WorkerControlCall {
        request: WorkerRpcRequest::Sessions,
        reply: tx,
    });
    match rx.try_recv().unwrap() {
        WorkerRpcResponse::Sessions { sessions, .. } => {
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].session_id, "tui-fg-1");
            assert_eq!(sessions[0].source, "tui");
            assert!(!sessions[0].is_worker);
        }
        other => panic!("期望 Sessions 响应，实际: {other:?}"),
    }
}

#[test]
fn sidebar_renders_dedicated_bots_section_with_hover_and_hit_rows() {
    use crate::personal::daemon_attach::CachedBotEntry;
    use crate::ui::HoverTarget;

    let mut app = crate::app::App::new(None, "/tmp/demo-bots".into(), None, true, true);
    app.transcript.session_id = Some("sess-regular".into());
    app.transcript.push_user("hello".into(), Vec::new());
    app.personal_live.cached_bots = vec![
        CachedBotEntry {
            bot_id: "sai-bot-01".into(),
            name: "值守小助手".into(),
            online: true,
            active_workers: 2,
        },
        CachedBotEntry {
            bot_id: "nightly-bot".into(),
            name: "Nightly Bot".into(),
            online: false,
            active_workers: 0,
        },
    ];

    let backend = TestBackend::new(140, 36);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).expect("侧边栏渲染成功");

    assert_eq!(
        app.last_hits.sidebar.bot_rows.len(),
        2,
        "右侧边栏独立 Bots 分区应登记 2 条可点击行"
    );
    assert_eq!(app.last_hits.sidebar.bot_rows[0].1, "sai-bot-01");
    assert_eq!(app.last_hits.sidebar.bot_rows[1].1, "nightly-bot");

    // 1. 验证鼠标悬停第一条 Bot 行精准命中 HoverTarget::SidebarBot
    let (bot_y, bot_id) = app.last_hits.sidebar.bot_rows[0].clone();
    let side_x = app.last_hits.sidebar.area.x + 4;
    let moved = crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column: side_x,
        row: bot_y,
        modifiers: KeyModifiers::NONE,
    };
    let _ = app.handle_mouse(moved);
    assert_eq!(app.hover, HoverTarget::SidebarBot(bot_id));

    // 2. 验证普通会话列表不重复列出 bot_<id> 会话
    app.transcript.session_id = Some("bot_sai-bot-01".into());
    app.active_bot = Some(("sai-bot-01".into(), "值守小助手".into()));
    let sessions = app.build_sidebar_sessions();
    assert!(
        !sessions.iter().any(|s| s.session_id == "bot_sai-bot-01"),
        "常驻 Bot 应在独立 Bots 分区展示，不得混入普通 Sessions 列表"
    );
}

#[tokio::test]
async fn tui_daemon_bot_attach_clears_connecting_and_loads_session_without_race() {
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

    use sai_server::ipc::attach::AttachClient;
    use sai_server::protocol::dto::TunnelMode;
    use sai_server::{SaiServerConfig, SaiServerHandle};

    use crate::personal::daemon_attach::DaemonAttachEvent;

    let dir = temp_tui_personal_dir("daemon-attach-no-race");
    let sched = make_scheduler(&dir);
    let mut cfg = BotConfig::new_safe("chief", "Chief Bot", "端到端联调").unwrap();
    cfg.auto_start = false;
    cfg.look_around.enabled = false;
    cfg.memory_upkeep.enabled = false;
    sched.bots.create_bot(cfg, "简洁回复", "").unwrap();

    let lock_path = dir.join("server.lock");
    let server = SaiServerHandle::start(SaiServerConfig {
        host_kind: "test-daemon".into(),
        bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: 0,
        enable_lan_relocate: false,
        write_lock_file: true,
        lock_path: Some(lock_path.clone()),
        device_store_path: Some(dir.join("devices.json")),
        personal_root: Some(dir.clone()),
        personal_tick_interval: Some(Duration::from_secs(60)),
        default_cwd: dir.clone(),
        initial_tunnel_mode: TunnelMode::LocalOnly,
        ..SaiServerConfig::default()
    })
    .await
    .expect("启动测试守护进程");

    let client = AttachClient::discover(Some(&lock_path))
        .await
        .expect("发现测试守护进程");
    let mut second = BotConfig::new_safe("other", "Other", "后台会话").unwrap();
    second.auto_start = false;
    sched.bots.create_bot(second, "", "").unwrap();
    client.start_bot("other").await.unwrap();
    let sid = client.start_bot("chief").await.expect("上线 chief");
    assert_eq!(sid, "bot_chief");

    // 1. 构造 TUI App 并模拟 enter_daemon_bot_session 建立的前台槽位 + BotClientReady 回调
    let (worker_ev_tx, mut worker_ev_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut app = crate::app::App::new(None, dir.to_string_lossy().into_owned(), None, true, false);
    app.workers.event_tx = Some(worker_ev_tx);
    let backend_id = app.workers.alloc_backend_id_for_slot(
        sid.clone(),
        "daemon".into(),
        format!("daemon:{sid}"),
    );
    app.clear_foreground_for_new_load(Some(sid.clone()), dir.to_string_lossy().into_owned());
    app.active_backend_id = backend_id;
    app.active_bot = Some(("chief".into(), "Chief Bot".into()));
    app.transcript.session_id = Some(sid.clone());
    assert!(app.connecting, "附着前应处于 connecting 态");

    app.handle_daemon_attach_event(DaemonAttachEvent::BotClientReady {
        backend_id,
        slot_key: sid.clone(),
        bot_id: "chief".into(),
        bot_name: "Chief Bot".into(),
        client: client.clone(),
    });

    // 2. 消费 worker_event_rx，验证 Initialized -> LoadSession -> Snapshot -> SessionReady 完整闭环
    let mut loaded = false;
    for _ in 0..32 {
        match tokio::time::timeout(Duration::from_secs(3), worker_ev_rx.recv()).await {
            Ok(Some((bid, ev))) => {
                app.handle_worker_acp_event(bid, ev);
                if !app.connecting {
                    loaded = true;
                    break;
                }
            }
            _ => break,
        }
    }
    assert!(
        loaded && !app.connecting,
        "附着常驻 Bot 后必须收到 SessionReady 并退出连接中状态"
    );
    assert_eq!(app.transcript.session_id.as_deref(), Some("bot_chief"));
    assert!(app.pending_resume.is_none());

    // 3. 【终端】【停止常驻会话】通过真实按键选择停止 chief，核对守护进程回执与其他 Bot 状态
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    app.personal_live.daemon_tx = Some(tx);
    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(
        app.picker.as_ref().unwrap().selected_item().unwrap().id,
        "stop:chief"
    );
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!app.should_quit);
    let stopped = tokio::time::timeout(Duration::from_secs(6), rx.recv())
        .await
        .unwrap()
        .unwrap();
    app.handle_daemon_attach_event(stopped);
    assert!(app.should_quit);
    let states = client.list_bot_runtimes().await.unwrap();
    assert!(
        states
            .iter()
            .any(|bot| bot.bot_id == "chief" && !bot.online)
    );
    assert!(states.iter().any(|bot| bot.bot_id == "other" && bot.online));

    app.workers.shutdown_all().await;
    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// 【终端】【控制中心退出】无参数，验证确认框覆盖 Bot 页面，取消时保留原页面，无返回值。
#[test]
fn bot_hub_ctrl_c_shows_quit_picker_without_losing_the_hub() {
    let dir = temp_tui_personal_dir("hub-exit");
    let mut app = crate::app::App::new(None, dir.to_string_lossy().into_owned(), None, true, true);
    app.personal_hub = Some(PersonalHubState::open_with_scheduler(
        make_scheduler(&dir),
        PersonalTab::Bots,
    ));
    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.last_hits.overlay.picker.items.len(), 2);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.personal_hub.is_some() && app.picker.is_none() && !app.should_quit);
    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.should_quit);
    let _ = std::fs::remove_dir_all(dir);
}

/// 【个人助手】【审批去重】无参数，当前聊天不重复提示，其他 Bot 的申请仍提醒并更新总数。
#[test]
fn current_chat_review_does_not_duplicate_inbox_toast() {
    use sai_core::kernel::personal::{AutomationKind, BotPreflightOutcome, PersonalRuntimeEvent};
    use sai_core::kernel::tools::bash::BashTool;

    let dir = temp_tui_personal_dir("review-toast");
    let sched = make_scheduler(&dir);
    let mut app =
        crate::app::App::new(None, dir.to_string_lossy().into_owned(), None, false, false);
    app.transcript.session_id = Some("bot_alpha".into());
    for (id, pending_count) in [("alpha", 1), ("beta", 2)] {
        let mut cfg = BotConfig::new_safe(id, id, "").unwrap();
        cfg.workspaces.push(dir.clone());
        let profile = sched.bots.create_bot(cfg, "", "").unwrap();
        let mut guard = sched.build_guard_for_run(&profile, AutomationKind::Routine, None, false);
        guard.task_key = "toast".into();
        let BotPreflightOutcome::QueuedToInbox { item_id, .. } = guard.preflight_tool(
            &format!("bot_{id}"),
            &BashTool,
            &serde_json::json!({"command":"printf example > example.txt"}),
        ) else {
            panic!("应当产生审批单");
        };
        app.toast = None;
        app.handle_personal_runtime_event_with_store(
            PersonalRuntimeEvent::InboxPendingUpdated {
                pending_count,
                latest_pending_id: Some(item_id),
            },
            &sched.inbox,
        );
        assert_eq!(app.personal_live.pending_inbox_count, pending_count);
        assert_eq!(app.toast.is_some(), id == "beta");
    }
    let _ = std::fs::remove_dir_all(dir);
}
