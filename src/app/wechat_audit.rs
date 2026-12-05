//! 【微信接入】【权限审批与 Jev 超时审计转发路由】统一处理前台主会话、后台并行会话
//! 与 Worker 会话的微信权限卡推送（含 Jev 审计超时/降级说明与来源标识）及微信端回复回写。

use crate::acp::{AcpCommand, PermissionRequest};
use crate::wechat::OutboundKind;
use crate::wechat::cards::{
    PermissionReply, format_elicitation_card, format_permission_card_with_source,
    parse_permission_reply,
};

use super::{App, SessionSlot};

impl App {
    /// 判断当前实例是否存在待通过微信回复的权限审批（涵盖前台主会话、后台并行会话与 Worker）。
    ///
    /// 返回:
    /// - 存在任意待审批权限返回 `true`，否则返回 `false`
    pub(super) fn has_pending_wechat_permission(&self) -> bool {
        self.permission.is_some() || self.find_pending_bg_permission_slot().is_some()
    }

    /// 【微信接入】【重发当前待处理卡片】按与回复路由完全一致的优先级（最近推送后台槽位 -> 前台权限卡 ->
    /// 其余待审后台槽位 -> 前台提问卡）格式化当前待用户处理的完整微信卡片，不修改任何挂起状态。
    ///
    /// 返回:
    /// - 存在待处理权限卡或提问卡时返回 `Some(卡片正文)`，否则返回 `None`
    pub(super) fn format_active_wechat_pending_card(&self) -> Option<String> {
        // 1. 优先重发最近推送给微信的后台/Worker 权限卡，保证与直接回复 y/n 的目标严格一致
        if let Some(pinned_key) = &self.wechat.pending_permission_slot
            && let Some(slot) = self.parallel_sessions.get(pinned_key)
            && let Some((req, _)) = slot.permission.as_ref()
        {
            let source = format_slot_source_label(slot);
            return Some(format_permission_card_with_source(req, Some(&source)));
        }

        // 2. 前台主会话或前台 Worker 挂起权限卡
        if let Some((req, _)) = self.permission.as_ref() {
            let source = self
                .active_worker
                .as_ref()
                .map(|w| format!("Worker [{}]", w.name));
            return Some(format_permission_card_with_source(req, source.as_deref()));
        }

        // 3. 后台并行会话池中任意其余待审权限卡
        if let Some(bg_key) = self.find_pending_bg_permission_slot()
            && let Some(slot) = self.parallel_sessions.get(&bg_key)
            && let Some((req, _)) = slot.permission.as_ref()
        {
            let source = format_slot_source_label(slot);
            return Some(format_permission_card_with_source(req, Some(&source)));
        }

        // 4. 前台提问卡（elicitation）
        self.elicitation.as_ref().map(format_elicitation_card)
    }

    /// 【微信接入】【提取待审批单行摘要】供 `/status` 与 `/now` 卡片展示当前阻塞项，
    /// 遵循与 `/pending` 相同的优先级并附带来源与 Jev 审计降级标识。
    ///
    /// 返回:
    /// - 存在挂起权限或提问时返回紧凑单行摘要，否则返回 `None`
    pub(super) fn pending_wechat_permission_summary(&self) -> Option<String> {
        // 1. 最近推送的后台/Worker 待审批槽位
        if let Some(pinned_key) = &self.wechat.pending_permission_slot
            && let Some(slot) = self.parallel_sessions.get(pinned_key)
            && let Some((req, _)) = slot.permission.as_ref()
        {
            return Some(format_permission_one_liner(
                req,
                Some(&format_slot_source_label(slot)),
            ));
        }

        // 2. 前台权限请求
        if let Some((req, _)) = self.permission.as_ref() {
            let source = self
                .active_worker
                .as_ref()
                .map(|w| format!("Worker [{}]", w.name));
            return Some(format_permission_one_liner(req, source.as_deref()));
        }

        // 3. 其余后台/Worker 待审批槽位
        if let Some(bg_key) = self.find_pending_bg_permission_slot()
            && let Some(slot) = self.parallel_sessions.get(&bg_key)
            && let Some((req, _)) = slot.permission.as_ref()
        {
            return Some(format_permission_one_liner(
                req,
                Some(&format_slot_source_label(slot)),
            ));
        }

        // 4. 前台提问表单
        self.elicitation.as_ref().map(|el| {
            let msg = el.req.message.trim();
            if msg.is_empty() {
                "待回答交互提问".to_string()
            } else {
                format!("待回答提问: {msg}")
            }
        })
    }

    /// 【微信接入】【推送带来源与审计归因的权限卡】当微信渠道已启用时，向前台或后台/Worker
    /// 对应的微信用户发送权限审批卡片，并记录最近一次后台审批槽位以便回复精准回写。
    ///
    /// 参数:
    /// - `slot_key`: 前台会话传 `None`，后台并行会话或 Worker 传对应 `parallel_sessions` 槽位键
    /// - `source_label`: 可选来源展示标签（如 `后台会话「...」` 或 `Worker [...]`）
    /// - `req`: 待审批的 ACP `PermissionRequest`
    pub(super) fn notify_wechat_permission_for_slot(
        &mut self,
        slot_key: Option<&str>,
        source_label: Option<&str>,
        req: &PermissionRequest,
    ) {
        if !self.wechat.enabled {
            return;
        }
        // 1. 记录最近推送给微信的审批归属槽位，保证用户直接回复 y/n/序号时命中最新卡片
        self.wechat.pending_permission_slot = slot_key.map(ToOwned::to_owned);
        self.sync_wechat_state();
        if let Some(bridge) = &self.wechat.bridge {
            let card = format_permission_card_with_source(req, source_label);
            let _ = bridge.send_outbound(OutboundKind::PermissionCard, card);
        }
    }

