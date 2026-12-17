//! 【远程网关】【推送触发规则】结合 `Jev` 审计降级与会话状态机，仅在真正需要人工介入或回合结束时生成推送通知。

use sai_core::acp::{ElicitationRequest, PermissionRequest};
use sai_core::kernel::personal::{NeedsYouItem, NeedsYouKind, short_inbox_id};

/// 通知渠道常量：待审批与 `ask_user`。
pub const CHANNEL_DECISIONS: &str = "decisions";

/// 通知渠道常量：回合执行完成。
pub const CHANNEL_COMPLETED: &str = "completed";

/// 通知渠道常量：错误或异常中断。
pub const CHANNEL_ERRORS: &str = "errors";

/// 待入队的一条原始通知载荷（不含设备级递增序号）。
#[derive(Debug, Clone)]
pub struct PendingPushEvent {
    pub channel: &'static str,
    pub title: String,
    pub body: String,
    pub session_id: String,
    pub request_id: Option<String>,
    pub deep_link: String,
}

/// 从待审批权限请求构造 `decisions` 通知（自动附带 `Jev` 审计降级摘要）。
///
/// 参数:
/// - `request_id`: 稳定请求 ID
/// - `req`: `sai-core` 权限审批请求
///
/// 返回:
/// - 可广播给所有已注册推送设备的 `PendingPushEvent`
pub fn from_permission_request(request_id: &str, req: &PermissionRequest) -> PendingPushEvent {
    let title = match &req.audit_escalation {
        Some(esc) => format!("{} · 需人工审批", esc.kind.drawer_badge()),
        None => "工具执行需要审批".to_owned(),
    };
    let body = match &req.audit_escalation {
        Some(esc) if !esc.summary.trim().is_empty() => {
            format!(
                "{}（{}）",
                compact_text(&req.title, 72),
                compact_text(&esc.summary, 64)
            )
        }
        _ => compact_text(&req.title, 120),
    };
    PendingPushEvent {
        channel: CHANNEL_DECISIONS,
        title,
        body,
        session_id: req.session_id.clone(),
        request_id: Some(request_id.to_owned()),
        deep_link: format!("sai://session/{}?decision={}", req.session_id, request_id),
    }
}

/// 从 `ask_user` / Elicitation 请求构造 `decisions` 通知。
pub fn from_elicitation_request(request_id: &str, req: &ElicitationRequest) -> PendingPushEvent {
    let summary = if req.message.trim().is_empty() {
        "Agent 发起提问，等待你的选择".to_owned()
    } else {
        compact_text(&req.message, 120)
    };
    PendingPushEvent {
        channel: CHANNEL_DECISIONS,
        title: "Agent 等待你的回复".to_owned(),
        body: summary,
        session_id: req.session_id.clone(),
        request_id: Some(request_id.to_owned()),
        deep_link: format!("sai://session/{}?decision={}", req.session_id, request_id),
    }
}

/// 从回合完成事件构造 `completed` 通知。
pub fn from_prompt_finished(
    session_id: &str,
    session_title: &str,
    stop_reason: &str,
) -> PendingPushEvent {
    let title = if session_title.trim().is_empty() {
        "任务回合已完成".to_owned()
    } else {
        format!("已完成 · {}", compact_text(session_title, 48))
    };
    let body = match stop_reason {
        "end_turn" | "stop" | "" => "点击查看本轮结果与文件改动".to_owned(),
        other => format!("结束原因: {other}"),
    };
    PendingPushEvent {
        channel: CHANNEL_COMPLETED,
        title,
        body,
        session_id: session_id.to_owned(),
        request_id: None,
        deep_link: format!("sai://session/{session_id}"),
    }
}

/// 从全局 `Needs You` 收件箱条目构造免 FCM 移动端推送通知。
///
/// 参数:
/// - `item`: 新进入收件箱的 `Needs You` 条目
///
/// 返回:
/// - 可广播给所有已注册设备的 [`PendingPushEvent`]
pub fn from_needs_you_item(item: &NeedsYouItem) -> PendingPushEvent {
    let short = short_inbox_id(&item.id);
    let prefix = match &item.payload {
        NeedsYouKind::Approval { .. } => "审批",
        NeedsYouKind::EgressApproval { .. } => "出站域名",
        NeedsYouKind::Question { .. } => "提问",
        NeedsYouKind::Suggestion { .. } => "巡检建议",
        NeedsYouKind::GoalBlocked { .. } => "目标阻塞",
    };
    let title = format!("[{prefix} #{short}] {}", item.bot_name);
    let body = if item.detail.trim().is_empty() {
        compact_text(&item.title, 120)
    } else {
        format!(
            "{} · {}",
            compact_text(&item.title, 48),
            compact_text(&item.detail, 72)
        )
    };
    PendingPushEvent {
        channel: CHANNEL_DECISIONS,
        title,
        body,
        session_id: item
            .session_id
            .clone()
            .unwrap_or_else(|| item.bot_id.clone()),
        request_id: Some(item.id.clone()),
        deep_link: format!("sai://inbox/{}", item.id),
    }
}

/// 从错误或断连事件构造 `errors` 通知。
pub fn from_session_error(session_id: &str, message: &str) -> PendingPushEvent {
    PendingPushEvent {
        channel: CHANNEL_ERRORS,
        title: "任务执行异常".to_owned(),
        body: compact_text(message, 120),
        session_id: session_id.to_owned(),
        request_id: None,
        deep_link: format!("sai://session/{session_id}"),
    }
}

fn compact_text(raw: &str, max_chars: usize) -> String {
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single_line.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}
