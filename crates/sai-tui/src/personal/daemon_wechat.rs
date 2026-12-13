//! 【Personal Agent】【守护进程常驻微信双向桥接】直接对接 `sai-server` 内的常驻 [`BotSupervisor`]，
//! 让每个在线个人 Bot 在守护进程启动后自动连入共享微信 Broker：
//! 1. 单会话持久化：所有微信消息直达对应常驻 `BotActor`（持久化 `bots/<id>/session.jsonl`），绝非一次性无头回合；
//! 2. 非阻塞即时回复：运行中支持 `steer` 插话与即时回执，Worker 完工/报错/待审批异步主动推送到微信；
//! 3. 协调用户与 Worker：微信端可直接用自然语言回复“同意/拒绝”解锁阻塞 Worker，或用 `/workers`、`/pause`、`/resume` 管控。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::kernel::personal::{
    BotRuntimeScheduler, PersonalRunnerHandle, PersonalRuntimeEvent, execute_channel_action,
    format_needs_you_card, parse_channel_inbox_command, spawn_personal_scheduler_loop,
};
use sai_server::personal::bot_actor::{BotInboundMessage, BotOutboundEvent};
use sai_server::personal::supervisor::BotSupervisor;
use tokio::sync::{mpsc, oneshot};

use crate::wechat::{
    InitialSessionMeta, InstanceActivity, OutboundKind, WechatBridgeHandle, WechatBridgeState,
    WechatEvent, spawn_bridge, store,
};

use super::bot_chat::{WechatBotDirective, parse_wechat_bot_directive};

/// `sai daemon` 运行期间持有的后台微信桥接与收件箱推送守卫（Drop 时自动优雅关闭）。
pub struct DaemonWechatGuard {
    shutdown_tx: Option<oneshot::Sender<()>>,
    runner: Option<PersonalRunnerHandle>,
    pub(super) bridge: Arc<WechatBridgeHandle>,
    pub(super) focus: tokio::sync::watch::Sender<Option<String>>,
    pub(super) status: tokio::sync::watch::Receiver<crate::wechat::WechatBridgeState>,
}

impl Drop for DaemonWechatGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(mut r) = self.runner.take() {
            r.signal_stop();
        }
        self.bridge.stop();
    }
}

