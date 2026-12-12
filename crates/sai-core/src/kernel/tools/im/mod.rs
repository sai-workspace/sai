//! 【内置内核】【文件外发】通过宿主注入的通道发送文件，收件人与会话凭据均由宿主管理。

pub mod channel;
pub mod send_file;

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

pub use channel::ImFileChannel;
pub use send_file::{SEND_FILE_TOOL_NAME, SendFileTool};

/// 文件外发审批表单的布尔字段名。
pub const CONFIRM_SEND_FILE: &str = "confirm_send_file";

/// 媒体类型，自动模式由目标通道按路径推断。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImFileKind {
    #[default]
    Auto,
    File,
    Image,
    Video,
}

/// 文件发送请求，路径已按当前会话的工作目录解析。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImFileRequest {
    pub path: PathBuf,
    pub caption: Option<String>,
    pub kind: ImFileKind,
}

/// 通道确认的进度，异步通道只能在收到实际发送回执后返回 Sent。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImFileReceipt {
    Queued,
    Sent,
}

/// 宿主为当前会话注入的出站运行时。
pub struct ImOutboundRuntime {
    channel: Arc<dyn ImFileChannel>,
}

impl ImOutboundRuntime {
    /// 使用宿主提供的文件通道 `channel` 构造并返回出站运行时。
    pub fn new(channel: Arc<dyn ImFileChannel>) -> Self {
        Self { channel }
    }

    /// 将文件请求 `request` 交给当前通道，返回发送进度或可公开的错误说明。
    pub async fn send_file(&self, request: ImFileRequest) -> Result<ImFileReceipt, String> {
        self.channel.push_file(request).await
    }
}
