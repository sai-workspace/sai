//! 【内置内核】【工具输出截断】按行数与字节数安全截断超长工具结果，并将完整输出落盘以便模型按需分页查阅。

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

/// 默认最大保留行数（与 pi 保持一致）。
pub const DEFAULT_MAX_LINES: usize = 2000;
/// 默认最大保留字节数（50KB）。
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;
/// 尾部内存环形缓冲上限（256KB，确保超长日志始终保留真正的末尾内容而不耗尽内存）。
pub const ROLLING_TAIL_MAX_BYTES: usize = 256 * 1024;
/// 单条命令流式落盘日志文件上限（64MB，避免异常死循环刷屏占满磁盘）。
pub const MAX_LOG_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// 截断执行结果与统计信息。
#[derive(Debug, Clone)]
pub struct TruncationResult {
    /// 截断后可安全返回给模型的文本
    pub text: String,
    /// 是否发生了截断
    pub truncated: bool,
    /// 触发截断的维度（`"lines"` 或 `"bytes"`）
    pub truncated_by: Option<&'static str>,
    /// 原始总行数
    pub total_lines: usize,
    /// 输出保留行数
    pub output_lines: usize,
    /// 原始总字节数
    pub total_bytes: usize,
    /// 输出保留字节数
    pub output_bytes: usize,
}

/// 保留文本头部内容（适用于 `read` / `grep` / `find` / `ls`）。
///
/// 参数:
/// - `input`: 原始完整文本
/// - `max_lines`: 最大保留行数
/// - `max_bytes`: 最大保留字节数
///
/// 返回:
/// - `TruncationResult`
pub fn truncate_head(input: &str, max_lines: usize, max_bytes: usize) -> TruncationResult {
    let total_bytes = input.len();
    let lines: Vec<&str> = input.split('\n').collect();
    let total_lines = lines.len();

    if total_lines <= max_lines && total_bytes <= max_bytes {
        return TruncationResult {
            text: input.to_string(),
            truncated: false,
            truncated_by: None,
            total_lines,
            output_lines: total_lines,
            total_bytes,
            output_bytes: total_bytes,
        };
    }

    let mut out_lines: Vec<&str> = Vec::new();
    let mut bytes_used = 0usize;
    let mut truncated_by = "lines";

    for (idx, line) in lines.iter().enumerate() {
        if idx >= max_lines {
            truncated_by = "lines";
            break;
        }
        let add_bytes = line.len() + usize::from(!out_lines.is_empty());
        if bytes_used + add_bytes > max_bytes {
            truncated_by = "bytes";
            if out_lines.is_empty() {
                // 单行即超限时按 UTF-8 字符边界截取前段，避免返回空串
                let clipped = slice_utf8_prefix(line, max_bytes);
                out_lines.push(clipped);
            }
            break;
        }
        out_lines.push(line);
        bytes_used += add_bytes;
    }

    let text = out_lines.join("\n");
    let output_lines = out_lines.len();
    let output_bytes = text.len();
    TruncationResult {
        text,
        truncated: true,
        truncated_by: Some(truncated_by),
        total_lines,
        output_lines,
        total_bytes,
        output_bytes,
    }
}

/// 保留文本尾部内容（适用于 `bash` 命令输出，错误信息通常位于末尾）。
///
/// 参数:
/// - `input`: 原始完整输出
/// - `max_lines`: 最大保留行数
/// - `max_bytes`: 最大保留字节数
///
/// 返回:
/// - `TruncationResult`
pub fn truncate_tail(input: &str, max_lines: usize, max_bytes: usize) -> TruncationResult {
    let total_bytes = input.len();
    let lines: Vec<&str> = input.split('\n').collect();
    let total_lines = lines.len();

    if total_lines <= max_lines && total_bytes <= max_bytes {
        return TruncationResult {
            text: input.to_string(),
            truncated: false,
            truncated_by: None,
            total_lines,
            output_lines: total_lines,
            total_bytes,
            output_bytes: total_bytes,
        };
    }

    let mut rev_lines: Vec<&str> = Vec::new();
    let mut bytes_used = 0usize;
    let mut truncated_by = "lines";

    for (count, line) in lines.iter().rev().enumerate() {
        if count >= max_lines {
            truncated_by = "lines";
            break;
        }
        let add_bytes = line.len() + usize::from(!rev_lines.is_empty());
        if bytes_used + add_bytes > max_bytes {
            truncated_by = "bytes";
            if rev_lines.is_empty() {
                let clipped = slice_utf8_suffix(line, max_bytes);
                rev_lines.push(clipped);
            }
            break;
        }
        rev_lines.push(line);
        bytes_used += add_bytes;
    }

    rev_lines.reverse();
    let text = rev_lines.join("\n");
    let output_lines = rev_lines.len();
    let output_bytes = text.len();
    TruncationResult {
        text,
        truncated: true,
        truncated_by: Some(truncated_by),
        total_lines,
        output_lines,
        total_bytes,
        output_bytes,
    }
}

