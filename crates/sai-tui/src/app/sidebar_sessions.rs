//! 【侧边栏】【会话列表】汇总在线会话与可见历史记录。

use super::{App, SessionLiveStatus, SidebarSessionItem};
use crate::transcript::short_id;
use std::collections::HashSet;
use std::time::Instant;

impl App {
    /// 【并行会话】【汇总右侧边栏会话列表】合并前台会话、后台并行会话与历史冷会话，
    /// 并按「待输入 -> 运行中 -> 已激活 -> 未激活」的清晰层次排序去重。
    ///
    /// 返回:
    /// - 供右侧边栏渲染的 `SidebarSessionItem` 列表
    pub fn build_sidebar_sessions(&self) -> Vec<SidebarSessionItem> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut live: Vec<(u8, bool, Instant, SidebarSessionItem)> = Vec::new();

        // 1. 合入当前前台会话（独立 Worker 与常驻 Bot 均由独立分区展示，尚未发送实质消息的空白草稿会话不提前占行）
        if self.active_bot.is_none()
            && let Some(cur_sid) = self.transcript.session_id.as_deref()
            && self
                .active_worker
                .as_ref()
                .is_none_or(|w| w.slot_key == cur_sid)
            && !cur_sid.starts_with("bot_")
        {
            let fg_materialized = !self.transcript.entries.is_empty()
                || self
                    .transcript
                    .title
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                || self.is_generating()
                || self.current_goal.is_some()
                || self.permission.is_some()
                || self.elicitation.is_some()
                || self.background.has_running()
                || self.recent_sessions.iter().any(|s| s.session_id == cur_sid);
            if fg_materialized {
                let title = self
                    .transcript
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .or_else(|| {
                        self.recent_sessions
                            .iter()
                            .find(|s| s.session_id == cur_sid && !s.title.trim().is_empty())
                            .map(|s| s.title.clone())
                    })
                    .unwrap_or_else(|| format!("#{}", short_id(cur_sid)));
                let updated_at = self
                    .recent_sessions
                    .iter()
                    .find(|s| s.session_id == cur_sid)
                    .map(|s| s.updated_at.clone())
                    .unwrap_or_default();
                let status = self.current_session_live_status();
                seen.insert(cur_sid.to_string());
                live.push((
                    status.sort_rank(),
                    true,
                    Instant::now(),
                    SidebarSessionItem {
                        session_id: cur_sid.to_string(),
                        title,
                        updated_at,
                        is_current: true,
                        status,
                    },
                ));
            }
        }

        // 2. 合入全部后台并行活跃会话（排除由独立分区展示的 Worker 与常驻 Bot）
        for slot in self.parallel_sessions.values() {
            if slot
                .worker
                .as_ref()
                .is_some_and(|w| w.slot_key != slot.session_id)
                || slot.active_bot.is_some()
                || slot.session_id.starts_with("bot_")
                || !seen.insert(slot.session_id.clone())
            {
                continue;
            }
            let status = slot.live_status();
            let updated_at = if !slot.updated_at.is_empty() {
                slot.updated_at.clone()
            } else {
                self.recent_sessions
                    .iter()
                    .find(|s| s.session_id == slot.session_id)
                    .map(|s| s.updated_at.clone())
                    .unwrap_or_default()
            };
            live.push((
                status.sort_rank(),
                false,
                slot.last_activity_at,
                SidebarSessionItem {
                    session_id: slot.session_id.clone(),
                    title: slot.display_title(),
                    updated_at,
                    is_current: false,
                    status,
                },
            ));
        }

        // 待输入与运行中优先置顶；同级内当前会话优先，其次按最近活跃时间倒序
        live.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.2.cmp(&a.2))
        });

        let mut out: Vec<SidebarSessionItem> =
            live.into_iter().map(|(_, _, _, item)| item).collect();

        // 3. 追加尚未激活的历史冷会话（标记为 Inactive）：按当前目录过滤，但放行当前 Bot/会话派发的跨目录子代理
        let displayed_worker_sids = self.displayed_worker_session_ids();
        let cap = out.len().max(10);
        for s in &self.recent_sessions {
            if out.len() >= cap {
                break;
            }
            if !self.is_recent_session_visible_in_sidebar(s, &displayed_worker_sids) {
                continue;
            }
            if !seen.insert(s.session_id.clone()) {
                continue;
            }
            let title = if s.title.trim().is_empty() {
                format!("#{}", short_id(&s.session_id))
            } else {
                s.title.clone()
            };
            out.push(SidebarSessionItem {
                session_id: s.session_id.clone(),
                title,
                updated_at: s.updated_at.clone(),
                is_current: false,
                status: SessionLiveStatus::Inactive,
            });
        }
        out
    }
}
