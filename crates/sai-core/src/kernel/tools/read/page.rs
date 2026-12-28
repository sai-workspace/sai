//! 【文件工具】【文本分页】仅保留可显示的前缀，继续扫描以准确统计行数与截断前的字节数。

use super::{ToolOutput, format_size};
use crate::kernel::tools::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, truncate_head};
use serde_json::Value;
use std::io::{self, Read};

const BLOCK: usize = 32 * 1024;
const BINARY_PROBE: usize = 8192;

pub(super) struct Page {
    offset: usize,
    through: usize,
    lines: usize,
    selected_bytes: usize,
    head: String,
}

impl Page {
    /// 【文件工具】【解析范围】读取 args 的起始行和行数，返回从第 1 行开始计数的空页。
    pub(super) fn new(args: &Value) -> Self {
        let offset = usize::try_from(args["offset"].as_u64().unwrap_or(1))
            .unwrap_or(usize::MAX)
            .max(1);
        let limit = usize::try_from(args["limit"].as_u64().unwrap_or(u64::MAX))
            .unwrap_or(usize::MAX)
            .max(1);
        Self {
            offset,
            through: offset.saturating_add(limit - 1),
            lines: 1,
            selected_bytes: 0,
            head: String::new(),
        }
    }

    /// 【文件工具】【统计文本】累加片段 text，保留至多一个超限字符或换行以区分截断原因。
    pub(super) fn push(&mut self, text: &str) {
        for part in text.split_inclusive('\n') {
            let newline = part.ends_with('\n');
            if self.lines >= self.offset && self.lines <= self.through {
                let selected = if newline && self.lines == self.through {
                    &part[..part.len() - 1]
                } else {
                    part
                };
                self.selected_bytes += selected.len();
                if self.lines - self.offset < DEFAULT_MAX_LINES
                    && self.head.len() <= DEFAULT_MAX_BYTES
                {
                    let end = selected.ceil_char_boundary(DEFAULT_MAX_BYTES + 1 - self.head.len());
                    self.head.push_str(&selected[..end]);
                }
            }
            self.lines += usize::from(newline);
        }
    }

    /// 【文件工具】【生成分页】返回截断后的内容及续读提示，起始行越界时返回原有错误。
    pub(super) fn finish(self) -> ToolOutput {
        let Self {
            offset,
            through,
            lines: total_lines,
            selected_bytes,
            head,
        } = self;
        if offset > total_lines {
            return ToolOutput::err_text(format!("offset={offset} 超出文件总行数 ({total_lines})"));
        }
        let trunc = truncate_head(&head, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
        let shown_end = offset + trunc.output_lines.saturating_sub(1);
        let mut out = trunc.text;
        if trunc.truncated {
            let next_offset = shown_end + 1;
            let reason = trunc.truncated_by.unwrap_or("bytes");
            out.push_str(&format!(
                "\n\n[Showing lines {offset}-{shown_end} of {total_lines} ({reason} limit, {}/{}). Use offset={next_offset} to continue.]",
                format_size(trunc.output_bytes), format_size(selected_bytes),
            ));
        } else if through < total_lines {
            let remaining = total_lines - through;
            let next_offset = through + 1;
            out.push_str(&format!(
                "\n\n[{remaining} more lines in file. Use offset={next_offset} to continue.]"
            ));
        }
        ToolOutput::ok_text(out)
    }

    /// 【文件工具】【扫描文件】从 reader 分块读取，返回文本分页、二进制标记或读取错误。
    pub(super) fn read(mut self, mut reader: impl Read) -> io::Result<Option<ToolOutput>> {
        let mut buf = [0; BLOCK];
        let mut pending = 0;
        let mut probe = BINARY_PROBE;
        loop {
            // 1. 【文件工具】【检测二进制】只检查文件起始的 8192 字节，兼容分次短读
            let size = match reader.read(&mut buf[pending..]) {
                Ok(0) => break,
                Ok(size) => size,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            let check = probe.min(size);
            if buf[pending..pending + check].contains(&0) {
                return Ok(None);
            }
            probe -= check;
            // 2. 【文件工具】【拼接字符】块尾未完成的 UTF-8 字符留给下一块，其他坏字节按原规则替换
            let end = pending + size;
            let mut bytes = &buf[..end];
            while !bytes.is_empty() {
                match std::str::from_utf8(bytes) {
                    Ok(text) => {
                        self.push(text);
                        bytes = &[];
                    }
                    Err(error) => {
                        let (valid, rest) = bytes.split_at(error.valid_up_to());
                        self.push(std::str::from_utf8(valid).expect("已校验 UTF-8 前缀"));
                        let Some(len) = error.error_len() else {
                            bytes = rest;
                            break;
                        };
                        self.push("\u{fffd}");
                        bytes = &rest[len..];
                    }
                }
            }
            pending = bytes.len();
            buf.copy_within(end - pending..end, 0);
        }
        self.push(&String::from_utf8_lossy(&buf[..pending]));
        Ok(Some(self.finish()))
    }
}
