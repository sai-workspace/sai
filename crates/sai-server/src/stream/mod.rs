//! 【远程网关】【可续传会话流】为每个移动端 WebSocket 提供虚拟会话连接抽象，
//! 在锁屏或切网重连后按 `stream / ack / epoch` 增量补发未确认帧，并按 `cseq` 幂等去重客户端命令。

pub mod resumable;

pub use resumable::{
    AttachDecision, RESUME_WINDOW_MS, ResumableStreamManager, ResumeParams,
    STREAM_NOT_RESUMABLE_CLOSE_CODE, STREAM_SUPERSEDED_CLOSE_CODE,
};
