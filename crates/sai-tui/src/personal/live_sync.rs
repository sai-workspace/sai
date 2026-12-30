//! 【Personal Agent】【TUI 实时后台事件同步与微信主动推送】消费 `sai-core` 的
//! [`PersonalRuntimeEvent`]：
//! - 实时更新底栏 `Needs You` 待处理计数并同步刷新打开中的 `/inbox` 面板；
//! - 当新条目进入 `Needs You` 且当前实例已接入微信守护时，自动调用 `WechatChannelAdapter`
//!   向手机微信主动推送审批/出站/巡检建议卡片，彻底打通出站推送闭环。

use std::time::Duration;

use sai_core::kernel::personal::{
    BotRuntimeScheduler, BotStore, InboxStore, NeedsYouKind, PersonalRunnerHandle,
    PersonalRuntimeEvent, format_needs_you_card, short_inbox_id, spawn_personal_scheduler_loop,
};
use tokio::sync::mpsc;

use crate::app::{App, SessionLiveStatus, SidebarBotItem};
use crate::wechat::OutboundKind;

/// 侧栏缓存的单条 Bot 基础状态快照。
#[derive(Debug, Clone)]
pub struct CachedBotEntry {
    pub bot_id: String,
    pub name: String,
    pub online: bool,
    pub active_workers: usize,
}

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
    /// 供右侧边栏「Bots」独立分区零阻塞渲染的 Bot 缓存
    pub cached_bots: Vec<CachedBotEntry>,
}

impl App {
    /// 从本地 BotStore 刷新侧栏 Bot 缓存（纯磁盘读取，无守护进程）。
    pub fn refresh_local_bots(&mut self) {
        if let Ok(list) = BotStore::default_store().list_bots() {
            self.personal_live.cached_bots = list
                .into_iter()
                .map(|p| CachedBotEntry {
                    bot_id: p.config.id,
                    name: p.config.name,
                    online: false,
                    active_workers: 0,
                })
                .collect();
        }
    }

    /// 【子会话】【待办刷新】收到权限卡或跨端回执时核对本地收件箱数量，返回值为空。
    pub(crate) fn refresh_review_count(&mut self) {
        let pending = || {
            InboxStore::default_store()
                .list_pending_now(None)
                .map(|items| items.len())
                .unwrap_or(0)
        };
        #[cfg(test)]
        let count = self
            .personal_live
            .test_scheduler
            .as_ref()
            .and_then(|s| s.inbox.list_pending(None, chrono::Utc::now()).ok())
            .map(|items| items.len())
            .unwrap_or_else(pending);
        #[cfg(not(test))]
        let count = pending();
        self.personal_live.inbox_revision = self.personal_live.inbox_revision.wrapping_add(1);
        self.personal_live.pending_inbox_count = count;
        if let Some(hub) = self.personal_hub.as_mut() {
            hub.refresh();
            self.personal_live.pending_inbox_count = hub.inbox_items.len();
        }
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
                        format!("Up Next 待补跑：[{}] {}", due.bot_name, due.title),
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

    /// 汇总供右侧边栏「Bots」独立分区展示的本地条目列表。
    pub fn build_sidebar_bots(&self) -> Vec<SidebarBotItem> {
        let fg_slot = self.active_slot_key();
        let mut out: Vec<SidebarBotItem> = self
            .personal_live
            .cached_bots
            .iter()
            .map(|b| {
                let slot_key = bot_session_key(&b.bot_id);
                let is_fg = fg_slot.as_deref() == Some(slot_key.as_str())
                    || self
                        .active_bot
                        .as_ref()
                        .is_some_and(|(id, _)| id == &b.bot_id);
                let status = if is_fg {
                    self.current_session_live_status()
                } else if let Some(slot) = self.parallel_sessions.get(&slot_key) {
                    slot.live_status()
                } else if b.online {
                    SessionLiveStatus::ActiveIdle { unread_done: false }
                } else {
                    SessionLiveStatus::Inactive
                };
                SidebarBotItem {
                    bot_id: b.bot_id.clone(),
                    name: b.name.clone(),
                    online: b.online || is_fg || self.parallel_sessions.contains_key(&slot_key),
                    active_workers: b.active_workers,
                    is_current: is_fg,
                    status,
                }
            })
            .collect();

        // 若当前绑定了尚未进入缓存的新 Bot，兜底补入一行确保侧栏立即可见
        if let Some((cur_id, cur_name)) = &self.active_bot
            && !out.iter().any(|b| b.bot_id == *cur_id)
        {
            out.insert(
                0,
                SidebarBotItem {
                    bot_id: cur_id.clone(),
                    name: cur_name.clone(),
                    online: true,
                    active_workers: 0,
                    is_current: true,
                    status: self.current_session_live_status(),
                },
            );
        }

        // 当前焦点与在线 Bot 置顶，其余按名称稳定排序
        out.sort_by(|a, b| {
            b.is_current
                .cmp(&a.is_current)
                .then_with(|| b.online.cmp(&a.online))
                .then_with(|| a.bot_id.cmp(&b.bot_id))
        });
        out
    }
}

/// 生成持久化 Bot 会话槽位键。
pub(crate) fn bot_session_key(bot_id: &str) -> String {
    format!("bot_{}", bot_id.trim())
}
