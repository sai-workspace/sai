//! 【Personal Agent】【TUI 实时后台事件同步与微信主动推送】消费 `sai-core` 的
//! [`PersonalRuntimeEvent`]：
//! - 实时更新底栏 `Needs You` 待处理计数并同步刷新打开中的 `/inbox` 面板；
//! - 当新条目进入 `Needs You` 且当前实例已接入微信守护时，自动调用 `WechatChannelAdapter`
//!   向手机微信主动推送审批/出站/巡检建议卡片，彻底打通出站推送闭环。

use std::collections::HashMap;
use std::time::Duration;

use sai_core::kernel::personal::{
    BotRuntimeScheduler, InboxStore, NeedsYouKind, PersonalRunnerHandle, PersonalRuntimeEvent,
    format_needs_you_card, short_inbox_id, spawn_personal_scheduler_loop,
};
use sai_core::worker::WorkerSummary;
use tokio::sync::mpsc;

use crate::app::App;
use crate::personal::daemon_attach::{CachedBotEntry, DaemonAttachEvent};
use crate::wechat::OutboundKind;

/// 启动 TUI 后台 Personal Agent 巡检通道（非 demo 模式下每 10 秒轮询一次到期计划与收件箱变更）。
pub fn spawn_tui_personal_watcher(
    enabled: bool,
) -> (
    Option<PersonalRunnerHandle>,
    mpsc::UnboundedReceiver<PersonalRuntimeEvent>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let handle = enabled.then(|| {
        spawn_personal_scheduler_loop(
            BotRuntimeScheduler::default_scheduler(),
            Duration::from_secs(10),
            tx,
        )
    });
    (handle, rx)
}

/// 挂载在 `App` 上的 Personal Agent 实时状态快照（零渲染期磁盘 I/O）。
#[derive(Default, Clone)]
pub struct PersonalLiveState {
    #[cfg(test)]
    pub test_scheduler: Option<BotRuntimeScheduler>,
    /// 当前待处理的 `Needs You` 条目总数（展示在 TUI 底栏）
    pub pending_inbox_count: usize,
    pub(crate) inbox_revision: u64,
    /// 最近一次已主动推送至微信的 `Needs You` 条目 ID（防止重复推送刷屏）
    pub last_pushed_inbox_id: Option<String>,
    /// 供右侧边栏「Bots」独立分区零阻塞渲染的 Bot 与在线态缓存
    pub cached_bots: Vec<CachedBotEntry>,
    /// 按规范小写 `bot_id` 缓存各在线 Bot 在 `sai daemon` 中托管的子 Worker 摘要（供侧栏跨目录子代理展示）
    pub cached_bot_workers: HashMap<String, Vec<WorkerSummary>>,
    /// 后台常驻 Daemon 附着与状态刷新回传通道
    pub daemon_tx: Option<mpsc::UnboundedSender<DaemonAttachEvent>>,
    /// 【终端】【退出确认】保存已附着的本机客户端，停止时复用同一网关
    pub daemon_client: Option<sai_server::ipc::attach::AttachClient>,
    /// 向本机 `sai daemon` 实时镜像普通/ACP 会话的非阻塞客户端
    pub host_bridge: Option<sai_server::ipc::host_bridge_client::HostBridgeClient>,
    /// 最近一次已镜像到 `sai daemon` 的主后端会话 ID（切换/重建时用于摘除旧会话）
    pub last_mirrored_primary_sid: Option<String>,
    /// 正在处理来自 `sai daemon` 的下行 `Prompt` 时置为 `true`，防止回环回声重复写入 `SessionHub`
    pub suppress_mirror_prompt: bool,
}

impl App {
    /// 【子会话】【待办刷新】收到权限卡或跨端回执时异步核对数量，返回值为空
    pub(crate) fn refresh_review_count(&mut self) {
        let Some(tx) = self.personal_live.daemon_tx.clone() else {
            return;
        };
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        self.personal_live.inbox_revision = self.personal_live.inbox_revision.wrapping_add(1);
        let revision = self.personal_live.inbox_revision;
        #[cfg(test)]
        let Some(inbox) = self
            .personal_live
            .test_scheduler
            .as_ref()
            .map(|s| s.inbox.clone())
        else {
            return;
        };
        #[cfg(not(test))]
        let inbox = InboxStore::default_store();
        rt.spawn_blocking(move || {
            if let Ok(items) = inbox.list_pending_now(None) {
                let _ = tx.send(DaemonAttachEvent::ReviewCount {
                    revision,
                    count: items.len(),
                });
            }
        });
    }

