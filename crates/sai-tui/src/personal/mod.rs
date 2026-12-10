//! 【Personal Agent】【TUI 与 CLI 控制面】聚合：
//! - `cli`: `sai bot` / `sai inbox` / `sai schedule` 独立命令行工具；
//! - `state` / `input` / `view`: `/bots`、`/inbox`、`/schedule` 全屏三标签交互管理面板；
//! - `wechat_adapter`: 基于现有微信 Broker 的 [`ChannelAdapter`] 实现。

pub mod cli;
pub mod input;
pub mod state;
pub mod view;
pub mod wechat_adapter;

#[cfg(test)]
mod tests;

pub use cli::{BotCliArgs, InboxCliArgs, ScheduleCliArgs, run_bot_cli, run_inbox_cli, run_schedule_cli};
pub use state::{PersonalHubState, PersonalTab};
