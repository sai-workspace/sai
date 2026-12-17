//! sai：内置多协议 Agent 内核与 ACP v1 异构编排的高颜值轻量终端前端。
//! 默认直连进程内内置内核（通过 `/connect` 接入模型供应商），亦可随时通过 `--acp` 或 `/acp` 切换外部 ACP v1 后端。

pub use sai_core::acp::backend;
pub use sai_core::{
    acp, background, completion, kernel, paths, prefs, session_discovery, subagent, transcript,
    worker,
};

mod app;
mod attach;
mod attach_bot;
mod cli_args;
mod clipboard;
#[cfg(all(unix, not(target_os = "macos")))]
mod clipboard_unix;
mod config_cli;
mod diff;
mod editor;
mod i18n;
mod input;
mod keyboard;
mod linebreak;
mod markdown;
mod paste;
mod personal;
mod rich_media;
mod sanitize;
mod term_guard;
mod term_image;
mod term_input;
mod theme;
mod todo;
mod ui;
mod usage;
mod wechat;

use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use crossterm::cursor;
use crossterm::event::{
    DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event, KeyEventKind, poll, read,
};
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, enable_raw_mode,
};
use crossterm::{execute, queue};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::mpsc;

use crate::acp::AcpEvent;
use crate::app::backend_prefs::{BackendPrefs, backend_key};
use crate::app::completion_async::CompletionIndexEvent;
use crate::app::git_changes::GitChangesEvent;
use crate::app::{App, ConnectEvent, UserPrefs};
use crate::backend::BackendHandle;
use crate::cli_args::{Cli, RootCommand};
use crate::kernel::BuiltinLaunchConfig;
use crate::personal::{run_bot_cli, run_inbox_cli, run_schedule_cli};
use crate::term_input::{NONBLOCK_POLL_TIMEOUT, TerminalInputReader};
use crate::ui::rows::ToolLabelStyle;
use crate::wechat::WechatEvent;
use crate::worker::{WorkerControlCall, server::WorkerControlServer};

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    // 1. 若指定了子命令（serve / wechat / worker）或 --attach，执行对应模式后直接退出，不进入 TUI 备用屏
    if let Some(cmd) = cli.command {
        return match cmd {
            RootCommand::Config(command) => config_cli::run(command),
            RootCommand::Serve(serve_args) => {
                let launch = BuiltinLaunchConfig {
                    provider: cli.provider.clone(),
                    model: cli.model.clone(),
                    instruction_file: cli.instruction_file.clone(),
                    default_bot_id: cli.bot.clone(),
                    ..BuiltinLaunchConfig::default()
                };
                let daemon_cwd = serve_args.cwd.clone().unwrap_or_else(|| {
                    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                });
                let wx_enabled = !cli.no_wechat;
                let wx_launch = launch.clone();
                sai_server::cli::run_serve_with_hook(serve_args, launch, move |handle| {
                    personal::wechat_settings::install(handle, daemon_cwd, wx_launch, wx_enabled)
                })
                .await
            }
            RootCommand::Wechat(wx_args) => wechat::cli::run_cli(wx_args).await,
            RootCommand::Worker(worker_args) => worker::cli::run_cli(worker_args).await,
            RootCommand::Bot(bot_args) => run_bot_cli(bot_args).await,
            RootCommand::Inbox(inbox_args) => run_inbox_cli(inbox_args).await,
            RootCommand::Schedule(sched_args) => run_schedule_cli(sched_args).await,
        };
    }
    if cli.attach {
        return attach::run_attach(
            cli.resume.clone(),
            cli.cwd.clone(),
            cli.acp.clone().or(cli.cmd.clone()),
        )
        .await;
    }
    let prefs = UserPrefs::load();

    let requested_theme = cli.theme.as_deref().unwrap_or(&prefs.theme);
    let paint_bg = if cli.transparent {
        false
    } else {
        prefs.paint_bg
    };
    theme::init_by_id(requested_theme, paint_bg);

    let cwd = cli
        .cwd
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
        .to_string_lossy()
        .into_owned();

    // 2. 启动本实例 Worker 本地控制端口，并将其环境变量注入宿主 ACP 后端子进程
    let (worker_call_tx, mut worker_call_rx) = mpsc::unbounded_channel::<WorkerControlCall>();
    let (worker_event_tx, mut worker_event_rx) = mpsc::unbounded_channel::<(u64, AcpEvent)>();
    let mut worker_ctl = if cli.demo {
        None
    } else {
        WorkerControlServer::start(worker_call_tx.clone())
            .await
            .ok()
    };
    let primary_env = worker_ctl
        .as_ref()
        .map(|srv| srv.env_vars(None, 0))
        .unwrap_or_default();

    let (primary_ev_tx, mut event_rx) = mpsc::unbounded_channel::<(u64, AcpEvent)>();
    let (connect_tx, mut connect_rx) = mpsc::unbounded_channel::<ConnectEvent>();
    let acp_config = kernel::config_store::load_acp_config(None);
    let requested_spec = if cli.builtin {
        Some("builtin")
    } else {
        cli.acp.as_deref().or(cli.cmd.as_deref())
    };
    let resolved = worker::resolve_acp_spec_with_config(
        requested_spec,
        acp_config.effective_default_backend(),
        &acp_config,
    );
    let backend_id = backend_key(
        requested_spec
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(acp_config.effective_default_backend()),
        &resolved,
    );
    let mut selected = BackendPrefs::load(&backend_id, &prefs);
    let cli_mode = if cli.yolo {
        Some(kernel::agent::hooks::ExecutionMode::Yolo)
    } else if cli.plan {
        Some(kernel::agent::hooks::ExecutionMode::Plan)
    } else if let Some(raw_mode) = cli.mode.as_deref() {
        let parsed = kernel::agent::hooks::ExecutionMode::parse(raw_mode).ok_or_else(|| {
            anyhow::anyhow!(
                "无效的 --mode 参数「{raw_mode}」（可选: default / accept-edits / yolo / plan）"
            )
        })?;
        Some(parsed)
    } else {
        None
    };
    if let Some(mode) = cli_mode {
        selected.execution_mode = Some(mode.as_str().to_string());
    }
    // 【后端偏好】【隔离启动参数】外部 ACP 的模式不得传入内置内核或 Worker
    let builtin_mode = if resolved.is_builtin {
        selected
            .execution_mode
            .as_deref()
            .and_then(kernel::agent::hooks::ExecutionMode::parse)
    } else {
        BackendPrefs::load("builtin", &prefs)
            .execution_mode
            .as_deref()
            .and_then(kernel::agent::hooks::ExecutionMode::parse)
    };
    let fallback_instruction_file = prefs
        .instruction_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let tui_worker_bridge: Option<std::sync::Arc<dyn sai_core::WorkerHostBridge>> = (!cli.demo)
        .then(|| {
            std::sync::Arc::new(crate::app::worker_bridge::TuiWorkerBridge {
                tx: worker_call_tx.clone(),
            }) as std::sync::Arc<dyn sai_core::WorkerHostBridge>
        });
    let builtin_launch = BuiltinLaunchConfig {
        provider: cli.provider.clone(),
        model: cli.model.clone(),
        default_mode: builtin_mode,
        instruction_file: cli.instruction_file.clone(),
        fallback_instruction_file,
        worker_bridge: tui_worker_bridge,
        default_bot_id: cli.bot.clone(),
        ..BuiltinLaunchConfig::default()
    };
    let local_agy = !cli.demo
        && !resolved.is_builtin
        && resolved.args.first().is_some_and(|arg| arg == "acp")
        && std::path::Path::new(&resolved.program)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.eq_ignore_ascii_case("agy") || name.eq_ignore_ascii_case("agy.exe")
            });
    let client = if cli.demo {
        None
    } else {
        let (raw_ev_tx, mut raw_ev_rx) = mpsc::unbounded_channel::<AcpEvent>();
        let agg_tx = primary_ev_tx.clone();
        tokio::spawn(async move {
            while let Some(ev) = raw_ev_rx.recv().await {
                if agg_tx.send((1, ev)).is_err() {
                    break;
                }
            }
        });
        if resolved.is_builtin {
            Some(BackendHandle::spawn_builtin(
                cwd.clone(),
                primary_env.clone(),
                builtin_launch.clone(),
                raw_ev_tx,
            )?)
        } else {
            let spawn_env = acp::merge_acp_env(primary_env.clone(), &resolved.env);
            Some(BackendHandle::spawn_external_with_env(
                resolved.program.clone(),
                resolved.args.clone(),
                cwd.clone(),
                spawn_env,
                raw_ev_tx,
            )?)
        }
    };

    let show_sidebar = if cli.no_sidebar {
        false
    } else {
        prefs.show_sidebar
    };
    let mut app = App::new(client, cwd, cli.resume, show_sidebar, cli.demo);
    app.editor.set_history(prefs.input_history.clone());
    app.show_message_overview = prefs.show_message_overview;
    app.display_width = prefs.display_width;
    app.configure_connect_channel(connect_tx);
    if !cli.demo {
        app.configure_primary_host(
            primary_ev_tx,
            primary_env,
            1,
            resolved.raw_cmd.clone(),
            resolved.is_builtin,
            builtin_launch.clone(),
        );
    }
    app.workers.builtin_launch = builtin_launch;
    if let Some(srv) = &worker_ctl {
        app.workers.configure(
            resolved.raw_cmd,
            srv.addr.clone(),
            srv.token.clone(),
            worker_event_tx,
        );
    } else {
        app.workers.event_tx = Some(worker_event_tx);
    }
    app.queued_mode = prefs.queued_mode;
    app.lang_override = cli
        .lang
        .as_deref()
        .and_then(ToolLabelStyle::parse)
        .is_some();
    app.bg_override = cli.transparent;
    app.tool_labels = cli
        .lang
        .as_deref()
        .and_then(ToolLabelStyle::parse)
        .unwrap_or(prefs.tool_labels);
    app.apply_display_prefs(prefs.thought_compact, prefs.todos_compact);
    app.bind_backend_prefs(backend_id, selected);
    app.instruction_file = prefs.instruction_file.clone();
    app.completion_cache
        .set_include_agy_builtin_skills(local_agy);
    if local_agy && let Some(root) = paths::agy_brain_dir() {
        app.subagents.enable_local(root);
    }

    // 1.5 挂载非阻塞工作区文件补全索引与 Git 改动探测通道并后台预热
    let (completion_tx, mut completion_rx) = mpsc::unbounded_channel::<CompletionIndexEvent>();
    app.attach_completion_tx(completion_tx);
    let (git_changes_tx, mut git_changes_rx) = mpsc::unbounded_channel::<GitChangesEvent>();
    app.attach_git_changes_tx(git_changes_tx);

    // 2. 按配置异步启动微信接入守护（不阻塞终端初始化与首帧渲染）
    let (wechat_tx, mut wechat_rx) = mpsc::unbounded_channel::<WechatEvent>();
    let wechat_enabled = if cli.wechat {
        true
    } else if cli.no_wechat {
        false
    } else {
        prefs.wechat_enabled
    };
    app.init_wechat(wechat_tx, !cli.demo && wechat_enabled, prefs.wechat_enabled);
    let (daemon_tx, mut daemon_rx) =
        mpsc::unbounded_channel::<personal::daemon_attach::DaemonAttachEvent>();
    app.attach_daemon_tx(daemon_tx.clone());
    if let Some(host_bridge) =
        personal::host_mirror::spawn_tui_host_mirror(!cli.demo, daemon_tx.clone())
    {
        app.attach_host_bridge(host_bridge);
    }
    personal::daemon_attach::spawn_bots_sidebar_watcher(!cli.demo, daemon_tx);
    if let Some(bot_id) = cli.bot.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if cli.local || cli.demo {
            app.set_initial_bot(Some(bot_id.to_owned()));
        } else {
            app.enter_daemon_bot_session(bot_id);
        }
    }
    let (mut personal_runner, mut personal_rx) =
        personal::live_sync::spawn_tui_personal_watcher(!cli.demo);

    // 终端初始化与 panic 还原保护
    let orig_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = term_guard::restore_terminal();
        orig_hook(info);
    }));

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    // 独占备用屏期间隔离进程级 stderr，防止底层依赖 eprintln! 直接污染输入框与画面
    let _stderr_guard = term_guard::silence_stderr_guard();
    // 在开启鼠标/键盘增强协议与后台输入线程前完成一次有界终端图形能力探测（兼容 Herdr 等封装终端的 Kitty Graphics），
    // 并保留探测窗口内用户提前输入的普通事件交给主循环回放。
    let initial_events = term_image::probe::initialize_terminal_graphics();
    execute!(stdout, EnableBracketedPaste, EnableMouseCapture)?;
    keyboard::enable(&mut stdout);
    // 使用 64KB 缓冲包裹 stdout，配合 DEC Mode 2026 同步更新，保证整帧原子提交不撕裂
    let backend = CrosstermBackend::new(BufWriter::with_capacity(64 * 1024, stdout));
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let result = run_loop(
        &mut terminal,
        &mut app,
        &mut event_rx,
        &mut connect_rx,
        &mut wechat_rx,
        &mut worker_call_rx,
        &mut worker_event_rx,
        &mut completion_rx,
        &mut git_changes_rx,
        &mut personal_rx,
        &mut daemon_rx,
        initial_events,
    )
    .await;

    if let Some(runner) = personal_runner.take() {
        runner.stop().await;
    }

    if let Some(srv) = &mut worker_ctl {
        srv.shutdown();
    }
    app.workers.shutdown_all().await;
    app.shutdown_host_bridge();
    app.shutdown_wechat();
    if let Some(client) = &app.client {
        client.shutdown().await;
    }
    let _ = term_guard::restore_terminal();
    result
}

