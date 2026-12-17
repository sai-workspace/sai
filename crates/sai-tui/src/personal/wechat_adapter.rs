//! 【Personal Agent】【微信 ChannelAdapter 实现】将现有 `WechatBridgeHandle` 适配为
//! `sai-core` 统一外部通道契约，支持将 `Needs You` 审批/建议卡片与巡检简报实时推送到微信。

use anyhow::{Result, bail};
use chrono::Utc;
use sai_core::kernel::personal::{
    ChannelAdapter, ChannelDeliveryReceipt, ChannelFuture, ChannelKind, NeedsYouItem,
    format_needs_you_card,
};

use crate::wechat::{OutboundKind, WechatBridgeHandle};

/// 基于 `sai` 微信 Broker 桥接的 `ChannelAdapter` 实现。
#[allow(dead_code)]
pub struct WechatChannelAdapter<'b> {
    bridge: &'b WechatBridgeHandle,
}

impl<'b> WechatChannelAdapter<'b> {
    /// 使用活跃微信桥接句柄构造适配器。
    ///
    /// 参数:
    /// - `bridge`: 已连接的微信 Broker 句柄引用
    ///
    /// 返回:
    /// - [`WechatChannelAdapter`] 实例
    #[allow(dead_code)]
    pub fn new(bridge: &'b WechatBridgeHandle) -> Self {
        Self { bridge }
    }
}

impl ChannelAdapter for WechatChannelAdapter<'_> {
    fn channel_id(&self) -> &str {
        "wechat-ilink"
    }

    fn kind(&self) -> ChannelKind {
        ChannelKind::WeChat
    }

    fn push_needs_you<'a>(
        &'a self,
        item: &'a NeedsYouItem,
    ) -> ChannelFuture<'a, Result<ChannelDeliveryReceipt>> {
        Box::pin(async move {
            let text = format_needs_you_card(item);
            if !self
                .bridge
                .send_outbound(OutboundKind::PermissionCard, text)
            {
                bail!("【Personal Agent】【微信推送】微信桥接通道已关闭，无法投递 Needs You 卡片");
            }
            Ok(ChannelDeliveryReceipt {
                channel_id: self.channel_id().to_owned(),
                external_message_id: Some(item.id.clone()),
                delivered_at: Utc::now(),
            })
        })
    }

    fn push_brief<'a>(
        &'a self,
        bot_name: &'a str,
        title: &'a str,
        body: &'a str,
    ) -> ChannelFuture<'a, Result<ChannelDeliveryReceipt>> {
        Box::pin(async move {
            let text = format!("[Brief · {bot_name}] {title}\n{}", body.trim());
            if !self.bridge.send_outbound(OutboundKind::TurnReply, text) {
                bail!("【Personal Agent】【微信推送】微信桥接通道已关闭，无法投递简报");
            }
            Ok(ChannelDeliveryReceipt {
                channel_id: self.channel_id().to_owned(),
                external_message_id: None,
                delivered_at: Utc::now(),
            })
        })
    }
}
