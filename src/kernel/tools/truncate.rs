//! 【内置内核】【工具输出截断】按行数与字节数安全截断超长工具结果，并将完整输出落盘以便模型按需分页查阅。

use std::path::PathBuf;

/// 默认最大保留行数（与 pi 保持一致）。
pub const DEFAULT_MAX_LINES: usize = 2000;
/// 默认最大保留字节数（50KB）。
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;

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

/// 将被截断的完整工具输出落盘到用户隔离缓存目录，返回可由 `read` 工具后续查阅的绝对路径。
///
/// 参数:
/// - `prefix`: 文件名前缀（如 `"bash"`）
/// - `full_text`: 完整未截断内容
///
/// 返回:
/// - 写入成功返回落盘文件路径
pub fn spill_full_output(prefix: &str, full_text: &str) -> Option<PathBuf> {
    let dir = crate::paths::kernel_tool_output_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let ts = chrono::Utc::now().timestamp_millis();
    let rand_id: u32 = rand::random();
    let path = dir.join(format!("{prefix}-{ts}-{rand_id:08x}.log"));
    std::fs::write(&path, full_text).ok()?;
    Some(path)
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