/// 使用 DEC Mode 2026 同步输出 + 帧内隐藏光标完成原子重绘，避免终端硬件光标在正文与输入框之间跳动。
///
/// 参数:
/// - `terminal`: 带缓冲的终端实例
/// - `app`: 应用状态机
///
/// 返回:
/// - 绘制或终端写入失败时返回错误
fn draw_frame(
    terminal: &mut Terminal<CrosstermBackend<BufWriter<io::Stdout>>>,
    app: &mut App,
    image_presenter: &mut term_image::TerminalImagePresenter,
) -> Result<()> {
    // 1. 挂起终端同步刷新并先隐藏硬件光标，防止写入正文差异时暴露光标移动轨迹
    queue!(
        terminal.backend_mut(),
        BeginSynchronizedUpdate,
        cursor::Hide
    )?;
    // 2. 执行 ratatui 整帧差异渲染（内部在末尾将光标定位到输入框并恢复显示）
    let draw_res = terminal.draw(|f| app.render(f)).map(|_| ());
    // 2.5 物理擦拭正文右侧 1~2 列空白槽，防止字体宽窄偏差导致残影滞留
    let scrub_res = if draw_res.is_ok()
        && let Some(gutter) = app.last_hits.right_gutter_scrub
    {
        sanitize::scrub_gutter_spaces(
            terminal.backend_mut(),
            gutter,
            theme::palette().background,
            app.last_hits.cursor_pos,
        )
    } else {
        Ok(())
    };
    // 3. 在同一同步帧内叠绘原生高清终端图片（Kitty / iTerm2 / Sixel），并在需要时恢复硬件光标
    let img_res = if draw_res.is_ok() && scrub_res.is_ok() {
        image_presenter
            .present(
                terminal.backend_mut(),
                &app.last_hits.image_placements,
                app.last_hits.cursor_pos,
            )
            .map_err(anyhow::Error::from)
    } else {
        Ok(())
    };
    // 4. 无论绘制是否出错，都必须关闭同步更新并冲刷缓冲，防止终端画面挂起
    let end_res = execute!(terminal.backend_mut(), EndSynchronizedUpdate);
    draw_res?;
    scrub_res?;
    img_res?;
    end_res?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<BufWriter<io::Stdout>>>,
    app: &mut App,
    event_rx: &mut mpsc::UnboundedReceiver<(u64, AcpEvent)>,
    connect_rx: &mut mpsc::UnboundedReceiver<ConnectEvent>,
    wechat_rx: &mut mpsc::UnboundedReceiver<WechatEvent>,
    worker_call_rx: &mut mpsc::UnboundedReceiver<WorkerControlCall>,
    worker_event_rx: &mut mpsc::UnboundedReceiver<(u64, AcpEvent)>,
    completion_rx: &mut mpsc::UnboundedReceiver<CompletionIndexEvent>,
    git_changes_rx: &mut mpsc::UnboundedReceiver<GitChangesEvent>,
    personal_rx: &mut mpsc::UnboundedReceiver<sai_core::kernel::personal::PersonalRuntimeEvent>,
    daemon_rx: &mut mpsc::UnboundedReceiver<personal::daemon_attach::DaemonAttachEvent>,
    initial_events: Vec<Event>,
) -> Result<()> {
    let mut term_input = TerminalInputReader::spawn();
    let mut image_presenter = term_image::TerminalImagePresenter::new();
    rich_media::svg::prewarm_fontdb_background();
    let mut last_anim_draw = std::time::Instant::now();
    let mut last_bg_draw = std::time::Instant::now();
    let mut dirty = true;

    // 回放启动图形探测期间用户提前输入的普通事件
    for (i, ev) in initial_events.iter().enumerate() {
        let has_more = initial_events[i + 1..]
            .iter()
            .any(|e| matches!(e, Event::Key(k) if k.kind != KeyEventKind::Release));
        match ev {
            Event::Key(key) => app.handle_key_queued(*key, has_more),
            Event::Paste(text) => app.handle_paste(text.clone()),
            Event::Mouse(mouse) => {
                let _ = app.handle_mouse(*mouse);
            }
            _ => {}
        }
    }

    loop {
        if app.external_editor_pending {
            app.external_editor_pending = false;
            let initial = app.prepare_external_editor_buffer();
            term_input.pause();
            let _ = image_presenter.clear_all(terminal.backend_mut());
            let _ = terminal.backend_mut().flush();
            let _ = term_guard::restore_terminal();
            let edited = editor::edit_in_external_editor(&initial).map_err(|e| e.to_string());
            term_guard::resume_terminal(app.mouse_capture)?;
            terminal.clear()?;
            // 丢弃退出编辑器时残留在终端缓冲区的按键事件，防止误触发发送
            while poll(NONBLOCK_POLL_TIMEOUT).unwrap_or(false) {
                let _ = read();
            }
            term_input.resume();
            app.apply_external_editor_result(edited);
            dirty = true;
        }

        if let Some(enable) = app.mouse_toggle_pending.take() {
            if enable {
                let _ = execute!(io::stdout(), EnableMouseCapture);
            } else {
                let _ = execute!(io::stdout(), DisableMouseCapture);
            }
            dirty = true;
        }

        // 先非阻塞清空全部已到的 ACP、接入向导、微信与 Worker 控制事件
        while let Ok((epoch, ev)) = event_rx.try_recv() {
            app.handle_primary_acp_event(epoch, ev);
            dirty = true;
        }
        while let Ok(ev) = connect_rx.try_recv() {
            app.handle_connect_event(ev);
            dirty = true;
        }
        while let Ok(ev) = wechat_rx.try_recv() {
            app.handle_wechat_event(ev);
            dirty = true;
        }
        while let Ok(call) = worker_call_rx.try_recv() {
            app.handle_worker_control_call(call);
            dirty = true;
        }
        while let Ok((bid, ev)) = worker_event_rx.try_recv() {
            app.handle_worker_acp_event(bid, ev);
            dirty = true;
        }
        while let Ok(ev) = completion_rx.try_recv() {
            if app.handle_completion_index_event(ev) {
                dirty = true;
            }
        }
        while let Ok(ev) = git_changes_rx.try_recv() {
            if app.handle_git_changes_event(ev) {
                dirty = true;
            }
        }
        while let Ok(ev) = personal_rx.try_recv() {
            app.handle_personal_runtime_event(ev);
            dirty = true;
        }
        while let Ok(ev) = daemon_rx.try_recv() {
            app.handle_daemon_attach_event(ev);
            dirty = true;
        }

        if app.tick_timers() {
            dirty = true;
        }

        // 仅在有状态变化、动画帧间隔到达（>= 32ms）或后台任务节拍到期时重绘，消除生成期高频鼠标移动引发的无节流重绘风暴
        let animating = app.is_generating()
            || app.connecting
            || app.is_connect_fetching()
            || app.is_usage_loading()
            || app.has_active_question();
        let anim_due = animating && last_anim_draw.elapsed() >= Duration::from_millis(32);
        let bg_tick_due =
            app.has_background_tasks() && last_bg_draw.elapsed() >= Duration::from_millis(250);
        let goal_tick_due = app.current_goal.as_ref().is_some_and(|g| {
            g.goal.status == acp::ThreadGoalStatus::Active
                && !animating
                && last_bg_draw.elapsed() >= Duration::from_secs(1)
        });
        if dirty || anim_due || bg_tick_due || goal_tick_due {
            draw_frame(terminal, app, &mut image_presenter)?;
            dirty = false;
            let now = std::time::Instant::now();
            if anim_due || animating {
                last_anim_draw = now;
            }
            if bg_tick_due || goal_tick_due {
                last_bg_draw = now;
            }
        }

        if app.should_quit {
            let _ = image_presenter.clear_all(terminal.backend_mut());
            let _ = terminal.backend_mut().flush();
            break;
        }

        // 事件驱动等待：同时监听终端输入、ACP 异步流与精确计算的定时唤醒（彻底空闲时 0 唤醒）
        let mut wait_delay = app.next_timer_delay();
        if animating {
            let rem = Duration::from_millis(32).saturating_sub(last_anim_draw.elapsed());
            wait_delay = Some(wait_delay.map_or(rem, |cur| cur.min(rem)));
        } else if app.has_background_tasks() {
            let rem = Duration::from_millis(250).saturating_sub(last_bg_draw.elapsed());
            wait_delay = Some(wait_delay.map_or(rem, |cur| cur.min(rem)));
        }

        tokio::select! {
            maybe_term = term_input.rx.recv() => {
                let Some(first_ev) = maybe_term else {
                    break;
                };
                let mut batch = Vec::with_capacity(16);
                batch.push(first_ev);
                while batch.len() < 512 {
                    match term_input.rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
                }
                for i in 0..batch.len() {
                    let has_more_in_batch = batch[i + 1..].iter().any(|ev| {
                        matches!(ev, Event::Key(k) if k.kind != KeyEventKind::Release)
                    });
                    let has_more_keys = has_more_in_batch || !term_input.rx.is_empty();
                    match &batch[i] {
                        Event::Key(key) => {
                            // 忽略 Release 与裸修饰键事件，避免 Kitty 键盘增强协议下每次按键触发双倍重绘
                            if key.kind != KeyEventKind::Release
                                && !matches!(key.code, crossterm::event::KeyCode::Modifier(_))
                            {
                                app.handle_key_queued(*key, has_more_keys);
                                dirty = true;
                            }
                        }
                        Event::Paste(text) => {
                            app.handle_paste(text.clone());
                            dirty = true;
                        }
                        Event::Mouse(mouse) => {
                            if app.handle_mouse(*mouse) {
                                dirty = true;
                            }
                        }
                        Event::Resize(_, _) => {
                            dirty = true;
                        }
                        _ => {}
                    }
                }
            }
            maybe_acp = event_rx.recv() => {
                if let Some((epoch, ev)) = maybe_acp {
                    app.handle_primary_acp_event(epoch, ev);
                    dirty = true;
                    while let Ok((next_epoch, next_ev)) = event_rx.try_recv() {
                        app.handle_primary_acp_event(next_epoch, next_ev);
                    }
                }
            }
            maybe_connect = connect_rx.recv() => {
                if let Some(ev) = maybe_connect {
                    app.handle_connect_event(ev);
                    dirty = true;
                    while let Ok(next_ev) = connect_rx.try_recv() {
                        app.handle_connect_event(next_ev);
                    }
                }
            }
            maybe_wx = wechat_rx.recv() => {
                if let Some(ev) = maybe_wx {
                    app.handle_wechat_event(ev);
                    dirty = true;
                    while let Ok(next_ev) = wechat_rx.try_recv() {
                        app.handle_wechat_event(next_ev);
                    }
                }
            }
            maybe_call = worker_call_rx.recv() => {
                if let Some(call) = maybe_call {
                    app.handle_worker_control_call(call);
                    dirty = true;
                    while let Ok(next_call) = worker_call_rx.try_recv() {
                        app.handle_worker_control_call(next_call);
                    }
                }
            }
            maybe_worker_ev = worker_event_rx.recv() => {
                if let Some((bid, ev)) = maybe_worker_ev {
                    app.handle_worker_acp_event(bid, ev);
                    dirty = true;
                    while let Ok((nbid, next_ev)) = worker_event_rx.try_recv() {
                        app.handle_worker_acp_event(nbid, next_ev);
                    }
                }
            }
            maybe_comp = completion_rx.recv() => {
                if let Some(ev) = maybe_comp {
                    if app.handle_completion_index_event(ev) {
                        dirty = true;
                    }
                    while let Ok(next_ev) = completion_rx.try_recv() {
                        if app.handle_completion_index_event(next_ev) {
                            dirty = true;
                        }
                    }
                }
            }
            maybe_git = git_changes_rx.recv() => {
                if let Some(ev) = maybe_git {
                    if app.handle_git_changes_event(ev) {
                        dirty = true;
                    }
                    while let Ok(next_ev) = git_changes_rx.try_recv() {
                        if app.handle_git_changes_event(next_ev) {
                            dirty = true;
                        }
                    }
                }
            }
            maybe_personal = personal_rx.recv() => {
                if let Some(ev) = maybe_personal {
                    app.handle_personal_runtime_event(ev);
                    dirty = true;
                    while let Ok(next_ev) = personal_rx.try_recv() {
                        app.handle_personal_runtime_event(next_ev);
                    }
                }
            }
            maybe_daemon = daemon_rx.recv() => {
                if let Some(ev) = maybe_daemon {
                    app.handle_daemon_attach_event(ev);
                    dirty = true;
                    while let Ok(next_ev) = daemon_rx.try_recv() {
                        app.handle_daemon_attach_event(next_ev);
                    }
                }
            }
            () = async {
                match wait_delay {
                    Some(d) => tokio::time::sleep(d).await,
                    None => std::future::pending::<()>().await,
                }
            } => {}
        }
    }
    term_input.stop();
    Ok(())
}
