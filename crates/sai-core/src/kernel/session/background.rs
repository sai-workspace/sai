//! 【后台任务】【历史回放】将完成结果写回当前分支的原工具卡，兼容仅保存唤醒正文的旧会话。

#[cfg(test)]
mod tests;

use std::collections::HashMap;

use super::render::infer_kind_from_tool_name;
use super::{PromptSource, SessionEntry, SessionEntryKind};
use crate::acp::SessionUpdate;
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::tools::background::CompletionNotice;

impl SessionEntry {
    /// 【后台任务】【来源判断】无参数，返回当前记录是否来自后台。旧记录仅凭完整通知格式识别，不改变请求权限。
    pub(crate) fn is_background_notification(&self) -> bool {
        match self.prompt_source {
            Some(PromptSource::Background { .. }) => true,
            Some(PromptSource::User) => false,
            None => self.background_notice().is_some(),
        }
    }

    /// 【后台任务】【识别来源】返回单段纯文本中的完成通知，保留真人粘贴的完整通知和图文消息。
    pub(crate) fn background_notice(&self) -> Option<CompletionNotice<'_>> {
        if matches!(self.prompt_source, Some(PromptSource::User)) {
            return None;
        }
        let SessionEntryKind::Message {
            message: LlmMessage::User { content, .. },
        } = &self.kind
        else {
            return None;
        };
        let [ContentBlock::Text { text }] = content.as_slice() else {
            return None;
        };
        CompletionNotice::parse(text)
    }
}

/// 【后台任务】【回放索引】仅索引已经出现的命令与检索卡，编号指向当前回放事件列表。
#[derive(Default)]
pub(super) struct BackgroundReplay<'a> {
    calls: HashMap<&'a str, usize>,
    receipts: HashMap<String, usize>,
}

impl<'a> BackgroundReplay<'a> {
    /// 【后台任务】【登记调用】按原调用 id、工具 name 和启动回执 output 记住卡片位置 index，无返回值。
    pub(super) fn register(&mut self, id: &'a str, name: &str, output: &str, index: usize) {
        if !matches!(name, "bash" | "grep" | "find" | "web_search" | "web_fetch") {
            return;
        }
        self.calls.insert(id, index);
        if let Some(task_id) = receipt_id(output) {
            self.receipts.insert(task_id.to_owned(), index);
        }
    }

    /// 【后台任务】【恢复终态】按 entry 的来源将 notice 写回 updates，缺少独立调用记录时补建工具卡，无返回值。
    pub(super) fn finish(
        &mut self,
        entry: &SessionEntry,
        notice: CompletionNotice<'_>,
        updates: &mut Vec<SessionUpdate>,
    ) {
        // 1. 【后台任务】【匹配调用】新记录按调用编号定位，旧记录只接受此前出现的后台启动回执
        let source = match &entry.prompt_source {
            Some(PromptSource::Background { call_id, name }) => {
                Some((call_id.as_str(), name.as_str()))
            }
            _ => None,
        };
        let index = match source {
            Some((id, _)) => self.calls.get(id),
            None => self.receipts.get(notice.task_id),
        };
        if let Some(SessionUpdate::ToolCall {
            name,
            status,
            output,
            raw_input,
            ..
        }) = index.and_then(|&i| updates.get_mut(i))
            && (source.is_some()
                || matches_receipt(&notice, name, raw_input.as_ref(), output.as_deref()))
        {
            *status = notice.status.acp_status().into();
            *output = Some(notice.summary());
            if let Some(args) = raw_input
                .as_mut()
                .and_then(serde_json::Value::as_object_mut)
            {
                args.insert("background".into(), true.into());
            }
            self.receipts.remove(notice.task_id);
            return;
        }

        // 2. 【后台任务】【恢复嵌套命令】旧版 Code Mode 只保存父调用，按通知节点生成稳定编号，保留父脚本的独立结果
        let (call_id, name) = match source {
            Some((id, name)) => (id.to_owned(), name),
            None => (format!("background-{}", entry.id), "bash"),
        };
        updates.push(SessionUpdate::ToolCall {
            call_id,
            name: name.into(),
            title: notice.command.into(),
            kind: infer_kind_from_tool_name(name).into(),
            status: notice.status.acp_status().into(),
            raw_input: (name == "bash")
                .then(|| serde_json::json!({"command": notice.command, "background": true})),
            output: Some(notice.summary()),
            diffs: Vec::new(),
            images: Vec::new(),
        });
    }
}

/// 【后台任务】【读取回执】只从 output 首行的命令或检索移交回执提取任务编号，忽略普通输出中的示例。
fn receipt_id(output: &str) -> Option<&str> {
    let line = output.lines().next()?;
    let (prefix, id) = line.strip_suffix("`).")?.rsplit_once(" (task_id: `")?;
    let background = matches!(
        prefix,
        "Command is running in the background" | "Running in the background"
    ) || ((prefix.starts_with("Command exceeded ")
        || prefix.starts_with("Foreground wait was interrupted "))
        && prefix.ends_with("moved to the background"));
    background.then_some(id)
}

/// 【后台任务】【核对旧记录】根据原工具 name、参数 args 和回执 output 判断是否匹配 notice，避免重启后重复使用的任务编号串联。
fn matches_receipt(
    notice: &CompletionNotice<'_>,
    name: &str,
    args: Option<&serde_json::Value>,
    output: Option<&str>,
) -> bool {
    let Some(output) = output else { return false };
    let path = output
        .lines()
        .take_while(|line| !line.is_empty())
        .find_map(|line| line.strip_prefix("log_path: "));
    if path != notice.log_path {
        return false;
    }
    name != "bash" || args.and_then(|v| v.get("command")?.as_str()) == Some(notice.command)
}
