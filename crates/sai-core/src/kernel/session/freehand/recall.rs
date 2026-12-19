//! 【上下文自管理】【批量召回】按原始分支顺序共享字符和图片预算，不输出内部上下文或推理数据。

use super::projection::{message_content, render_blocks};
use super::{RECALL_PAGE_SIZE, selection::Snapshot};
use crate::kernel::ai::ContentBlock;
use crate::kernel::session::SessionEntryKind as Kind;
use crate::kernel::tools::ToolOutput;
use std::collections::BTreeSet;

const IMAGE_BYTES: usize = 8 * 1024 * 1024;
const IMAGES: usize = 6;

#[derive(Default)]
pub(super) struct Reads {
    indices: BTreeSet<usize>,
    offset: usize,
}

impl Reads {
    /// 【上下文自管理】【归并目标】按 snapshot 展开 ids 并合并 offset，非法偏移返回错误。
    pub fn add(
        &mut self,
        snapshot: &Snapshot<'_>,
        ids: &[String],
        offset: usize,
    ) -> Result<(), String> {
        let list = snapshot.recall(ids)?;
        if self.offset > 0 || offset > 0 && (!self.indices.is_empty() || list.len() != 1) {
            return Err("offset_requires_one_original".into());
        }
        self.indices.extend(list);
        self.offset = offset;
        Ok(())
    }

    /// 【上下文自管理】【召回分页】以 snapshot 中原始消息构造当前页，返回工具结果和可继续读取的位置。
    pub fn page(&self, snapshot: &Snapshot<'_>) -> Result<ToolOutput, String> {
        let mut remaining = RECALL_PAGE_SIZE;
        let mut image_bytes = IMAGE_BYTES;
        let mut images = 0;
        let mut output = ToolOutput::ok_text("");
        output.content.clear();
        let targets: Vec<_> = self
            .indices
            .iter()
            .map(|&i| snapshot.originals[i])
            .collect();
        let mut continuation = None;
        for (i, entry) in targets.iter().enumerate() {
            let Kind::Message { message } = &entry.kind else {
                continue;
            };
            let id = entry.ctx.as_ref().unwrap().number;
            let blocks = message_content(message);
            let offset = self.offset;
            let body = render_blocks(blocks);
            let total = body.chars().count();
            if offset > total {
                return Err(format!("invalid_offset: {id}, max {total}"));
            }
            let attachments: Vec<_> = blocks
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Image { data, .. } if offset == 0 => Some((b, data.len())),
                    _ => None,
                })
                .collect();
            let bytes: usize = attachments.iter().map(|(_, n)| *n).sum();
            let oversized = bytes > IMAGE_BYTES || attachments.len() > IMAGES;
            // 1. 【上下文自管理】【图片预算】同一原始消息的图片不拆页，下一页按原 ID 从零开始
            if remaining == 0
                || !oversized && (bytes > image_bytes || images + attachments.len() > IMAGES)
            {
                continuation = Some((i, offset));
                break;
            }
            let end = total.min(offset.saturating_add(remaining));
            let text: String = body.chars().skip(offset).take(end - offset).collect();
            remaining -= end - offset;
            let note = if oversized {
                "; images exceed page budget (6 images / 8 MiB encoded); not attached".to_owned()
            } else if !attachments.is_empty() {
                format!(
                    "; {} image{} attached",
                    attachments.len(),
                    if attachments.len() == 1 { "" } else { "s" }
                )
            } else {
                String::new()
            };
            let hint = if end < total {
                format!("Next offset: {end}.")
            } else {
                "End of output.".into()
            };
            let header = format!(
                "Original entry {id} ({offset}–{end} of {total}{note}). {hint}\n\n{text}\n"
            );
            output.display_output.push_str(&header);
            output.content.push(ContentBlock::Text { text: header });
            if !oversized {
                image_bytes -= bytes;
                images += attachments.len();
                output
                    .content
                    .extend(attachments.into_iter().map(|(b, _)| b.clone()));
            }
            if end < total {
                continuation = Some((i, end));
                break;
            }
        }
        // 2. 【上下文自管理】【续读位置】用原始编号而非摘要编号，偏移仅适用于下一条记录
        if let Some((i, offset)) = continuation {
            let id = targets[i].ctx.as_ref().unwrap().number;
            let rest = targets[i + 1..]
                .iter()
                .map(|e| e.ctx.as_ref().unwrap().number.to_string())
                .collect::<Vec<_>>();
            let text = format!(
                "Next id: {id}; offset: {offset}; remaining ids: {}",
                rest.join(",")
            );
            output.display_output.push_str(&text);
            output.content.push(ContentBlock::Text { text });
        }
        Ok(output)
    }
}
