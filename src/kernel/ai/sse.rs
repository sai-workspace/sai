//! 【内置内核】【SSE 流式解析】提供增量 UTF-8 安全的 Server-Sent Events 解析器与可中断 HTTP 块读取。

use tokio::sync::watch;

/// 解析完成的单条 SSE 事件载荷。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// 可选 `event:` 事件类型名称
    pub event: Option<String>,
    /// 合并多行 `data:` 后的完整载荷文本
    pub data: String,
}

/// 增量 SSE 帧解析器，严格按 LF/CRLF 切分，避免被 JSON 内部的 Unicode 分隔符截断。
#[derive(Debug, Default)]
pub struct SseParser {
    byte_buf: Vec<u8>,
    event_name: Option<String>,
    data_lines: Vec<String>,
}

impl SseParser {
    /// 喂入一段原始网络字节流并解析出所有已完成分帧的 SSE 事件。
    ///
    /// 参数:
    /// - `chunk`: 本次收到的字节片段
    ///
    /// 返回:
    /// - 已就绪的 `SseEvent` 列表
    pub fn push_bytes(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.byte_buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        // 1. 按字节查找 LF 分隔符，保证多字节 UTF-8 字符跨越网络分包时不被拆坏
        while let Some(pos) = self.byte_buf.iter().position(|&b| b == b'\n') {
            let mut line_bytes: Vec<u8> = self.byte_buf.drain(..=pos).collect();
            if line_bytes.last() == Some(&b'\n') {
                line_bytes.pop();
            }
            if line_bytes.last() == Some(&b'\r') {
                line_bytes.pop();
            }
            let line = String::from_utf8_lossy(&line_bytes);
            if let Some(ev) = self.feed_line(&line) {
                out.push(ev);
            }
        }
        out
    }

    /// 冲刷流末尾尚未以空行结束的残余缓冲数据。
    ///
    /// 返回:
    /// - 若存在未发出的事件则返回 `Some(SseEvent)`
    pub fn finish(&mut self) -> Option<SseEvent> {
        if !self.byte_buf.is_empty() {
            let remaining = std::mem::take(&mut self.byte_buf);
            let line = String::from_utf8_lossy(&remaining);
            let trimmed = line.trim_end_matches('\r');
            if let Some(ev) = self.feed_line(trimmed) {
                return Some(ev);
            }
        }
        self.flush_event()
    }

    fn feed_line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            return self.flush_event();
        }
        if line.starts_with(':') {
            return None;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            let name = rest.strip_prefix(' ').unwrap_or(rest).trim();
            self.event_name = (!name.is_empty()).then(|| name.to_string());
            return None;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            self.data_lines.push(payload.to_string());
        }
        None
    }

    fn flush_event(&mut self) -> Option<SseEvent> {
        if self.data_lines.is_empty() {
            self.event_name = None;
            return None;
        }
        let data = std::mem::take(&mut self.data_lines).join("\n");
        let event = self.event_name.take();
        Some(SseEvent { event, data })
    }
}

/// 驱动 SSE 响应流消费结果的终止状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseReadOutcome {
    /// 正常读取至流末尾或收到停止信号
    Completed,
    /// 因取消通道触发而提前中断
    Aborted,
    /// 网络传输异常
    Error(String),
}

/// 【内置内核】【消费 SSE 响应流】按块异步读取 HTTP 响应并回调处理每条 SSE 事件，支持实时取消。
///
/// 参数:
/// - `response`: 已建立的 `reqwest::Response`
/// - `cancel`: 取消监听通道，值变为 `true` 时立即中止读取
/// - `on_event`: 单条事件处理回调，返回 `false` 表示主动结束流消费
///
/// 返回:
/// - 流读取结束状态 `SseReadOutcome`
pub async fn read_sse_stream<F>(
    mut response: reqwest::Response,
    cancel: &mut watch::Receiver<bool>,
    mut on_event: F,
) -> SseReadOutcome
where
    F: FnMut(SseEvent) -> bool,
{
    let mut parser = SseParser::default();
    loop {
        if *cancel.borrow() {
            return SseReadOutcome::Aborted;
        }
        tokio::select! {
            biased;
            () = wait_for_cancel(cancel) => {
                return SseReadOutcome::Aborted;
            }
            chunk_res = response.chunk() => {
                match chunk_res {
                    Ok(Some(bytes)) => {
                        for ev in parser.push_bytes(&bytes) {
                            if !on_event(ev) {
                                return SseReadOutcome::Completed;
                            }
                        }
                    }
                    Ok(None) => {
                        if let Some(ev) = parser.finish() {
                            let _ = on_event(ev);
                        }
                        return SseReadOutcome::Completed;
                    }
                    Err(err) => {
                        if *cancel.borrow() {
                            return SseReadOutcome::Aborted;
                        }
                        return SseReadOutcome::Error(format!("读取流式响应失败: {err}"));
                    }
                }
            }
        }
    }
}

/// 挂起直到取消通道显式收到 `true`（若发送端已释放则永久挂起，避免 `select!` 空转或误中断）。
pub async fn wait_for_cancel(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await
}
