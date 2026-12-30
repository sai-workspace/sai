//! 【Personal Agent】【外部通道抽象 ChannelAdapter】定义多通道统一契约（微信、移动推送、Webhook 等），
//! 提供 `Needs You` 文本卡片格式化、外部回复指令解析以及决议回写收件箱的共享实现。

use std::future::Future;
use std::pin::Pin;

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::inbox::{InboxResolutionKind, NeedsYouItem, NeedsYouKind};
use super::policy::GrantScope;
use super::scheduler::BotRuntimeScheduler;

/// 异步通道投递 Future 别名。
pub type ChannelFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 外部交互通道类别。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    WeChat,
    MobilePush,
    Webhook,
    Custom(String),
}

/// 通道消息投递回执。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelDeliveryReceipt {
    pub channel_id: String,
    pub external_message_id: Option<String>,
    pub delivered_at: DateTime<Utc>,
}

/// 外部指令请求的授权范围简写。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelApproveScope {
    Once,
    Session,
    Routine,
}

/// 从外部通道入站文本解析出的 Personal Agent 控制指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelInboundAction {
    ListInbox,
    ListBots,
    ListUpNext,
    Approve {
        item_id_prefix: String,
        scope: ChannelApproveScope,
    },
    Deny {
        item_id_prefix: String,
        reason: Option<String>,
    },
    Answer {
        item_id_prefix: String,
        text: String,
    },
    AcceptSuggestion {
        item_id_prefix: String,
    },
    Dismiss {
        item_id_prefix: String,
    },
}

/// 外部通道统一适配器接口（微信桥接、移动端推送网关、企业 IM 等均实现此契约）。
pub trait ChannelAdapter: Send + Sync {
    /// 通道唯一标识（如 `wechat-ilink`、`mobile-push`）。
    fn channel_id(&self) -> &str;

    /// 通道类别。
    fn kind(&self) -> ChannelKind;

    /// 向用户推送一条 `Needs You` 待处理卡片。
    fn push_needs_you<'a>(
        &'a self,
        item: &'a NeedsYouItem,
    ) -> ChannelFuture<'a, Result<ChannelDeliveryReceipt>>;

    /// 向用户推送一条低噪声简报（如 `Look around` 摘要或每日汇总）。
    fn push_brief<'a>(
        &'a self,
        bot_name: &'a str,
        title: &'a str,
        body: &'a str,
    ) -> ChannelFuture<'a, Result<ChannelDeliveryReceipt>>;
}

