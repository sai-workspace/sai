//! 【微信接入】【发图暂存状态机】用户通过微信发图时暂不立即提交，缓存图片与后续文本直至收到 `/end` 一并发送。

use crate::clipboard::LoadedImage;

/// 暂存状态机处理单条微信入站消息后的路由结果。
#[derive(Debug)]
pub enum BufferAction {
    /// 未进入暂存态的普通纯文本消息：立即原样回输给 `agy-cli`
    SubmitNow {
        text: String,
        images: Vec<LoadedImage>,
    },
    /// 已暂存图片或补充文本，向微信用户回复状态提示，暂不提交给 `agy-cli`
    Buffered { ack: String },
    /// 收到 `/end`：清空缓冲并将暂存图片与全部后续文本一并原样提交给 `agy-cli`
    Flush {
        text: String,
        images: Vec<LoadedImage>,
    },
    /// 收到 `/cancel` 或空缓冲时的 `/end`：仅提示用户，不提交给 `agy-cli`
    Notice(String),
}

/// 微信发图暂存缓冲区（支持多图连续发送 + 后续多段文字补充 + `/end` 合并提交）。
#[derive(Debug, Default)]
pub struct WechatMediaBuffer {
    active: bool,
    images: Vec<LoadedImage>,
    texts: Vec<String>,
}

impl WechatMediaBuffer {
    /// 判断当前是否处于发图暂存态。
    ///
    /// 返回:
    /// - 存在未提交的暂存图片时返回 `true`
    #[cfg(test)]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// 返回当前已暂存的图片数量。
    ///
    /// 返回:
    /// - 暂存图片张数
    pub fn image_count(&self) -> usize {
        self.images.len()
    }

    /// 清空全部暂存内容（会话切换或断连时调用）。
    pub fn clear(&mut self) {
        self.active = false;
        self.images.clear();
        self.texts.clear();
    }

    /// 【微信接入】【处理入站消息】按是否携带图片、是否处于暂存态以及 `/end` / `/cancel` 指令决定暂存或提交。
    ///
    /// 参数:
    /// - `text`: 用户发送的原始文本（未做任何提示词包装）
    /// - `images`: 本条消息携带并已解密的图片列表
    ///
    /// 返回:
    /// - 对应的 `BufferAction` 路由动作
    pub fn handle_message(&mut self, text: String, images: Vec<LoadedImage>) -> BufferAction {
        let trimmed = text.trim();

        // 1. 收到 `/end`（支持 `/end` 或 `/end 附带文字`）：汇总所有暂存图片与后续文本一次性提交
        if let Some(trailing) = strip_command(trimmed, "/end") {
            if !self.active && images.is_empty() {
                return BufferAction::Notice("当前没有暂存的图片，可直接发送消息。".into());
            }
            self.images.extend(images);
            if !trailing.is_empty() {
                self.texts.push(trailing.to_string());
            }
            let merged_text = self.texts.join("\n");
            let staged_images = std::mem::take(&mut self.images);
            self.texts.clear();
            self.active = false;
            return BufferAction::Flush {
                text: merged_text,
                images: staged_images,
            };
        }

        // 2. 暂存态下收到 `/cancel`：丢弃暂存内容并退出暂存态
        if self.active && strip_command(trimmed, "/cancel").is_some() {
            let img_n = self.images.len();
            let txt_n = self.texts.len();
            self.clear();
            return BufferAction::Notice(format!(
                "已清空暂存内容（{img_n} 张图片，{txt_n} 段文字）。"
            ));
        }

        // 3. 收到图片：自动进入（或继续保持）暂存态，暂不立即提交给 agy-cli
        if !images.is_empty() {
            self.active = true;
            self.images.extend(images);
            if !trimmed.is_empty() {
                self.texts.push(trimmed.to_string());
            }
            let img_n = self.images.len();
            let txt_n = self.texts.len();
            let detail = if txt_n > 0 {
                format!("已暂存 {img_n} 张图片与 {txt_n} 段文字")
            } else {
                format!("已暂存第 {img_n} 张图片")
            };
            return BufferAction::Buffered {
                ack: format!(
                    "{detail}，可继续发图或输入说明，发送 /end 一并提交（/cancel 清空）。"
                ),
            };
        }

        // 4. 已在暂存态下收到后续文本：追加缓存，等待 /end 合并发送
        if self.active {
            if !trimmed.is_empty() {
                self.texts.push(trimmed.to_string());
            }
            return BufferAction::Buffered {
                ack: format!(
                    "已记录补充内容（当前暂存 {} 张图片 + {} 段文字），发送 /end 一并提交（/cancel 清空）。",
                    self.images.len(),
                    self.texts.len()
                ),
            };
        }

        // 5. 非暂存态纯文本：原样立即提交给 agy-cli
        BufferAction::SubmitNow {
            text,
            images: Vec::new(),
        }
    }
}

