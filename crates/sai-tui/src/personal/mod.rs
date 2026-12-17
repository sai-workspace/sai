//! 【Personal Agent】【TUI 与 CLI 控制面】聚合：
//! - `cli`: `sai bot` / `sai inbox` / `sai schedule` 独立命令行工具；
//! - `state` / `input` / `view`: `/bots`、`/inbox`、`/schedule` 全屏三标签交互管理面板；
//! - `wechat_adapter`: 基于现有微信 Broker 的 [`ChannelAdapter`] 实现。

pub mod bot_chat;
pub(crate) mod child_sync;
pub mod cli;
pub mod daemon_attach;
pub mod daemon_ensure;
pub mod daemon_wechat;
mod detail;
pub(crate) mod hits;
pub mod host_mirror;
pub mod input;
pub mod live_sync;
pub(crate) mod mouse;
pub mod state;
pub mod view;
pub mod wechat_adapter;
pub mod wechat_settings;

#[cfg(test)]
mod tests;

pub use bot_chat::{WechatBotDirective, parse_wechat_bot_directive};
pub use cli::{
    BotCliArgs, InboxCliArgs, ScheduleCliArgs, run_bot_cli, run_inbox_cli, run_schedule_cli,
};
pub use live_sync::PersonalLiveState;
pub use state::{PersonalHubState, PersonalTab};
