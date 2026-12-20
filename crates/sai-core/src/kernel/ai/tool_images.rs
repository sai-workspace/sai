//! 【模型协议】【工具图片】重排图片时按消息首次标注版本选用说明，普通图片沿用原协议格式。

use super::ContentBlock;
use serde_json::{Value, json};

/// 待附加到工具组末尾的图片，调用编号仅取自协议中的工具回执。
pub(super) struct ToolImage<'a> {
    pub mime_type: &'a str,
    pub data: &'a str,
    call: Option<&'a str>,
}

impl<'a> ToolImage<'a> {
    /// 【模型协议】【来源绑定】按 block 类型和回执 call 生成借用的图片，非图片块返回空。
    pub fn from_block(block: &'a ContentBlock, call: &'a str) -> Option<Self> {
        let (mime_type, data, source) = match block {
            ContentBlock::Image { mime_type, data } => (mime_type, data, None),
            ContentBlock::ToolImage { mime_type, data } => (mime_type, data, Some(call)),
            _ => return None,
        };
        Some(Self {
            mime_type,
            data,
            call: source,
        })
    }

    /// 【模型协议】【图片说明】无参数，仅为已标注的回执返回带实际调用编号的来源说明。
    pub fn caption(&self) -> Option<String> {
        self.call
            .map(|id| format!("Attached image from tool call {id}:"))
    }
}

/// 【模型协议】【图片重排】按 responses 指定的 OpenAI 协议生成 images 的用户消息，空列表返回空。
pub(super) fn openai_images(images: Vec<ToolImage<'_>>, responses: bool) -> Option<Value> {
    if images.is_empty() {
        return None;
    }
    // 1. 【模型协议】【兼容旧会话】同组未标注图片共用原始说明块，不解析工具正文
    let text_type = if responses { "input_text" } else { "text" };
    let mut parts = Vec::with_capacity(images.len() * 2);
    let mut legacy_caption = false;
    for image in images {
        if let Some(text) = image.caption() {
            parts.push(json!({"type": text_type, "text": text}));
        } else if !legacy_caption {
            parts.push(
                json!({"type": text_type, "text": "Attached image(s) from the tool result above:"}),
            );
            legacy_caption = true;
        }
        // 2. 【模型协议】【附件】两种协议分别要求字符串和对象形式的图片地址
        let url = format!("data:{};base64,{}", image.mime_type, image.data);
        parts.push(if responses {
            json!({"type":"input_image", "image_url":url})
        } else {
            json!({"type":"image_url", "image_url":{"url":url}})
        });
    }
    Some(json!({"role":"user", "content":parts}))
}