/// 将 `Needs You` 条目格式化为紧凑、跨端友好的纯文本审批/建议卡片（无 Emoji）。
///
/// 参数:
/// - `item`: 待展示的 `Needs You` 条目
///
/// 返回:
/// - 可直接投递至微信/移动端通知/终端的文本卡片
pub fn format_needs_you_card(item: &NeedsYouItem) -> String {
    let short_id = short_inbox_id(&item.id);
    let mut lines = Vec::new();
    if item.is_worker_review() {
        return format!(
            "[{} · 子会话审批 #{}]\n{}\n/approve {} 或 /deny {}",
            item.bot_name, short_id, item.detail, short_id, short_id
        );
    }
    match &item.payload {
        NeedsYouKind::Approval {
            tool_name,
            target_summary,
            irreversible,
        } => {
            lines.push(format!("[Needs You · 审批 #{short_id}] {}", item.bot_name));
            lines.push(format!("动作: {} | {}", tool_name, target_summary));
            if let Some(irrev) = irreversible {
                lines.push(format!("不可逆动作类别: {irrev:?}"));
            }
            if !item.detail.trim().is_empty() {
                lines.push(format!("说明: {}", item.detail.trim()));
            }
            lines.push(format!(
                "回复指令: /approve {short_id} [once|session|routine] 或 /deny {short_id} [原因]"
            ));
        }
        NeedsYouKind::EgressApproval { domain, url } => {
            lines.push(format!(
                "[Needs You · 出站域名 #{short_id}] {}",
                item.bot_name
            ));
            lines.push(format!("目标域名: {domain}"));
            lines.push(format!("完整地址: {url}"));
            if !item.detail.trim().is_empty() {
                lines.push(format!("操作明细: {}", item.detail.trim()));
            }
            lines.push(format!(
                "回复指令: /approve {short_id} 或 /deny {short_id} [原因]"
            ));
        }
        NeedsYouKind::Question { options } => {
            lines.push(format!("[Needs You · 提问 #{short_id}] {}", item.bot_name));
            lines.push(item.title.clone());
            if !item.detail.trim().is_empty() {
                lines.push(item.detail.clone());
            }
            for (idx, opt) in options.iter().enumerate() {
                lines.push(format!("  {}. {}", idx + 1, opt.label));
            }
            lines.push(format!("回复指令: /answer {short_id} <答复内容>"));
        }
        NeedsYouKind::Suggestion { suggested_prompt } => {
            lines.push(format!(
                "[Needs You · 巡检建议 #{short_id}] {}",
                item.bot_name
            ));
            lines.push(format!("标题: {}", item.title));
            if !item.detail.trim().is_empty() {
                lines.push(item.detail.clone());
            }
            if let Some(p) = suggested_prompt {
                lines.push(format!("建议执行: {p}"));
            }
            lines.push(format!(
                "回复指令: /accept {short_id} 或 /dismiss {short_id}"
            ));
        }
        NeedsYouKind::GoalBlocked { reason, .. } => {
            lines.push(format!(
                "[Needs You · 目标阻塞 #{short_id}] {}",
                item.bot_name
            ));
            lines.push(format!("标题: {}", item.title));
            lines.push(format!("阻塞原因: {reason}"));
            lines.push(format!(
                "回复指令: /answer {short_id} <继续指示> 或 /dismiss {short_id}"
            ));
        }
    }
    lines.join("\n")
}

/// 解析来自外部通道的 Personal Agent 快捷指令。
///
/// 参数:
/// - `raw`: 用户发送的原始文本
///
/// 返回:
/// - 若匹配内置控制指令返回 `Some(ChannelInboundAction)`，否则返回 `None`
pub fn parse_channel_inbox_command(raw: &str) -> Option<ChannelInboundAction> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut parts = trimmed.splitn(3, char::is_whitespace);
    let cmd = parts.next()?.to_ascii_lowercase();
    let arg1 = parts.next().map(str::trim).filter(|s| !s.is_empty());
    let rest = parts.next().map(str::trim).filter(|s| !s.is_empty());

    match cmd.as_str() {
        "/inbox" | "/needs" | "/needs-you" => Some(ChannelInboundAction::ListInbox),
        "/bots" => Some(ChannelInboundAction::ListBots),
        "/schedule" | "/up-next" => Some(ChannelInboundAction::ListUpNext),
        "/approve" => {
            let id = arg1?.trim_start_matches('#').to_owned();
            let scope = match rest.map(|s| s.to_ascii_lowercase()).as_deref() {
                Some("session") => ChannelApproveScope::Session,
                Some("routine") => ChannelApproveScope::Routine,
                Some("once") | None => ChannelApproveScope::Once,
                _ => return None,
            };
            Some(ChannelInboundAction::Approve {
                item_id_prefix: id,
                scope,
            })
        }
        "/deny" | "/reject" => {
            let id = arg1?.trim_start_matches('#').to_owned();
            Some(ChannelInboundAction::Deny {
                item_id_prefix: id,
                reason: rest.map(str::to_owned),
            })
        }
        "/answer" => {
            let id = arg1?.trim_start_matches('#').to_owned();
            let text = rest?.to_owned();
            Some(ChannelInboundAction::Answer {
                item_id_prefix: id,
                text,
            })
        }
        "/accept" => {
            let id = arg1?.trim_start_matches('#').to_owned();
            Some(ChannelInboundAction::AcceptSuggestion { item_id_prefix: id })
        }
        "/dismiss" => {
            let id = arg1?.trim_start_matches('#').to_owned();
            Some(ChannelInboundAction::Dismiss { item_id_prefix: id })
        }
        _ => None,
    }
}

