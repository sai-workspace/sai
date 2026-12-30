//! 【TUI】【输入框图片】按当前草稿分配附件编号，保持图片标签、缩略图和发送顺序一致。

use super::{App, PendingImage};
use crate::clipboard::LoadedImage;

impl App {
    /// 【TUI】【移除附件】无参数，清理输入框中已删除标签对应的图片，无返回值。
    pub(super) fn prune_pending_images(&mut self) {
        let current = self.editor.text();
        self.pending_images
            .retain(|img| current.contains(&img.label));
    }

    /// 【TUI】【附加图片】将 images 插入当前光标处，复用空闲编号并保留其他图片的标签，无返回值。
    pub(super) fn attach_images(&mut self, images: Vec<LoadedImage>) {
        if images.is_empty() {
            return;
        }
        self.transcript.dismiss_prediction();
        let mut labels = Vec::with_capacity(images.len());
        let mut total_kb = 0usize;
        let mut number = 1usize;
        let mut slot = 0;
        for image in images {
            // 1. 跳过已有附件和正文中的同名文字，避免把用户输入当成可删除的图片标签
            let label = loop {
                let candidate = format!(
                    "[{} #{number}]",
                    crate::i18n::t(self.tool_labels, "图片", "Image")
                );
                number += 1;
                if self
                    .pending_images
                    .get(slot)
                    .is_some_and(|img| img.label == candidate)
                {
                    slot += 1;
                } else if !self.editor.text().contains(&candidate) {
                    break candidate;
                }
            };
            // 2. 发送协议按数组传图，替换中间的附件时也要插回对应位置
            total_kb += image.byte_len.div_ceil(1024);
            self.editor.insert_image_atom(label.clone());
            labels.push(label.clone());
            self.pending_images
                .insert(slot, PendingImage { label, image });
            slot += 1;
        }
        self.toast(
            format!("已附加 {} ({total_kb} KB，退格一键删除)", labels.join(" ")),
            false,
        );
    }
}
