//! 【微信接入】【模块入口】统一导出微信 iLink 协议客户端、独立多实例 Broker 守护进程、
//! TUI 异步桥接客户端、会话路由器、权限/提问卡编解码、媒体加解密与 CLI 子命令。

pub mod bridge;
pub mod buffer;
pub mod cards;
pub mod cli;
pub mod client;
pub mod commands;
pub mod daemon;
pub mod diag;
pub mod inbound;
pub mod insights;
pub mod ipc;
pub mod login;
pub mod media;
pub mod poller;
#[cfg(test)]
mod poller_tests;
pub mod router;
pub mod store;

pub use bridge::{InitialSessionMeta, WechatBridgeHandle, spawn_bridge};
pub use ipc::{InstanceActivity, OutboundKind};

use crate::clipboard::LoadedImage;

use self::login::WechatLoginEvent;

/// 微信后台桥接发回 TUI 主循环的事件。
#[derive(Debug)]
pub enum WechatEvent {
    /// 经由 Broker 路由给当前实例的微信用户消息（文本保持原样未修改，图片已完成下载解密与 `/end` 合并）
    Inbound {
        from_user_id: String,
        context_token: Option<String>,
        text: String,
        images: Vec<LoadedImage>,
    },
    /// 本地桥接或共享守护进程运行状态变更（供 TUI Toast 与 `/wechat` 面板展示）
    StatusChanged(WechatBridgeState),
    /// 异步出站投递发生错误
    OutboundError(String),
    /// TUI 扫码登录后台事件
    Login(WechatLoginEvent),
}

/// 当前 `agy-tui` 实例的微信接入运行状态快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WechatBridgeState {
    Disabled,
    NotLoggedIn,
    Starting,
    Running {
        instance_id: u32,
        account_id: String,
    },
    SessionExpired {
        account_id: String,
    },
    Error(String),
}

impl WechatBridgeState {
    /// 返回用于在弹窗和状态提示中展示的简洁中文状态描述。
    ///
    /// 返回:
    /// - 可读状态文本
    pub fn label(&self) -> String {
        match self {
            Self::Disabled => "未接入（本会话不参与微信路由）".into(),
            Self::NotLoggedIn => "未登录（请先扫码接入）".into(),
            Self::Starting => "正在异步连接微信守护…".into(),
            Self::Running {
                instance_id,
                account_id,
            } => format!("已接入 #{instance_id}（{account_id}）"),
            Self::SessionExpired { account_id } => {
                format!("会话已过期（{account_id}），请运行 /wechat login 重新扫码")
            }
            Self::Error(err) => format!("异常：{err}"),
        }
    }
}