/// 在本地调度协调器上执行外部通道解析出的指令，并返回简洁的文本回复。
///
/// 参数:
/// - `scheduler`: 本地 Personal Agent 调度协调器
/// - `action`: 解析得到的指令动作
/// - `decided_by`: 决议来源标签（如 `wechat` / `cli` / `mobile`）
///
/// 返回:
/// - 可直接回复给用户的纯文本结果
pub fn execute_channel_action(
    scheduler: &BotRuntimeScheduler,
    action: ChannelInboundAction,
    decided_by: &str,
) -> Result<String> {
    let now = Utc::now();
    match action {
        ChannelInboundAction::ListInbox => {
            let items = scheduler.inbox.list_pending(None, now)?;
            if items.is_empty() {
                return Ok("当前 Needs You 收件箱为空，无需处理项。".into());
            }
            let mut out = vec![format!("Needs You 待处理 ({} 项):", items.len())];
            for item in items.iter().take(10) {
                out.push(format!(
                    "- #{} [{}] {}",
                    short_inbox_id(&item.id),
                    item.bot_name,
                    item.title
                ));
            }
            out.push(
                "回复 /approve <id>、/deny <id>、/answer <id> <内容> 或 /dismiss <id> 处理。"
                    .into(),
            );
            Ok(out.join("\n"))
        }
        ChannelInboundAction::ListBots => {
            let bots = scheduler.bots.list_bots()?;
            if bots.is_empty() {
                return Ok(
                    "尚未配置任何 Bot。可通过 `sai bot create <id>` 或 `/bots` 创建。".into(),
                );
            }
            let mut out = vec![format!("已配置 Bot ({} 个):", bots.len())];
            for bot in bots {
                let state = if bot.config.enabled {
                    "启用"
                } else {
                    "停用"
                };
                out.push(format!(
                    "- {} ({}) [{}] 权限: {:?}",
                    bot.config.name, bot.config.id, state, bot.config.permission_mode
                ));
            }
            Ok(out.join("\n"))
        }
        ChannelInboundAction::ListUpNext => {
            let items = scheduler.list_up_next(now)?;
            if items.is_empty() {
                return Ok("当前无即将执行的 Up Next 计划任务。".into());
            }
            let mut out = vec![format!("Up Next 计划队列 ({} 项):", items.len())];
            for item in items.iter().take(10) {
                let due_tag = if item.catch_up_due {
                    " [待补跑]"
                } else {
                    ""
                };
                out.push(format!(
                    "- [{}] {} @ {}{}",
                    item.bot_name,
                    item.title,
                    item.next_fire_at.format("%m-%d %H:%M UTC"),
                    due_tag
                ));
            }
            Ok(out.join("\n"))
        }
        ChannelInboundAction::Approve {
            item_id_prefix,
            scope,
        } => {
            let Some(target) = find_pending_by_prefix(scheduler, &item_id_prefix, now)? else {
                return Ok(format!(
                    "未找到唯一匹配 `{item_id_prefix}` 的待处理 Needs You 条目。"
                ));
            };
            let kind = match scope {
                ChannelApproveScope::Once => InboxResolutionKind::ApproveOnce,
                ChannelApproveScope::Session => InboxResolutionKind::ApproveScoped {
                    scope: if scheduler.inbox.review_options()?.contains_key(&target.id) {
                        scheduler.inbox.task_scope(&target.id)?
                    } else {
                        GrantScope::Session {
                            session_id: target.session_id.clone().unwrap_or_default(),
                        }
                    },
                },
                ChannelApproveScope::Routine => InboxResolutionKind::ApproveScoped {
                    scope: GrantScope::Routine {
                        routine_id: target.routine_id.clone().unwrap_or_default(),
                    },
                },
            };
            let resolved = scheduler.inbox.resolve(&target.id, kind, decided_by)?;
            let mut ack = format_resolved_ack(&resolved);
            if !resolved.is_worker_review() && resolved.routine_id.is_some() {
                ack.push_str("\n已记录授权，尚未执行。请由原工作目录的计划执行器处理，并通过 sai schedule results 查看回执。");
            }
            Ok(ack)
        }
        ChannelInboundAction::Deny {
            item_id_prefix,
            reason,
        } => {
            let Some(target) = find_pending_by_prefix(scheduler, &item_id_prefix, now)? else {
                return Ok(format!(
                    "未找到唯一匹配 `{item_id_prefix}` 的待处理 Needs You 条目。"
                ));
            };
            let resolved = scheduler.inbox.resolve(
                &target.id,
                InboxResolutionKind::Deny { reason },
                decided_by,
            )?;
            Ok(format_resolved_ack(&resolved))
        }
        ChannelInboundAction::Answer {
            item_id_prefix,
            text,
        } => {
            let Some(target) = find_pending_by_prefix(scheduler, &item_id_prefix, now)? else {
                return Ok(format!(
                    "未找到唯一匹配 `{item_id_prefix}` 的待处理 Needs You 条目。"
                ));
            };
            let resolved = scheduler.inbox.resolve(
                &target.id,
                InboxResolutionKind::Answer {
                    option_id: None,
                    text,
                },
                decided_by,
            )?;
            Ok(format_resolved_ack(&resolved))
        }
        ChannelInboundAction::AcceptSuggestion { item_id_prefix } => {
            let Some(target) = find_pending_by_prefix(scheduler, &item_id_prefix, now)? else {
                return Ok(format!(
                    "未找到唯一匹配 `{item_id_prefix}` 的待处理 Needs You 条目。"
                ));
            };
            let resolved = scheduler.inbox.resolve(
                &target.id,
                InboxResolutionKind::AcceptSuggestion,
                decided_by,
            )?;
            Ok(format_resolved_ack(&resolved))
        }
        ChannelInboundAction::Dismiss { item_id_prefix } => {
            let Some(target) = find_pending_by_prefix(scheduler, &item_id_prefix, now)? else {
                return Ok(format!(
                    "未找到唯一匹配 `{item_id_prefix}` 的待处理 Needs You 条目。"
                ));
            };
            let resolved =
                scheduler
                    .inbox
                    .resolve(&target.id, InboxResolutionKind::Dismiss, decided_by)?;
            Ok(format_resolved_ack(&resolved))
        }
    }
}

fn find_pending_by_prefix(
    scheduler: &BotRuntimeScheduler,
    prefix: &str,
    now: DateTime<Utc>,
) -> Result<Option<NeedsYouItem>> {
    if prefix.trim().is_empty() {
        return Ok(None);
    }
    let pending = scheduler.inbox.list_pending(None, now)?;
    let matches: Vec<NeedsYouItem> = pending
        .into_iter()
        .filter(|item| {
            item.id == prefix || item.id.starts_with(prefix) || short_inbox_id(&item.id) == prefix
        })
        .collect();
    if matches.len() == 1 {
        Ok(matches.into_iter().next())
    } else {
        Ok(None)
    }
}

fn format_resolved_ack(resolved: &NeedsYouItem) -> String {
    format!(
        "已处理 #{} [{}] ({:?}): {}",
        short_inbox_id(&resolved.id),
        resolved.bot_name,
        resolved.status,
        resolved.title
    )
}

/// 生成供移动端/终端快捷指令使用的 8 位收件箱短标识。
pub fn short_inbox_id(full_id: &str) -> &str {
    let trimmed = full_id.strip_prefix("ny-").unwrap_or(full_id);
    if trimmed.len() <= 8 {
        trimmed
    } else {
        &trimmed[..8]
    }
}
