//! 【并行会话】【正文压缩】仅处理内存中的时间线副本，不依赖历史文件或后端状态。

use std::io::{Read, Write};

use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};

use crate::transcript::{Entry, EntryKind, Transcript};

const SAMPLE_BYTES: usize = 64 * 1024;
const MIN_FIELD_BYTES: usize = 4 * 1024;
const MIN_TOTAL_BYTES: usize = 256 * 1024;
const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// 【并行会话】【正文压缩】每个位置只对应一个字符串；原时间线不对外暴露，条目顺序不会改变。
pub(super) struct Archive {
    fields: Vec<(usize, usize)>,
    compressed: Vec<u8>,
}

/// 【并行会话】【选取正文】从 entry 借用工具输出或消息文本，不改动图片、工具参数和交互状态。
fn payload(entry: &mut Entry) -> &mut String {
    match &mut entry.kind {
        EntryKind::Tool { output, .. } => output,
        _ => &mut entry.text,
    }
}

impl Archive {
    /// 【并行会话】【正文压缩】尝试压缩 transcript 的大段文本；失败或节省不足四分之一时返回空且保留原文。
    pub(super) fn pack(transcript: &mut Transcript) -> Option<Self> {
        // 1. 【并行会话】【压缩预算】限制一次切换的处理量，小会话不创建编码器
        let mut total = 0;
        let mut fields = Vec::new();
        for (idx, entry) in transcript.entries.iter_mut().enumerate() {
            if matches!(&entry.kind, EntryKind::Tool { status, .. } if super::turn::tool_is_active(status))
            {
                return None;
            }
            let len = payload(entry).len();
            if len < MIN_FIELD_BYTES || len > MAX_TOTAL_BYTES - total {
                continue;
            }
            total += len;
            fields.push((idx, len));
        }
        if total < MIN_TOTAL_BYTES {
            return None;
        }

        // 2. 【并行会话】【压缩预判】大段难压缩文本只尝试首个样本，避免为无收益的切换分配整份输出
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        let mut sample_left = SAMPLE_BYTES;
        for &(idx, _) in &fields {
            let mut bytes = payload(&mut transcript.entries[idx]).as_bytes();
            if sample_left > 0 {
                let (sample, rest) = bytes.split_at(sample_left.min(bytes.len()));
                encoder.write_all(sample).ok()?;
                sample_left -= sample.len();
                bytes = rest;
                if sample_left == 0 {
                    encoder.flush().ok()?;
                    if encoder.get_ref().len() > SAMPLE_BYTES * 3 / 4 {
                        return None;
                    }
                }
            }
            encoder.write_all(bytes).ok()?;
        }
        let mut compressed = encoder.finish().ok()?;
        let index_bytes = fields.capacity() * size_of::<(usize, usize)>();
        if compressed.len() + index_bytes > total * 3 / 4 {
            return None;
        }
        compressed.shrink_to_fit();
        let archive = Self { fields, compressed };
        // 3. 【并行会话】【原文校验】确认每个字段均可逐字节还原后才释放原字符串
        if !archive.matches(transcript) {
            return None;
        }
        for &(idx, _) in &archive.fields {
            *payload(&mut transcript.entries[idx]) = String::new();
        }
        Some(archive)
    }

    /// 【并行会话】【原文校验】分块核对 transcript 与解码结果，返回长度、内容及流尾校验是否全部通过。
    fn matches(&self, transcript: &mut Transcript) -> bool {
        let mut decoder = ZlibDecoder::new(self.compressed.as_slice());
        let mut buffer = [0u8; 16 * 1024];
        for &(idx, _) in &self.fields {
            for chunk in payload(&mut transcript.entries[idx])
                .as_bytes()
                .chunks(buffer.len())
            {
                let dst = &mut buffer[..chunk.len()];
                if decoder.read_exact(dst).is_err() || dst != chunk {
                    return false;
                }
            }
        }
        matches!(decoder.read(&mut buffer), Ok(0))
    }

    /// 【并行会话】【恢复正文】消费已校验且未离开进程的压缩流，将原文逐字段移回 transcript，无返回值。
    pub(super) fn restore(self, transcript: &mut Transcript) {
        let mut decoder = ZlibDecoder::new(self.compressed.as_slice());
        for (idx, len) in self.fields {
            let mut bytes = vec![0; len];
            decoder
                .read_exact(&mut bytes)
                .expect("已校验的内存压缩流必须可还原");
            *payload(&mut transcript.entries[idx]) =
                String::from_utf8(bytes).expect("还原后的内存正文必须是原始 UTF-8 字符串");
        }
    }
}