/// 【内置内核】【流式滚动输出采集器】内存仅保留最新 `ROLLING_TAIL_MAX_BYTES` 字节尾部窗口，
/// 并在输出超过阈值或开启常驻落盘时边读边写入磁盘日志文件，彻底消除超长构建日志丢失末尾报错的问题。
pub struct RollingOutputCapture {
    prefix: String,
    tail_limit: usize,
    tail_bytes: VecDeque<u8>,
    /// 尚未落盘前的完整前段缓冲（仅在未创建日志文件且总量 <= `DEFAULT_MAX_BYTES` 时保存）
    pending_spill: Vec<u8>,
    log_path: Option<PathBuf>,
    log_file: Option<File>,
    log_bytes_written: u64,
    log_capped: bool,
    total_bytes: u64,
    total_newlines: usize,
    eager_log: bool,
    memory_only: bool,
}

impl RollingOutputCapture {
    /// 创建滚动采集器；`eager_log = true` 时立即分配落盘日志文件（适合后台任务供随时查阅）。
    pub fn new(prefix: impl Into<String>, eager_log: bool) -> Self {
        let mut cap = Self {
            prefix: prefix.into(),
            tail_limit: ROLLING_TAIL_MAX_BYTES,
            tail_bytes: VecDeque::new(),
            pending_spill: Vec::new(),
            log_path: None,
            log_file: None,
            log_bytes_written: 0,
            log_capped: false,
            total_bytes: 0,
            total_newlines: 0,
            eager_log,
            memory_only: false,
        };
        if eager_log {
            cap.ensure_log_file();
        }
        cap
    }

    /// 【个人助手】【私有输出】无参数，返回只在内存中保留尾部的采集器，禁止后台移交或截断时落盘。
    pub(super) fn private() -> Self {
        Self {
            memory_only: true,
            ..Self::new("private", false)
        }
    }

    /// 以自定义尾部内存上限创建采集器（供单元测试验证超限滚动行为）。
    #[cfg(test)]
    pub fn with_tail_limit(prefix: impl Into<String>, tail_limit: usize, eager_log: bool) -> Self {
        let mut cap = Self::new(prefix, eager_log);
        cap.tail_limit = tail_limit.max(64);
        cap
    }

    /// 推入一块原始管道字节（兼容 UTF-8 与 Windows 代码页），同步维护尾部窗口与按需流式落盘。
    pub fn push_bytes(&mut self, slice: &[u8]) {
        if slice.is_empty() {
            return;
        }
        self.total_bytes = self.total_bytes.saturating_add(slice.len() as u64);
        self.total_newlines += slice.iter().filter(|&&b| b == b'\n').count();

        // 1. 更新内存尾部滚动缓冲，始终保留最新的 `tail_limit` 字节
        if slice.len() >= self.tail_limit {
            self.tail_bytes.clear();
            let start = slice.len() - self.tail_limit;
            self.tail_bytes.extend(&slice[start..]);
        } else {
            let overflow = (self.tail_bytes.len() + slice.len()).saturating_sub(self.tail_limit);
            if overflow > 0 {
                self.tail_bytes.drain(..overflow);
            }
            self.tail_bytes.extend(slice);
        }

        if self.memory_only {
            return;
        }

        // 2. 小输出暂存内存；一旦超过单次返回上限或启用 eager_log 则切换为流式写盘
        if self.log_file.is_none() {
            if self.eager_log
                || self.pending_spill.len().saturating_add(slice.len()) > DEFAULT_MAX_BYTES
                || self.total_newlines >= DEFAULT_MAX_LINES
            {
                self.ensure_log_file();
                if self.log_file.is_some() {
                    if !self.pending_spill.is_empty() {
                        let buffered = std::mem::take(&mut self.pending_spill);
                        self.write_to_log(&buffered);
                    }
                    self.write_to_log(slice);
                }
            } else {
                self.pending_spill.extend_from_slice(slice);
            }
        } else {
            self.write_to_log(slice);
        }
    }

    /// 返回当前已分配的完整日志文件路径（若已触发落盘）。
    #[cfg(test)]
    pub fn log_path(&self) -> Option<&std::path::Path> {
        self.log_path.as_deref()
    }

    /// 确保已将现有内容刷入落盘日志文件并返回路径（供转入后台前确保模型拿到可查阅路径）。
    pub fn promote_to_log_file(&mut self) -> Option<PathBuf> {
        if self.memory_only {
            return None;
        }
        self.eager_log = true;
        if self.log_file.is_none() {
            self.ensure_log_file();
            if self.log_file.is_some() && !self.pending_spill.is_empty() {
                let buffered = std::mem::take(&mut self.pending_spill);
                self.write_to_log(&buffered);
            }
        }
        self.flush();
        self.log_path.clone()
    }

