//! 【后台任务】【请求转换】仅在支持中途系统消息的协议中，将内核通知与不可信工具数据分开传送。

pub(super) mod compat;
#[cfg(test)]
mod gateway;
#[cfg(test)]
mod tests;

use serde_json::{Value, json};

use super::ContentBlock;
use crate::kernel::tools::background::CompletionNotice;

/// 【后台任务】【聊天角色】按 model 的既有系统提示规则返回聊天协议使用的角色。
pub(super) fn chat_role(model: &super::ModelSpec) -> &'static str {
    if model.reasoning && model.provider == "openai" {
        "developer"
    } else {
        "system"
    }
}

/// 【后台任务】【模型回放】为同一通知生成稳定的状态查询编号，避免复用已返回启动回执的原调用。
pub(super) struct Wakeup<'a> {
    id: String,
    notice: CompletionNotice<'a>,
}

impl<'a> Wakeup<'a> {
    /// 【后台任务】【来源校验】仅接受带内核标记的完整纯文本 content，返回已校验的通知和请求内调用编号。
    pub(super) fn parse(content: &'a [ContentBlock]) -> Option<Self> {
        let [
            ContentBlock::Text { text },
            ContentBlock::BackgroundNotice { entry_id },
        ] = content
        else {
            return None;
        };
        Some(Self {
            id: format!("call_sai_bg_{entry_id}"),
            notice: CompletionNotice::parse(text)?,
        })
    }

    /// 【后台任务】【状态回执】无参数，返回用于配对结果的只读查询参数，协议回放不会实际执行工具。
    fn arguments(&self) -> String {
        json!({"action": "status", "task_id": self.notice.task_id}).to_string()
    }

    /// 【后台任务】【聊天协议】按 role 生成通知及紧邻的状态调用和工具结果，返回三条有序消息。
    pub(super) fn chat_messages(&self, role: &str) -> [Value; 3] {
        [
            json!({"role": role, "content": self.notice.system_text()}),
            json!({
                "role": "assistant", "content": null,
                "tool_calls": [{
                    "id": self.id, "type": "function",
                    "function": {"name": "manage_task", "arguments": self.arguments()}
                }]
            }),
            json!({"role": "tool", "tool_call_id": self.id, "content": self.notice.tool_text()}),
        ]
    }

    /// 【后台任务】【响应协议】无参数，返回系统通知与配对的函数调用和结果，保留顶层 instructions。
    pub(super) fn response_items(&self) -> [Value; 3] {
        [
            json!({"role": "system", "content": [{"type": "input_text", "text": self.notice.system_text()}]}),
            json!({
                "type": "function_call", "call_id": self.id,
                "name": "manage_task", "arguments": self.arguments()
            }),
            json!({"type": "function_call_output", "call_id": self.id, "output": self.notice.tool_text()}),
        ]
    }
}