/// 若本机存在已登录微信账号且未显式禁用，则在 `sai daemon` 进程内拉起常驻 Bot 微信双向桥接。
///
/// 参数:
/// - `cwd`: 守护进程默认工作目录
/// - `launch`: 内核模型配置（用于展示模型元信息）
/// - `supervisor`: 守护进程唯一常驻 [`BotSupervisor`]
/// - `default_bot`: 首次接收消息时使用的 Bot 标识
///
/// 返回:
/// - 启动成功返回 `Some(DaemonWechatGuard)`，未登录微信或禁用时静默返回 `None`
pub fn start_daemon_wechat_bridge(
    cwd: PathBuf,
    launch: BuiltinLaunchConfig,
    supervisor: Arc<BotSupervisor>,
    default_bot: Option<String>,
) -> Option<DaemonWechatGuard> {
    let online_bots = supervisor.online_im_bot_ids();
    let title = if online_bots.is_empty() {
        "sai daemon · Personal Bots".to_owned()
    } else {
        format!("sai daemon · Bots: {}", online_bots.join(", "))
    };
    let (wx_tx, mut wx_rx) = mpsc::unbounded_channel::<WechatEvent>();
    let meta = InitialSessionMeta {
        cwd: cwd.to_string_lossy().into_owned(),
        session_id: Some("sai-daemon-personal".into()),
        title: Some(title),
        model: launch.model.clone(),
        activity: InstanceActivity::Idle,
    };
    let (bridge_opt, initial) = spawn_bridge(meta, wx_tx);
    let bridge = bridge_opt?;
    let (status_tx, status) = tokio::sync::watch::channel(initial);
    let (focus, mut changes) = tokio::sync::watch::channel(default_bot.clone());

    // 1. 启动后台收件箱巡检循环，新 Needs You 条目自动推送微信卡片
    let scheduler = BotRuntimeScheduler::default_scheduler();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<PersonalRuntimeEvent>();
    let runner = spawn_personal_scheduler_loop(scheduler.clone(), Duration::from_secs(12), ev_tx);

    // 2. 启动双向事件循环：消费入站微信消息 -> 投递给常驻 BotActor；消费 BotOutboundEvent -> 实时回推微信
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let bridge_ref = Arc::new(bridge);
    let bridge_loop = Arc::clone(&bridge_ref);
    let mut outbound_rx = supervisor.subscribe_outbound();

    tokio::spawn(async move {
        let mut active_bot_id = default_bot.or_else(|| online_bots.first().cloned());
        let mut last_pushed_id: Option<String> = None;

        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                result = changes.changed() => {
                    if result.is_err() { break; }
                    // 【微信接入】【切换机器人】仅调整入站焦点，不重启微信实例或重复推送待办
                    active_bot_id = changes.borrow_and_update().clone()
                        .or_else(|| supervisor.online_im_bot_ids().into_iter().next());
                }
                Ok(out_ev) = outbound_rx.recv() => {
                    if let BotOutboundEvent::ApprovalCard {channel, recipient, context_token, text,..} = &out_ev
                        && channel == "worker_owner"
                    {
                        let account = store::default_state_dir().ok()
                            .and_then(|dir| store::load_account(&dir).ok().flatten());
                        send_worker_card(&bridge_loop, &status_tx.borrow(), account.as_ref(), recipient, context_token.clone(), text.clone());
                    } else {
                        forward_bot_outbound_to_wechat(&bridge_loop, out_ev);
                    }
                }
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
                            if !item.is_worker_review() {
                                let card = format_needs_you_card(&item);
                                let _ = bridge_loop.send_outbound(OutboundKind::PermissionCard, card);
                            }
                        }
                    }
                }
                Some(wx_ev) = wx_rx.recv() => {
                    if let WechatEvent::StatusChanged(state) = wx_ev {
                        status_tx.send_replace(state);
                    } else if let WechatEvent::Inbound {
                        from_user_id,
                        context_token,
                        text,
                        ..
                    } = wx_ev
                    {
                        // 【微信接入】【核对主人】每次使用当前扫码账号，换号后旧的联系人不再拥有执行权限
                        let account = store::default_state_dir().ok()
                            .and_then(|dir| store::load_account(&dir).ok().flatten());
                        let is_local_owner = verified_owner(
                            &status_tx.borrow(), account.as_ref(), &from_user_id,
                        );
                        handle_daemon_wechat_message(
                            &scheduler,
                            &supervisor,
                            &bridge_loop,
                            &mut active_bot_id,
                            BotInboundMessage {
                                channel: "wechat".into(),
                                sender_id: from_user_id,
                                context_token,
                                text,
                                dedup_key: None,
                                is_local_owner,
                            },
                        );
                    }
                }
            }
        }
    });

    Some(DaemonWechatGuard {
        shutdown_tx: Some(shutdown_tx),
        runner: Some(runner),
        bridge: bridge_ref,
        focus,
        status,
    })
}

/// 【微信接入】【转发事件】通过桥接句柄 `bridge` 提交出站事件 `ev`，忽略其他通道，无返回值。
fn forward_bot_outbound_to_wechat(bridge: &Arc<WechatBridgeHandle>, ev: BotOutboundEvent) {
    match ev {
        BotOutboundEvent::File {
            channel,
            recipient,
            context_token,
            path,
            caption,
            kind,
            ..
        } if channel == "wechat" => {
            let _ = bridge.send_file_direct(recipient, context_token, path, caption, kind);
        }
        BotOutboundEvent::InstantAck {
            channel,
            recipient,
            context_token,
            text,
            ..
        } if channel == "wechat" => {
            if !recipient.is_empty() {
                let _ = bridge.send_direct(recipient, context_token, text);
            } else {
                let _ = bridge.send_outbound(OutboundKind::TurnReply, text);
            }
        }
        BotOutboundEvent::Reply {
            bot_id,
            channel,
            recipient,
            context_token,
            text,
        } if channel == "wechat" || channel == "system" => {
            let formatted = if text.starts_with(&format!("[Bot:{bot_id}]")) {
                text
            } else {
                format!("[Bot:{bot_id}]\n{text}")
            };
            if channel == "wechat" && !recipient.is_empty() {
                let _ = bridge.send_direct(recipient, context_token, formatted);
            } else {
                let _ = bridge.send_outbound(OutboundKind::TurnReply, formatted);
            }
        }
        BotOutboundEvent::ApprovalCard {
            channel,
            recipient,
            context_token,
            text,
            ..
        } if channel == "wechat" || channel == "system" => {
            if channel == "wechat" && !recipient.is_empty() {
                let _ = bridge.send_direct(recipient, context_token, text);
            } else {
                let _ = bridge.send_outbound(OutboundKind::PermissionCard, text);
            }
        }
        _ => {}
    }
}