/// 匹配前缀指令（精确匹配或后接空白字符），返回剩余文本。
fn strip_command<'a>(trimmed: &'a str, cmd: &str) -> Option<&'a str> {
    let prefix = trimmed.get(..cmd.len())?;
    if !prefix.eq_ignore_ascii_case(cmd) {
        return None;
    }
    let rest = &trimmed[cmd.len()..];
    if rest.is_empty() {
        Some("")
    } else if rest.starts_with(char::is_whitespace) {
        Some(rest.trim())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_img(tag: &str) -> LoadedImage {
        LoadedImage {
            mime_type: "image/png".into(),
            byte_len: tag.len(),
            base64_data: tag.into(),
            path: None,
        }
    }

    #[test]
    fn plain_text_submits_immediately_when_not_staging() {
        let mut buf = WechatMediaBuffer::default();
        match buf.handle_message("你好".into(), Vec::new()) {
            BufferAction::SubmitNow { text, images } => {
                assert_eq!(text, "你好");
                assert!(images.is_empty());
            }
            other => panic!("expected SubmitNow, got {other:?}"),
        }
        assert!(!buf.is_active());
    }

    #[test]
    fn stages_images_and_followup_texts_until_end_command() {
        let mut buf = WechatMediaBuffer::default();
        assert!(matches!(
            buf.handle_message(String::new(), vec![fake_img("img1")]),
            BufferAction::Buffered { .. }
        ));
        assert!(buf.is_active());
        assert_eq!(buf.image_count(), 1);

        assert!(matches!(
            buf.handle_message(String::new(), vec![fake_img("img2")]),
            BufferAction::Buffered { .. }
        ));
        assert!(matches!(
            buf.handle_message("帮我看这两张截图".into(), Vec::new()),
            BufferAction::Buffered { .. }
        ));

        match buf.handle_message("/end 重点关注第一张报错".into(), Vec::new()) {
            BufferAction::Flush { text, images } => {
                assert_eq!(text, "帮我看这两张截图\n重点关注第一张报错");
                assert_eq!(images.len(), 2);
                assert_eq!(images[0].base64_data, "img1");
                assert_eq!(images[1].base64_data, "img2");
            }
            other => panic!("expected Flush, got {other:?}"),
        }
        assert!(!buf.is_active());
        assert_eq!(buf.image_count(), 0);
    }

    #[test]
    fn cancel_clears_staged_buffer_and_empty_end_returns_notice() {
        let mut buf = WechatMediaBuffer::default();
        assert!(matches!(
            buf.handle_message("/end".into(), Vec::new()),
            BufferAction::Notice(_)
        ));
        let _ = buf.handle_message(String::new(), vec![fake_img("img1")]);
        assert!(matches!(
            buf.handle_message("/cancel".into(), Vec::new()),
            BufferAction::Notice(_)
        ));
        assert!(!buf.is_active());
    }
}