    /// 消费后台 `spawn_personal_scheduler_loop` 发来的运行时事件，完成角标刷新与微信主动推卡。
    ///
    /// 参数:
    /// - `ev`: 后台巡检产生的 [`PersonalRuntimeEvent`]
    pub fn handle_personal_runtime_event(&mut self, ev: PersonalRuntimeEvent) {
        self.handle_personal_runtime_event_with_store(ev, &InboxStore::default_store());
    }

    /// 使用指定 `InboxStore` 消费后台事件（便于单元测试使用隔离收件箱验证微信主动推送）。
    pub fn handle_personal_runtime_event_with_store(
        &mut self,
        ev: PersonalRuntimeEvent,
        inbox: &InboxStore,
    ) {
        match ev {
            PersonalRuntimeEvent::InboxPendingUpdated {
                pending_count,
                latest_pending_id,
            } => {
                let prev_count = self.personal_live.pending_inbox_count;
                self.personal_live.pending_inbox_count = pending_count;

                // 1. 若用户当前正停留在 /bots /inbox /schedule 控制中心，自动就地刷新列表
                if let Some(hub) = self.personal_hub.as_mut() {
                    hub.refresh();
                }

                // 2. 若出现全新待处理条目，弹出 TUI 提示并在微信已连接时主动推送卡片
                if let Some(latest_id) = latest_pending_id
                    && self.personal_live.last_pushed_inbox_id.as_deref()
                        != Some(latest_id.as_str())
                {
                    self.personal_live.last_pushed_inbox_id = Some(latest_id.clone());
                    if let Ok(items) = inbox.list_pending_now(None)
                        && let Some(item) = items.into_iter().find(|i| i.id == latest_id)
                    {
                        // 【个人助手】【审批提示】当前聊天已经有独立的权限抽屉，其他会话仍使用收件箱提醒
                        let in_chat = matches!(
                            item.payload,
                            NeedsYouKind::Approval { .. } | NeedsYouKind::EgressApproval { .. }
                        ) && item.session_id.as_deref().is_some_and(|sid| {
                            sid.strip_prefix("bot_") == Some(item.bot_id.as_str())
                                && self.transcript.session_id.as_deref() == Some(sid)
                        });
                        if pending_count > prev_count && !in_chat {
                            self.toast(
                                format!(
                                    "待处理 #{} · {} · {}（/inbox）",
                                    short_inbox_id(&item.id),
                                    item.bot_name,
                                    item.title
                                ),
                                false,
                            );
                        }
                        // 通过活跃微信桥接立即主动投递格式化的 Needs You 审批/建议卡片
                        if !item.is_worker_review()
                            && self.wechat.enabled
                            && let Some(bridge) = &self.wechat.bridge
                        {
                            let card = format_needs_you_card(&item);
                            let _ = bridge.send_outbound(OutboundKind::PermissionCard, card);
                        }
                    }
                }
            }
            PersonalRuntimeEvent::DueAutomation(due) => {
                if let Some(hub) = self.personal_hub.as_mut() {
                    hub.refresh();
                }
                if due.catch_up_due {
                    self.toast(
                        format!(
                            "Up Next 待补跑：[{}] {}（可用 sai daemon 自动后台执行）",
                            due.bot_name, due.title
                        ),
                        false,
                    );
                }
            }
            PersonalRuntimeEvent::TickError(_) => {}
        }
    }

    /// 供微信端 `/inbox`、`/bots`、`/schedule`、`/approve` 等入站指令复用的统一调度器。
    pub(crate) fn personal_scheduler_for_wechat(&self) -> BotRuntimeScheduler {
        BotRuntimeScheduler::default_scheduler()
    }
}