/// 【微信接入】【审批投递】用 state 核对 account，仅向扫码主人发送 text，其他联系人的上下文不能复用
fn send_worker_card(
    bridge: &WechatBridgeHandle,
    state: &WechatBridgeState,
    account: Option<&store::WechatAccount>,
    recipient: &str,
    context: Option<String>,
    text: String,
) -> bool {
    let Some(owner) = account.and_then(|a| a.user_id.as_deref()).map(str::trim) else {
        return false;
    };
    verified_owner(state, account, owner)
        && bridge.send_direct(
            owner.to_owned(),
            context.filter(|_| owner == recipient),
            text,
        )
}

/// 【微信接入】【核对主人】传入桥接状态、扫码账号和发送者，返回是否为当前账号的扫码本人。
fn verified_owner(
    state: &WechatBridgeState,
    account: Option<&store::WechatAccount>,
    sender: &str,
) -> bool {
    let (WechatBridgeState::Running { account_id, .. }, Some(account)) = (state, account) else {
        return false;
    };
    !account_id.trim().is_empty()
        && *account_id == account.account_id
        && !sender.trim().is_empty()
        && account.user_id.as_deref().map(str::trim) == Some(sender)
}

/// 【微信接入】【消息投递】传入调度器、常驻服务、桥接、当前焦点和已核验的消息，处理控制指令或投递对话。
fn handle_daemon_wechat_message(
    scheduler: &BotRuntimeScheduler,
    supervisor: &Arc<BotSupervisor>,
    bridge: &Arc<WechatBridgeHandle>,
    active_bot_id: &mut Option<String>,
    mut message: BotInboundMessage,
) {
    let trimmed = message.text.trim();
    let from_user_id = message.sender_id.clone();
    let context_token = message.context_token.clone();
    let action = parse_channel_inbox_command(trimmed);
    let directive = parse_wechat_bot_directive(trimmed, &scheduler.bots);
    // 【微信接入】【管理权限】访客可以向获准访问的 Bot 发消息，不能裁决审批或更改全局焦点
    if !message.is_local_owner
        && (action.is_some()
            || matches!(
                directive,
                Some(WechatBotDirective::SwitchBot(_) | WechatBotDirective::ClearBot)
            )
            || ["/workers", "/pause", "/resume"]
                .iter()
                .any(|cmd| trimmed.eq_ignore_ascii_case(cmd)))
    {
        let _ = bridge.send_direct(
            from_user_id,
            context_token,
            "仅扫码绑定的微信账号可使用管理指令。".into(),
        );
        return;
    }

    // 1. 【微信接入】【跨 Bot 审批】唯一待办允许直接回复，多张卡必须指明编号
    if message.is_local_owner
        && let Some(allow) =
            sai_server::personal::bot_mailbox::parse_natural_approval_reply(trimmed)
        && let Ok(items) = scheduler.inbox.list_pending_now(None)
        && items.iter().any(|i| i.is_worker_review())
    {
        use sai_core::kernel::personal::InboxResolutionKind;
        let decisions: Vec<_> = items
            .iter()
            .filter(|i| {
                matches!(
                    i.payload,
                    sai_core::kernel::personal::NeedsYouKind::Approval { .. }
                        | sai_core::kernel::personal::NeedsYouKind::EgressApproval { .. }
                        | sai_core::kernel::personal::NeedsYouKind::Question { .. }
                )
            })
            .collect();
        if let [only] = decisions.as_slice()
            && only.is_worker_review()
        {
            let kind = if allow {
                InboxResolutionKind::ApproveOnce
            } else {
                InboxResolutionKind::Deny { reason: None }
            };
            if let Err(err) = scheduler.inbox.resolve(&only.id, kind, "wechat-daemon") {
                let _ = bridge.send_direct(from_user_id, context_token, err.to_string());
            }
        } else {
            let _ = bridge.send_direct(
                from_user_id,
                context_token,
                "有多条待处理请求，请回复 /approve 编号 或 /deny 编号。".into(),
            );
        }
        return;
    }

    // 2. 优先响应 /bots /inbox /schedule /approve /deny /accept /dismiss /answer
    if let Some(action) = action {
        let reply = execute_channel_action(scheduler, action, "wechat-daemon")
            .unwrap_or_else(|e| format!("执行指令失败: {e}"));
        let _ = bridge.send_direct(from_user_id, context_token, reply);
        return;
    }

    // 2. 响应常驻协调器快捷命令（/workers /pause /resume）
    if trimmed.eq_ignore_ascii_case("/workers") {
        let parent_filter = active_bot_id.as_deref().map(|id| format!("bot_{id}"));
        let workers = supervisor
            .worker_bridge()
            .list_worker_summaries(parent_filter.as_deref());
        let reply = if workers.is_empty() {
            "当前没有活跃 Worker。".to_owned()
        } else {
            let lines: Vec<String> = workers
                .iter()
                .map(|w| format!("- {} ({}) [{}] {}", w.worker_id, w.name, w.status, w.cwd))
                .collect();
            format!(
                "当前 Worker 列表（{}）：\n{}",
                lines.len(),
                lines.join("\n")
            )
        };
        let _ = bridge.send_direct(from_user_id, context_token, reply);
        return;
    }
    if trimmed.eq_ignore_ascii_case("/pause")
        && let Some(id) = active_bot_id.as_deref()
    {
        supervisor.set_bot_paused(id, true);
        let _ = bridge.send_direct(
            from_user_id,
            context_token,
            format!("已暂停 Bot `{id}` 的外部入站处理。发送 `/resume` 可恢复。"),
        );
        return;
    }
    if trimmed.eq_ignore_ascii_case("/resume")
        && let Some(id) = active_bot_id.as_deref()
    {
        supervisor.set_bot_paused(id, false);
        let _ = bridge.send_direct(
            from_user_id,
            context_token,
            format!("已恢复 Bot `{id}` 在线服务。"),
        );
        return;
    }

    // 3. 响应 /bot <id>、/bot off 或 @<bot_id> <任务>
    let direct_prompt = match directive {
        Some(WechatBotDirective::SwitchBot(id)) => {
            let reply = match supervisor.start_bot(&id) {
                Ok(sid) => {
                    *active_bot_id = Some(id.clone());
                    format!(
                        "已切换并确保常驻 Bot `{id}` 在线（会话 {sid}），后续消息将持续在同一会话上下文中协作。"
                    )
                }
                Err(e) => format!("上线 Bot `{id}` 失败: {e}"),
            };
            let _ = bridge.send_direct(from_user_id, context_token, reply);
            return;
        }
        Some(WechatBotDirective::ClearBot) => {
            *active_bot_id = None;
            let _ = bridge.send_direct(
                from_user_id,
                context_token,
                "已退出当前微信焦点 Bot。发送 `/bot <id>` 或 `@<bot_id> <任务>` 可继续协作。"
                    .into(),
            );
            return;
        }
        Some(WechatBotDirective::DirectChat { bot_id, prompt }) => {
            if message.is_local_owner {
                *active_bot_id = Some(bot_id.clone());
            }
            Some((bot_id, prompt))
        }
        None => active_bot_id
            .clone()
            .or_else(|| supervisor.online_im_bot_ids().into_iter().next())
            .filter(|_| !trimmed.is_empty())
            .map(|bot_id| (bot_id, trimmed.to_owned())),
    };

    let Some((bot_id, prompt)) = direct_prompt else {
        let _ = bridge.send_direct(
            from_user_id,
            context_token,
            "sai daemon 在线，当前暂无已启用的常驻 Bot。请先创建并启用 Bot，或发送 `/bots` 查看。"
                .into(),
        );
        return;
    };

    // 4. 非阻塞投递给常驻持久化 BotActor（支持防抖合批、steer 插话、异步派发 Worker 与结果主动回推）
    message.dedup_key = context_token
        .as_deref()
        .map(|tok| format!("wx:{tok}:{}", prompt.len()));
    message.text = prompt;
    if let Err(err) = supervisor.deliver_inbound(&bot_id, message) {
        let _ = bridge.send_direct(
            from_user_id,
            context_token,
            format!("[Bot:{bot_id}] 投递失败: {err}"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wechat::ipc::ClientToBroker;
    use sai_core::kernel::tools::im::ImFileKind;

    /// 【微信接入】【核对主人】无参数，验证换号、会话过期和身份缺失时均不授予主人的权限。
    #[test]
    fn only_current_scan_owner_is_trusted() {
        let state = WechatBridgeState::Running {
            instance_id: 1,
            account_id: "bot".into(),
        };
        let mut account = store::WechatAccount {
            account_id: "bot".into(),
            user_id: Some("owner".into()),
            token: String::new(),
            base_url: String::new(),
            cdn_base_url: String::new(),
            saved_at: String::new(),
        };
        assert!(verified_owner(&state, Some(&account), "owner"));
        assert!(!verified_owner(&state, Some(&account), "guest"));
        assert!(!verified_owner(&state, None, "owner"));
        let expired = WechatBridgeState::SessionExpired {
            account_id: "bot".into(),
        };
        assert!(!verified_owner(&expired, Some(&account), "owner"));
        account.user_id = None;
        assert!(!verified_owner(&state, Some(&account), "owner"));
        account.user_id = Some("".into());
        assert!(!verified_owner(&state, Some(&account), ""));
        account.account_id = "another".into();
        account.user_id = Some("owner".into());
        assert!(!verified_owner(&state, Some(&account), "owner"));
    }

    /// 【微信接入】【定向回归】验证访客上下文不会收到主人的审批卡或回执
    #[test]
    fn worker_card_targets_only_verified_owner() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let bridge = WechatBridgeHandle::dummy_for_test(tx);
        let state = WechatBridgeState::Running {
            instance_id: 1,
            account_id: "instance".into(),
        };
        let account = store::WechatAccount {
            account_id: "instance".into(),
            user_id: Some("owner".into()),
            token: String::new(),
            base_url: String::new(),
            cdn_base_url: String::new(),
            saved_at: String::new(),
        };
        assert!(!send_worker_card(
            &bridge,
            &state,
            None,
            "guest",
            None,
            "skip".into()
        ));
        assert!(send_worker_card(
            &bridge,
            &state,
            Some(&account),
            "guest",
            Some("guest-context".into()),
            "review".into()
        ));
        assert!(
            matches!(rx.try_recv(),Ok(ClientToBroker::SendDirect{to_user_id,context_token:None,text})
            if to_user_id=="owner" && text=="review")
        );
        assert!(rx.try_recv().is_err());
    }

    /// 验证只有明确指定当前微信接收人的文件事件可以进入桥接队列。
    #[test]
    fn send_file_routes_only_addressed_wechat_events() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let bridge = Arc::new(WechatBridgeHandle::dummy_for_test(tx));
        let path = std::env::temp_dir().join("photo.png");
        for (channel, recipient) in [("system", "peer"), ("wechat", ""), ("wechat", "peer")] {
            forward_bot_outbound_to_wechat(
                &bridge,
                BotOutboundEvent::File {
                    bot_id: "files".into(),
                    channel: channel.into(),
                    recipient: recipient.into(),
                    context_token: Some("local".into()),
                    path: path.clone(),
                    caption: Some("预览".into()),
                    kind: ImFileKind::Image,
                },
            );
        }
        let ClientToBroker::SendFileDirect {
            to_user_id,
            context_token,
            path: actual,
            caption,
            kind,
        } = rx.try_recv().unwrap()
        else {
            panic!("文件事件应生成定向文件帧");
        };
        assert_eq!(to_user_id, "peer");
        assert_eq!(context_token.as_deref(), Some("local"));
        assert_eq!(actual, path);
        assert_eq!(caption.as_deref(), Some("预览"));
        assert_eq!(kind, ImFileKind::Image);
        assert!(rx.try_recv().is_err());
    }
}
