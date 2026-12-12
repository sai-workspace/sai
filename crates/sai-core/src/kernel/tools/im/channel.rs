//! 【内置内核】【文件通道】定义各即时通信适配器共享的最小文件发送接口。

use super::{ImFileReceipt, ImFileRequest};
use crate::kernel::tools::BoxFuture;

/// 由宿主将通道绑定至当前对话，工具参数不能覆盖接收人。
pub trait ImFileChannel: Send + Sync {
    /// 向绑定会话提交文件请求 `request`，返回发送进度或已脱敏的错误说明。
    fn push_file(&self, request: ImFileRequest) -> BoxFuture<'_, Result<ImFileReceipt, String>>;
}
