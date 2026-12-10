//! 【Personal Agent】【守护进程独立微信双向桥接】让 `sai daemon` 即使在无任何 TUI 窗口打开时，
//! 也能依托本地已有微信登录凭证自动连接共享微信 Broker：
//! 1. 主动推送：新进入 `Needs You` 的审批、Webhook 或只读巡检建议即时推送到手机微信；
//! 2. 入站控制：直接响应微信端的 `/bots`、`/inbox`、`/schedule`、`/approve`、`/deny`、`/accept`、
//!    `/dismiss`、`/answer`、`/bot <id>` 与 `@<bot_id> <任务>`，自动调用无头 Bot 回合并回传结果。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::kernel::ai::HttpLlmClient;
use sai_core::kernel::personal::{
    BotRuntimeScheduler, PersonalRunnerHandle, PersonalRuntimeEvent, execute_channel_action,
    format_needs_you_card, parse_channel_inbox_command, run_headless_bot_prompt,
    spawn_personal_scheduler_loop,
};
use tokio::sync::{mpsc, oneshot};

use crate::wechat::{
    InitialSessionMeta, InstanceActivity, OutboundKind, WechatBridgeHandle, WechatEvent,
    spawn_bridge,
};

use super::bot_chat::{WechatBotDirective, parse_wechat_bot_directive};

/// `sai daemon` 运行期间持有的后台微信桥接与收件箱推送守卫（Drop 时自动优雅关闭）。
pub struct DaemonWechatGuard {
    shutdown_tx: Option<oneshot::Sender<()>>,
    runner: Option<PersonalRunnerHandle>,
    bridge: Option<WechatBridgeHandle>,
}

impl Drop for DaemonWechatGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(mut r) = self.runner.take() {
            r.signal_stop();
        }
        if let Some(b) = self.bridge.take() {
            b.stop();
        }
    }
}