    /// 【微信接入】【消费微信权限回复】按“最近推送后台槽位 -> 前台会话 -> 其余待审后台槽位”顺序
    /// 解析并回写用户的微信审批指令。
    ///
    /// 参数:
    /// - `from_user_id`: 微信发件人 ID
    /// - `context_token`: 可选回复上下文令牌
    /// - `text`: 用户回复的纯文本
    ///
    /// 返回:
    /// - 若当前存在待审权限且已消费该消息返回 `true`，否则返回 `false`
    pub(super) fn try_handle_wechat_permission_reply(
        &mut self,
        from_user_id: &str,
        context_token: Option<&str>,
        text: &str,
    ) -> bool {
        // 1. 若最近推给微信的是后台/Worker 卡片且仍未处理，优先回写该后台槽位
        if let Some(pinned_key) = self.wechat.pending_permission_slot.clone()
            && self
                .parallel_sessions
                .get(&pinned_key)
                .is_some_and(|s| s.permission.is_some())
        {
            self.answer_background_permission_from_wechat(
                &pinned_key,
                from_user_id,
                context_token,
                text,
            );
            return true;
        }

        // 2. 前台主会话/前台 Worker 存在待审权限时，沿用标准前台审批回写链路
        if let Some((req, _)) = self.permission.as_ref() {
            match parse_permission_reply(req, text) {
                PermissionReply::Answered { option_id, label } => {
                    self.wechat.pending_permission_slot = None;
                    self.answer_permission(option_id);
                    self.send_wechat_direct(
                        from_user_id,
                        context_token,
                        format!("已提交权限选择：{label}"),
                    );
                }
                PermissionReply::Invalid(hint) => {
                    self.send_wechat_direct(from_user_id, context_token, hint);
                }
            }
            return true;
        }

        // 3. 前台无待审时，扫描后台并行池中任意挂起权限并回写
        if let Some(bg_key) = self.find_pending_bg_permission_slot() {
            self.answer_background_permission_from_wechat(
                &bg_key,
                from_user_id,
                context_token,
                text,
            );
            return true;
        }

        false
    }

    /// 查找后台并行会话池中首个仍处于待权限审批状态的槽位键（优先命中最近推送槽位）。
    fn find_pending_bg_permission_slot(&self) -> Option<String> {
        if let Some(pinned) = &self.wechat.pending_permission_slot
            && self
                .parallel_sessions
                .get(pinned)
                .is_some_and(|s| s.permission.is_some())
        {
            return Some(pinned.clone());
        }
        self.parallel_sessions
            .iter()
            .find(|(_, slot)| slot.permission.is_some())
            .map(|(k, _)| k.clone())
    }

    /// 将微信端对后台会话或 Worker 权限卡的回复回写到对应后端句柄，并同步清除待审状态。
    fn answer_background_permission_from_wechat(
        &mut self,
        slot_key: &str,
        from_user_id: &str,
        context_token: Option<&str>,
        text: &str,
    ) {
        let Some((parsed, source_title)) = self.parallel_sessions.get(slot_key).and_then(|slot| {
            let (req, _) = slot.permission.as_ref()?;
            Some((
                parse_permission_reply(req, text),
                format_slot_source_label(slot),
            ))
        }) else {
            return;
        };

        match parsed {
            PermissionReply::Answered { option_id, label } => {
                let resolved = self.parallel_sessions.get_mut(slot_key).and_then(|slot| {
                    let (req, _) = slot.permission.take()?;
                    if let Some(w) = &mut slot.worker {
                        w.waiting_approval_since = None;
                        w.approval_alerted = false;
                    }
                    Some((slot.backend_id, req.rpc_id))
                });
                if let Some((backend_id, rpc_id)) = resolved
                    && let Some(client) = self.client_for_backend(backend_id)
                {
                    client.send(AcpCommand::AnswerPermission { rpc_id, option_id });
                }
                if self.wechat.pending_permission_slot.as_deref() == Some(slot_key) {
                    self.wechat.pending_permission_slot = None;
                }
                self.sync_wechat_state();
                self.send_wechat_direct(
                    from_user_id,
                    context_token,
                    format!("已提交权限选择（{source_title}）：{label}"),
                );
            }
            PermissionReply::Invalid(hint) => {
                self.send_wechat_direct(from_user_id, context_token, hint);
            }
        }
    }
}

/// 生成后台并行会话或 Worker 槽位的统一微信来源标签。
///
/// 参数:
/// - `slot`: 后台并行会话槽位引用
///
/// 返回:
/// - 形如 `Worker [name]` 或 `后台会话「title」` 的可读标签
fn format_slot_source_label(slot: &SessionSlot) -> String {
    if let Some(w) = &slot.worker {
        format!("Worker [{}]", w.name)
    } else {
        format!("后台会话「{}」", slot.display_title())
    }
}

/// 将权限请求压缩为适合状态卡片展示的单行摘要（包含来源与 Jev 审计降级标签）。
///
/// 参数:
/// - `req`: 待审批的 ACP 权限请求
/// - `source_label`: 可选来源标签（前台普通会话传 `None`）
///
/// 返回:
/// - 紧凑的单行审批提示文本
fn format_permission_one_liner(req: &PermissionRequest, source_label: Option<&str>) -> String {
    let title = req.title.trim();
    let base = if title.is_empty() {
        req.kind.trim()
    } else {
        title
    };
    let esc = req
        .audit_escalation
        .as_ref()
        .map(|e| format!("（{}）", e.kind.drawer_badge()))
        .unwrap_or_default();
    match source_label.map(str::trim).filter(|s| !s.is_empty()) {
        Some(src) => format!("{src}: {base}{esc}"),
        None => format!("{base}{esc}"),
    }
}