    /// 冲刷磁盘日志文件缓冲，确保外部 `read` 工具立即看到最新输出。
    pub fn flush(&mut self) {
        if let Some(file) = self.log_file.as_mut() {
            let _ = file.flush();
        }
    }

    /// 返回累计采集的总字节数。
    pub const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// 返回估计的总行数。
    pub const fn total_lines(&self) -> usize {
        if self.total_bytes == 0 {
            0
        } else {
            self.total_newlines + 1
        }
    }

    /// 提取当前尾部滚动窗口的原始字节副本（用于通过平台解码器安全转为文本）。
    pub fn tail_raw_bytes(&self) -> Vec<u8> {
        let mut raw: Vec<u8> = self.tail_bytes.iter().copied().collect();
        // 若发生过头端淘汰且落在了 UTF-8 多字节字符中间，丢弃开头残余续字节 (10xxxxxx)
        if self.total_bytes > self.tail_bytes.len() as u64 {
            let mut drop_n = 0usize;
            while drop_n < raw.len() && drop_n < 4 && (raw[drop_n] & 0b1100_0000) == 0b1000_0000 {
                drop_n += 1;
            }
            if drop_n > 0 {
                raw.drain(..drop_n);
            }
        }
        raw
    }

    /// 按最大行数与字节上限格式化当前尾部输出摘要，并在发生截断时附带落盘日志路径提示。
    pub fn render_tail_output(
        &mut self,
        decode: impl Fn(&[u8]) -> String,
        max_lines: usize,
        max_bytes: usize,
    ) -> String {
        self.flush();
        let raw = self.tail_raw_bytes();
        let decoded = decode(&raw);
        let trunc = truncate_tail(&decoded, max_lines, max_bytes);
        let rolled = self.total_bytes > self.tail_bytes.len() as u64;
        let actually_truncated = trunc.truncated || rolled;
        let mut out = trunc.text;

        if actually_truncated {
            let log_hint = self
                .promote_to_log_file()
                .map(|p| format!(" Full output: {}", p.display()))
                .unwrap_or_default();
            let capped_note = if self.log_capped {
                format!(
                    " (log capped at {})",
                    format_size(MAX_LOG_FILE_BYTES as usize)
                )
            } else {
                String::new()
            };
            let total_lines = self.total_lines().max(trunc.total_lines);
            let start_line = total_lines.saturating_sub(trunc.output_lines) + 1;
            let end_line = total_lines;
            out.push_str(&format!(
                "\n\n[Showing lines {start_line}-{end_line} of {total_lines} ({} total, {} limit).{log_hint}{capped_note}]",
                format_size(self.total_bytes.min(usize::MAX as u64) as usize),
                format_size(max_bytes)
            ));
        }
        out
    }

    fn ensure_log_file(&mut self) {
        if self.log_file.is_some() {
            return;
        }
        let dir = crate::paths::kernel_tool_output_dir();
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let ts = chrono::Utc::now().timestamp_millis();
        let rand_id: u32 = rand::random();
        let path = dir.join(format!("{}-{ts}-{rand_id:08x}.log", self.prefix));
        if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
            self.log_path = Some(path);
            self.log_file = Some(file);
        }
    }

    fn write_to_log(&mut self, data: &[u8]) {
        if self.log_capped || data.is_empty() {
            return;
        }
        let Some(file) = self.log_file.as_mut() else {
            return;
        };
        let remain = MAX_LOG_FILE_BYTES.saturating_sub(self.log_bytes_written);
        if remain == 0 {
            self.log_capped = true;
            return;
        }
        let take = (data.len() as u64).min(remain) as usize;
        if file.write_all(&data[..take]).is_ok() {
            self.log_bytes_written = self.log_bytes_written.saturating_add(take as u64);
        }
        if take < data.len() {
            self.log_capped = true;
        }
    }
}

/// 将字节大小格式化为人类易读文本（如 `50.0KB`）。
pub fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn slice_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn slice_utf8_suffix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len().saturating_sub(max_bytes);
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

/// 【个人助手】【输出隔离】无参数，验证超限输出、后台移交和摘要渲染均不创建原始日志。
#[test]
fn private_capture_never_spills_on_handoff() {
    let mut capture = RollingOutputCapture::private();
    capture.push_bytes(&vec![b'x'; DEFAULT_MAX_BYTES + 1]);
    assert!(capture.promote_to_log_file().is_none());
    assert!(capture.pending_spill.is_empty());
    let output =
        capture.render_tail_output(|bytes| String::from_utf8_lossy(bytes).into_owned(), 4, 80);
    assert!(!output.contains("Full output:"));
    assert!(capture.log_path().is_none());
}