/// 若本机存在已登录微信账号且未显式禁用，则在 `sai daemon` 进程内拉起独立微信双向桥接协程。
///
/// 参数:
/// - `cwd`: 守护进程默认工作目录
/// - `launch`: 内核模型配置（用于微信 `@<bot_id>` 直接触发无头 Bot 对话）
/// - `enabled`: 为 `false` 时跳过启动（例如传入 `--no-wechat`）
///
/// 返回:
/// - 启动成功返回 `Some(DaemonWechatGuard)`，未登录微信或禁用时静默返回 `None`
pub fn start_daemon_wechat_bridge(
    cwd: PathBuf,
    launch: BuiltinLaunchConfig,
    enabled: bool,
) -> Option<DaemonWechatGuard> {
    if !enabled {
        return None;
    }
    let (wx_tx, mut wx_rx) = mpsc::unbounded_channel::<WechatEvent>();
    let meta = InitialSessionMeta {
        cwd: cwd.to_string_lossy().into_owned(),
        session_id: Some("sai-daemon-personal".into()),
        title: Some("sai daemon · Personal Bots".into()),
        model: launch.model.clone(),
        activity: InstanceActivity::Idle,
    };
    let (bridge_opt, _state) = spawn_bridge(meta, wx_tx);
    let bridge = bridge_opt?;

    // 1. 启动后台收件箱巡检循环，新 Needs You 条目自动推送微信卡片
    let scheduler = BotRuntimeScheduler::default_scheduler();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<PersonalRuntimeEvent>();
    let runner = spawn_personal_scheduler_loop(scheduler.clone(), Duration::from_secs(12), ev_tx);

    // 2. 启动后台双向消息协程：消费入站微信指令 + 出站 Needs You 卡片
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let bridge_ref = Arc::new(bridge);
    let bridge_loop = Arc::clone(&bridge_ref);
    let cwd_str = cwd.to_string_lossy().into_owned();
    tokio::spawn(async move {
        let mut active_bot_id: Option<String> = None;
        let mut last_pushed_id: Option<String> = None;
        let llm = Arc::new(HttpLlmClient::new());

        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                Some(ev) = ev_rx.recv() => {
                    if let PersonalRuntimeEvent::InboxPendingUpdated {
                        latest_pending_id: Some(latest_id),
                        ..
                    } = ev
                        && last_pushed_id.as_deref() != Some(latest_id.as_str())
                    {
                        last_pushed_id = Some(latest_id.clone());
                        if let Ok(items) = scheduler.inbox.list_pending_now(None)
                            && let Some(item) = items.into_iter().find(|i| i.id == latest_id)
                        {
                            let card = format_needs_you_card(&item);
                            let _ = bridge_loop.send_outbound(OutboundKind::PermissionCard, card);
                        }
                    }
                }
                Some(wx_ev) = wx_rx.recv() => {
                    if let WechatEvent::Inbound {
                        from_user_id,
                        context_token,
                        text,
                        ..
                    } = wx_ev
                    {
                        handle_daemon_wechat_message(
                            &scheduler,
                            &bridge_loop,
                            &llm,
                            &launch,
                            &cwd_str,
                            &mut active_bot_id,
                            from_user_id,
                            context_token,
                            text,
                        );
                    }
                }
            }
        }
        bridge_loop.stop();
    });

    Some(DaemonWechatGuard {
        shutdown_tx: Some(shutdown_tx),
        runner: Some(runner),
        bridge: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn handle_daemon_wechat_message(
    scheduler: &BotRuntimeScheduler,
    bridge: &Arc<WechatBridgeHandle>,
    llm: &Arc<HttpLlmClient>,
    launch: &BuiltinLaunchConfig,
    cwd: &str,
    active_bot_id: &mut Option<String>,
    from_user_id: String,
    context_token: Option<String>,
    text: String,
) {
    // 1. 优先响应 /bots /inbox /schedule /approve /deny /accept /dismiss /answer
    if let Some(action) = parse_channel_inbox_command(&text) {
        let reply = execute_channel_action(scheduler, action, "wechat-daemon")
            .unwrap_or_else(|e| format!("执行指令失败: {e}"));
        let _ = bridge.send_direct(from_user_id, context_token, reply);
        return;
    }

    // 2. 响应 /bot <id>、/bot off 或 @<bot_id> <任务>
    let direct_prompt = match parse_wechat_bot_directive(&text, &scheduler.bots) {
        Some(WechatBotDirective::SwitchBot(id)) => {
            let reply = match scheduler.bots.load_bot(&id) {
                Ok(Some(p)) => {
                    *active_bot_id = Some(p.config.id.clone());
                    format!("已切换守护进程当前 Bot 为「{}」({})，后续消息将直接由该 Bot 回复。", p.config.name, p.config.id)
                }
                Ok(None) => format!("未找到 Bot `{id}`。"),
                Err(e) => format!("加载 Bot 失败: {e}"),
            };
            let _ = bridge.send_direct(from_user_id, context_token, reply);
            return;
        }
        Some(WechatBotDirective::ClearBot) => {
            *active_bot_id = None;
            let _ = bridge.send_direct(
                from_user_id,
                context_token,
                "已退出当前 Bot 绑定。发送 `/bot <id>` 或 `@<bot_id> <任务>` 可继续派活。".into(),
            );
            return;
        }
        Some(WechatBotDirective::DirectChat { bot_id, prompt }) => {
            *active_bot_id = Some(bot_id.clone());
            Some((bot_id, prompt))
        }
        None => active_bot_id
            .clone()
            .filter(|_| !text.trim().is_empty())
            .map(|bot_id| (bot_id, text.trim().to_owned())),
    };

    let Some((bot_id, prompt)) = direct_prompt else {
        let _ = bridge.send_direct(
            from_user_id,
            context_token,
            "sai daemon 在线。发送 /bots、/inbox、/schedule，或用 `@<bot_id> <任务>` 直接与指定 Bot 对话。".into(),
        );
        return;
    };

    // 3. 在独立异步任务中调用无头 Bot 回合并把回复直接发回微信（零污染 bot.json）
    let sched = scheduler.clone();
    let br = Arc::clone(bridge);
    let llm_cl: Arc<dyn sai_core::kernel::ai::LlmClient> = llm.clone();
    let launch_cl = launch.clone();
    let cwd_owned = cwd.to_owned();
    tokio::spawn(async move {
        let reply = match run_headless_bot_prompt(
            &sched, &bot_id, prompt, llm_cl, launch_cl, cwd_owned,
        )
        .await
        {
            Ok(summary) if !summary.is_empty() => format!("[Bot:{bot_id}]\n{summary}"),
            Ok(_) => format!("[Bot:{bot_id}] 本轮执行完成（无正文输出）。"),
            Err(err) => format!("[Bot:{bot_id}] 执行失败: {err}"),
        };
        let _ = br.send_direct(from_user_id, context_token, reply);
    });
}
