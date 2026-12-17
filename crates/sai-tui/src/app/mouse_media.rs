//! 【交互层】【鼠标图片附件操作】处理输入框附加图片缩略图的右键移除、左键看图器打开，
//! 以及时间线用户图片与工具返回图片的点击查看。

use crate::clipboard;

use super::App;
use super::mouse::rect_contains;

impl App {
    /// 右键点击输入框缩略图移除对应图片附件并同步删掉输入原子芯片。
    pub(super) fn remove_composer_image_at(&mut self, col: u16, row: u16) -> bool {
        let Some(label) = self
            .last_hits
            .composer_images
            .iter()
            .find(|hit| rect_contains(hit.rect, col, row))
            .map(|hit| hit.label.clone())
        else {
            return false;
        };
        let removed_atom = self.editor.remove_image_atom(&label);
        let before = self.pending_images.len();
        self.pending_images.retain(|p| p.label != label);
        if removed_atom || self.pending_images.len() < before {
            let msg = if crate::i18n::is_en(self.tool_labels) {
                format!("Removed image: {label}")
            } else {
                format!("已移除附加图片：{label}")
            };
            self.toast(msg, false);
            return true;
        }
        false
    }

    /// 左键点击输入框缩略图调用系统默认看图器打开原图。
    pub(super) fn open_composer_image_at(&mut self, col: u16, row: u16) -> bool {
        let Some(hit) = self
            .last_hits
            .composer_images
            .iter()
            .find(|hit| rect_contains(hit.rect, col, row))
            .cloned()
        else {
            return false;
        };
        if let Some(path) = hit.source.local_path() {
            let display = path.to_string_lossy().into_owned();
            clipboard::open_target(&display);
            let msg = if crate::i18n::is_en(self.tool_labels) {
                format!("Opened image: {}", hit.label)
            } else {
                format!("已打开图片：{}", hit.label)
            };
            self.toast(msg, false);
            return true;
        }
        if let crate::term_image::ImageSource::Base64 { data, .. } = &hit.source
            && let Ok(bytes) =
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data.trim())
        {
            let tmp = std::env::temp_dir()
                .join(format!("agy-tui-preview-{}.png", hit.source.cache_key()));
            if std::fs::write(&tmp, bytes).is_ok() {
                clipboard::open_target(&tmp.to_string_lossy());
                let msg = if crate::i18n::is_en(self.tool_labels) {
                    format!("Opened image preview: {}", hit.label)
                } else {
                    format!("已打开图片预览：{}", hit.label)
                };
                self.toast(msg, false);
                return true;
            }
        }
        self.toast(
            crate::i18n::t(
                self.tool_labels,
                "图片原文件不可用",
                "Original image unavailable",
            ),
            true,
        );
        true
    }

    /// 打开指定用户消息中的图片（优先打开本地原路径，仅有内存 Base64 时自动落盘临时文件再交由系统打开）。
    pub(super) fn open_user_image_entry(&mut self, entry_id: u64, image_index: usize) {
        let Some(chip) = self
            .transcript
            .user_image_chip(entry_id, image_index)
            .cloned()
        else {
            return;
        };
        if let Some(path) = chip.path.as_deref() {
            clipboard::open_target(path);
            let msg = if crate::i18n::is_en(self.tool_labels) {
                format!("Opened {path}")
            } else {
                format!("已打开 {path}")
            };
            self.toast(msg, false);
            return;
        }
        if let Some(data) = chip.base64_data.as_deref()
            && let Ok(bytes) =
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data.trim())
        {
            let ext = image_mime_ext(chip.mime_type.as_deref());
            let source = crate::term_image::ImageSource::Base64 {
                mime_type: chip
                    .mime_type
                    .clone()
                    .unwrap_or_else(|| "image/png".to_string()),
                data: std::sync::Arc::from(data),
                path: None,
            };
            let tmp =
                std::env::temp_dir().join(format!("agy-tui-user-{}.{ext}", source.cache_key()));
            if std::fs::write(&tmp, bytes).is_ok() {
                clipboard::open_target(&tmp.to_string_lossy());
                let msg = if crate::i18n::is_en(self.tool_labels) {
                    format!("Opened image: {}", chip.label)
                } else {
                    format!("已打开图片：{}", chip.label)
                };
                self.toast(msg, false);
                return;
            }
        }
        self.toast(
            crate::i18n::t(
                self.tool_labels,
                "图片原文件不可用",
                "Original image unavailable",
            ),
            true,
        );
    }

    /// 打开指定工具条目中的图片（优先打开本地路径，仅有内存 Base64 时落盘临时文件交由系统打开）。
    pub(super) fn open_tool_image_entry(&mut self, entry_id: u64, image_index: usize) {
        let Some(img) = self
            .transcript
            .tool_image_item(entry_id, image_index)
            .cloned()
        else {
            return;
        };
        if let Some(path) = img.path.as_deref() {
            clipboard::open_target(path);
            let msg = if crate::i18n::is_en(self.tool_labels) {
                format!("Opened {path}")
            } else {
                format!("已打开 {path}")
            };
            self.toast(msg, false);
            return;
        }
        if let Some(data) = img.base64_data.as_deref()
            && let Ok(bytes) =
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data.trim())
        {
            let ext = image_mime_ext(img.mime_type.as_deref());
            let source = crate::term_image::ImageSource::Base64 {
                mime_type: img
                    .mime_type
                    .clone()
                    .unwrap_or_else(|| "image/png".to_string()),
                data: std::sync::Arc::from(data),
                path: None,
            };
            let tmp =
                std::env::temp_dir().join(format!("agy-tui-tool-{}.{ext}", source.cache_key()));
            if std::fs::write(&tmp, bytes).is_ok() {
                clipboard::open_target(&tmp.to_string_lossy());
                self.toast(
                    crate::i18n::t(self.tool_labels, "已打开工具图片", "Opened tool image"),
                    false,
                );
                return;
            }
        }
        self.toast(
            crate::i18n::t(
                self.tool_labels,
                "图片原文件不可用",
                "Original image unavailable",
            ),
            true,
        );
    }
}

fn image_mime_ext(mime: Option<&str>) -> &'static str {
    match mime.unwrap_or("image/png").to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    }
}
