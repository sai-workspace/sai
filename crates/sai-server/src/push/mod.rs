//! 【远程网关】【免 FCM 长轮询推送队列】为每台已注册设备维护最多 32 条未确认通知的环形队列，
//! 支持 25 秒挂起长轮询、`ack` 去重裁剪与公网地址变更 MAC 通告，国内安卓设备无需 Google 服务即可实时收信。

pub mod triggers;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

use crate::auth::now_ms;
use crate::protocol::dto::{HostOriginAnnouncement, PullPushResponse, PushNotificationItem};

use self::triggers::PendingPushEvent;
use sai_core::kernel::personal::preferences::BotNotifications;

/// 单台设备最多保留的未确认推送条目上限。
pub const MAX_QUEUE_PER_DEVICE: usize = 32;

/// 长轮询最大挂起秒数（与 Android `DutyService` 40 秒防僵死超时留足安全余量）。
pub const MAX_PULL_WAIT_SECS: u64 = 25;

/// 单台设备的推送订阅与队列状态。
struct DevicePushQueue {
    device_name: String,
    next_seq: u64,
    items: VecDeque<PushNotificationItem>,
    pending_origin_update: Option<HostOriginAnnouncement>,
    notify: Arc<Notify>,
}

/// 全局免 FCM 移动端推送注册表与长轮询调度器。
#[derive(Default)]
pub struct PushQueueManager {
    queues: Mutex<HashMap<String, DevicePushQueue>>,
    bot_notifications: Mutex<HashMap<String, BotNotifications>>,
}

impl PushQueueManager {
    /// 创建空推送队列管理器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 【远程网关】【通知范围】按会话键 sid 更新在线 Bot 的推送设置，传入空值清除，无返回值。
    pub(crate) fn configure_bot(&self, sid: &str, settings: Option<BotNotifications>) {
        let mut prefs = self.bot_notifications.lock().expect("通知配置锁中毒");
        if let Some(value) = settings {
            prefs.insert(sid.to_owned(), value);
        } else {
            prefs.remove(sid);
        }
    }

    /// 注册或更新指定设备的桌面长轮询推送通道。
    ///
    /// 参数:
    /// - `device_id`: 已认证设备 ID
    /// - `device_name`: 设备展示名称
    pub fn register(&self, device_id: &str, device_name: String) {
        let mut guard = self.queues.lock().expect("PushQueueManager 锁中毒");
        guard
            .entry(device_id.to_owned())
            .and_modify(|q| q.device_name = device_name.clone())
            .or_insert_with(|| DevicePushQueue {
                device_name,
                next_seq: 0,
                items: VecDeque::new(),
                pending_origin_update: None,
                notify: Arc::new(Notify::new()),
            });
    }

    /// 注销指定设备的推送订阅并唤醒挂起中的长轮询连接。
    pub fn unregister(&self, device_id: &str) {
        let mut guard = self.queues.lock().expect("PushQueueManager 锁中毒");
        if let Some(removed) = guard.remove(device_id) {
            removed.notify.notify_waiters();
        }
    }

    /// 【远程网关】【优雅关闭】清空全部设备推送队列并立即唤醒所有挂起中的长轮询请求。
    pub fn shutdown_all(&self) {
        let mut guard = self.queues.lock().expect("PushQueueManager 锁中毒");
        for (_, removed) in guard.drain() {
            removed.notify.notify_waiters();
        }
    }

    /// 返回指定设备是否已登记推送。
    pub fn is_registered(&self, device_id: &str) -> bool {
        let guard = self.queues.lock().expect("PushQueueManager 锁中毒");
        guard.contains_key(device_id)
    }

    /// 向所有已注册设备广播一条待投递通知事件，并立即唤醒挂起中的长轮询。
    ///
    /// 参数:
    /// - `event`: 通知事件内容
    pub fn broadcast(&self, event: PendingPushEvent) {
        let prefs = self
            .bot_notifications
            .lock()
            .expect("通知配置锁中毒")
            .get(&event.session_id)
            .copied()
            .unwrap_or_default();
        self.broadcast_with(event, prefs);
    }

    /// 【远程网关】【通知过滤】按 prefs 过滤 event，仅影响推送，不改动聊天与审批收件箱，无返回值。
    pub(crate) fn broadcast_with(&self, event: PendingPushEvent, prefs: BotNotifications) {
        let enabled = match event.channel {
            triggers::CHANNEL_DECISIONS => prefs.decisions,
            triggers::CHANNEL_COMPLETED => prefs.completed,
            triggers::CHANNEL_ERRORS => prefs.errors,
            _ => true,
        };
        if prefs.muted || !enabled {
            return;
        }
        let now = now_ms();
        let mut guard = self.queues.lock().expect("PushQueueManager 锁中毒");
        for queue in guard.values_mut() {
            queue.next_seq = queue.next_seq.saturating_add(1);
            let item = PushNotificationItem {
                seq: queue.next_seq,
                channel: event.channel.to_owned(),
                title: event.title.clone(),
                body: event.body.clone(),
                session_id: event.session_id.clone(),
                request_id: event.request_id.clone(),
                deep_link: event.deep_link.clone(),
                created_at: now,
            };
            queue.items.push_back(item);
            while queue.items.len() > MAX_QUEUE_PER_DEVICE {
                queue.items.pop_front();
            }
            queue.notify.notify_waiters();
        }
    }

