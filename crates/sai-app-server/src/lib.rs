//! 【共享服务】【本机入口】一个进程持有会话、Worker、Bot 和显式启动的计划。
mod control;
mod lifecycle;
pub mod schedules;
mod sessions;
pub use lifecycle::serve;