    /// 向指定设备投递经 MAC 签名的公网地址变更通告（用于 Quick Tunnel 重启后自动迁移）。
    ///
    /// 参数:
    /// - `announcements`: `(device_id, HostOriginAnnouncement)` 列表
    pub fn announce_origin_updates(&self, announcements: Vec<(String, HostOriginAnnouncement)>) {
        let mut guard = self.queues.lock().expect("PushQueueManager 锁中毒");
        for (device_id, update) in announcements {
            if let Some(queue) = guard.get_mut(&device_id) {
                queue.pending_origin_update = Some(update);
                queue.notify.notify_waiters();
            }
        }
    }

    /// 挂起拉取指定设备的未确认通知（先按 `ack` 裁剪旧记录，若当前为空则最多挂起 `wait_secs` 秒）。
    ///
    /// 参数:
    /// - `device_id`: 已认证设备 ID
    /// - `ack`: 客户端已确认消费的最大序号
    /// - `wait_secs`: 客户端期望最长等待秒数（自动钳制在 `1..=25`）
    ///
    /// 返回:
    /// - 若设备未注册返回 `None`；否则返回 `Some(PullPushResponse)`
    pub async fn pull(
        &self,
        device_id: &str,
        ack: u64,
        wait_secs: Option<u64>,
    ) -> Option<PullPushResponse> {
        let hold = Duration::from_secs(
            wait_secs
                .unwrap_or(MAX_PULL_WAIT_SECS)
                .clamp(1, MAX_PULL_WAIT_SECS),
        );

        // 1. 先按 ack 裁剪队列；若立刻有待投递项或公网地址更新，无需等待直接返回
        let notify = {
            let mut guard = self.queues.lock().expect("PushQueueManager 锁中毒");
            let queue = guard.get_mut(device_id)?;
            trim_acked(queue, ack);
            if !queue.items.is_empty() || queue.pending_origin_update.is_some() {
                return Some(snapshot_response(queue));
            }
            queue.notify.clone()
        };

        // 2. 无新事件时挂起等待唤醒或超时
        let _ = tokio::time::timeout(hold, notify.notified()).await;

        // 3. 唤醒或超时后二次检查并返回当前快照
        let mut guard = self.queues.lock().expect("PushQueueManager 锁中毒");
        let queue = guard.get_mut(device_id)?;
        trim_acked(queue, ack);
        Some(snapshot_response(queue))
    }
}

fn trim_acked(queue: &mut DevicePushQueue, ack: u64) {
    while let Some(front) = queue.items.front() {
        if front.seq <= ack {
            queue.items.pop_front();
        } else {
            break;
        }
    }
}

fn snapshot_response(queue: &mut DevicePushQueue) -> PullPushResponse {
    PullPushResponse {
        items: queue.items.iter().cloned().collect(),
        latest_seq: queue.next_seq,
        host_origin_update: queue.pending_origin_update.take(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【远程网关】【通知隔离】无参数，检查静音和分类不会影响其他会话，无返回值。
    #[test]
    fn notifications_are_scoped_to_one_bot() {
        let mgr = PushQueueManager::new();
        mgr.register("dev", "phone".into());
        let mut prefs = BotNotifications {
            completed: false,
            ..Default::default()
        };
        mgr.configure_bot("bot_a", Some(prefs));
        mgr.broadcast(triggers::from_prompt_finished("bot_a", "", "stop"));
        mgr.broadcast(triggers::from_session_error("bot_a", "error"));
        prefs.muted = true;
        mgr.configure_bot("bot_a", Some(prefs));
        mgr.broadcast(triggers::from_session_error("bot_a", "hidden"));
        mgr.broadcast(triggers::from_prompt_finished("bot_b", "", "stop"));
        let queues = mgr.queues.lock().unwrap();
        let items = &queues["dev"].items;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].channel, triggers::CHANNEL_ERRORS);
        assert_eq!(items[1].session_id, "bot_b");
    }

    #[tokio::test]
    async fn long_poll_wakes_immediately_on_broadcast_and_respects_ack() {
        let mgr = Arc::new(PushQueueManager::new());
        mgr.register("dev-a", "Pixel".into());

        let mgr_bg = mgr.clone();
        let pull_task = tokio::spawn(async move { mgr_bg.pull("dev-a", 0, Some(5)).await });

        tokio::time::sleep(Duration::from_millis(30)).await;
        mgr.broadcast(triggers::from_prompt_finished(
            "sess-1",
            "修复构建",
            "end_turn",
        ));

        let first = pull_task.await.unwrap().expect("应返回拉取结果");
        assert_eq!(first.items.len(), 1);
        assert_eq!(first.items[0].seq, 1);
        assert_eq!(first.items[0].channel, triggers::CHANNEL_COMPLETED);

        // 带着 ack=1 再次拉取（1 秒超时），旧通知已裁剪不再重复返回
        let second = mgr.pull("dev-a", 1, Some(1)).await.expect("二次拉取应返回");
        assert!(second.items.is_empty());
        assert_eq!(second.latest_seq, 1);
    }
}
