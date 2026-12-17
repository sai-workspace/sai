//! 【Personal Agent】【常驻 Bot 交互提问桥接】管理常驻 `BotActor` 执行 `ask_user` 时的挂起提问槽位、
//! 断连/取消自动清理守卫，以及来自微信等文本通道的自然语言回复映射。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use sai_core::acp::{ElicitationFieldKind, ElicitationRequest};
use sai_core::kernel::tools::ElicitationAnswer;
use sai_core::kernel::tools::im::CONFIRM_SEND_FILE;

use crate::hub::SessionHub;
use crate::hub::bridge::stable_request_id;

pub(super) const CONFIRM_TOOL: &str = "confirm_bot_tool";

/// 【个人助手】【审批摘要】接收工具标题和原始参数，返回完整内容，避免重复展示 Bash 命令的截断预览。
pub(super) fn approval_message(title: &str, input: Option<Value>) -> String {
    let Some(mut args) = input else {
        return title.to_owned();
    };
    if title.starts_with("bash: ")
        && let Some(fields) = args.as_object_mut()
        && fields.get("command").is_some_and(Value::is_string)
        && let Some(Value::String(command)) = fields.remove("command")
    {
        if fields.is_empty() {
            return format!("Bash\n{command}");
        }
        return format!("Bash\n{command}\n\n{args}");
    }
    format!("{title}\n{args}")
}

/// 【个人助手】【执行审批】将请求转换为一次性确认表单，展示完整参数并默认拒绝。
pub(super) fn permission_form(req: sai_core::acp::PermissionRequest) -> ElicitationRequest {
    let key = format!("bot_permission_{}", crate::auth::mac::random_secret(16));
    review_form(
        key,
        req.session_id,
        approval_message(&req.title, req.raw_input),
    )
}

/// 【个人助手】【授权表单】接收稳定编号、会话和完整摘要，返回默认拒绝的单次确认表单。
pub(super) fn review_form(key: String, session_id: String, message: String) -> ElicitationRequest {
    ElicitationRequest {
        rpc_id: Value::String(key.clone()),
        session_id,
        elicitation_id: key,
        mode: "form".into(),
        message,
        url: None,
        fields: vec![sai_core::acp::ElicitationField {
            key: CONFIRM_TOOL.into(),
            title: "允许本次操作吗？".into(),
            description: String::new(),
            required: true,
            kind: ElicitationFieldKind::Boolean { default: false },
            other_key: None,
            other_title: String::new(),
        }],
    }
}

/// 【个人助手】【识别外发审批】检查提问 `req` 的字段，返回是否为文件发送确认。
pub(super) fn is_file_confirmation(req: &ElicitationRequest) -> bool {
    req.fields
        .iter()
        .any(|field| field.key == CONFIRM_SEND_FILE)
}

/// 等待前端表单或外部渠道答复的单条挂起 `ask_user` 记录。
struct PendingBotElicitation {
    request_id: String,
    req: ElicitationRequest,
    tx: oneshot::Sender<ElicitationAnswer>,
}

/// 线程安全的常驻 Bot 挂起提问存储表（供 `BotActorHost` 登记与 `BotActorLoopState` 回填）。
#[derive(Clone, Default)]
pub(super) struct PendingBotElicitationStore {
    inner: Arc<Mutex<HashMap<String, PendingBotElicitation>>>,
}

impl PendingBotElicitationStore {
    /// 登记一条新的 `ElicitationRequest` 并返回稳定的 `request_id` 与结果接收端。
    ///
    /// 参数:
    /// - `req`: 标准化后的提问请求
    ///
    /// 返回:
    /// - `(request_id, rx)`，供事件广播与异步等待答复使用
    pub(super) fn register(
        &self,
        req: ElicitationRequest,
    ) -> (String, oneshot::Receiver<ElicitationAnswer>) {
        let request_id = stable_request_id(&req.rpc_id, &req.elicitation_id);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut guard) = self.inner.lock() {
            guard.insert(
                request_id.clone(),
                PendingBotElicitation {
                    request_id: request_id.clone(),
                    req,
                    tx,
                },
            );
        }
        (request_id, rx)
    }

    /// 消费并回填指定 `request_id` 的用户答复（支持按 `request_id`、`elicitation_id` 或唯一挂起项回退匹配）。
    ///
    /// 参数:
    /// - `request_id`: 客户端回传的请求标识
    /// - `answer`: 用户提交或取消的答复载荷
    ///
    /// 返回:
    /// - 命中并投递成功时返回实际消费的 `request_id`
    pub(super) fn resolve(&self, request_id: &str, answer: ElicitationAnswer) -> Option<String> {
        let pending = {
            let mut guard = self.inner.lock().ok()?;
            if let Some(item) = guard.remove(request_id) {
                Some(item)
            } else if let Some(key) = guard
                .iter()
                .find(|(_, v)| v.req.elicitation_id == request_id)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&key)
            } else if guard.len() == 1 {
                let (key, item) = guard.iter().next()?;
                if is_file_confirmation(&item.req)
                    || item.req.fields.iter().any(|f| f.key == CONFIRM_TOOL)
                {
                    return None;
                }
                let only_key = key.clone();
                guard.remove(&only_key)
            } else {
                None
            }
        }?;
        let resolved_id = pending.request_id;
        let _ = pending.tx.send(answer);
        Some(resolved_id)
    }

    /// 【个人助手】【撤销外发审批】切换接收人后取消文件确认，通过 `hub` 关闭会话 `session_id` 的相应表单，无返回值。
    pub(super) fn cancel_file_confirmation(&self, hub: &SessionHub, session_id: &str) {
        let pending = self.inner.lock().ok().and_then(|mut guard| {
            let key = guard
                .iter()
                .find(|(_, item)| is_file_confirmation(&item.req))?
                .0
                .clone();
            guard.remove(&key)
        });
        if let Some(item) = pending {
            hub.mark_desktop_decision_resolved(session_id, &item.request_id, true);
            let _ = item.tx.send(ElicitationAnswer {
                action: "cancel".into(),
                content: None,
            });
        }
    }

    /// 当等待中的工具 Future 被取消时，移除尚未消费的挂起条目。
    ///
    /// 参数:
    /// - `request_id`: 待清理的请求标识
    pub(super) fn remove_stale(&self, request_id: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.remove(request_id);
        }
    }

    /// 取消当前所有挂起中的提问（用于用户中止本轮或 Bot 关闭场景）。
    ///
    /// 返回:
    /// - 被取消的全部 `request_id` 列表，供调用方同步广播 `ElicitationResolved`
    pub(super) fn cancel_all(&self) -> Vec<String> {
        let drained: Vec<PendingBotElicitation> = self
            .inner
            .lock()
            .map(|mut g| g.drain().map(|(_, v)| v).collect())
            .unwrap_or_default();
        let mut ids = Vec::with_capacity(drained.len());
        for item in drained {
            ids.push(item.request_id);
            let _ = item.tx.send(ElicitationAnswer {
                action: "cancel".to_owned(),
                content: None,
            });
        }
        ids
    }

    /// 消费来自 `SessionHub` 的客户端提问回复并同步广播 `ElicitationResolved`。
    pub(super) fn resolve_in_hub(
        &self,
        hub: &SessionHub,
        session_id: &str,
        request_id: &str,
        action: String,
        content: Option<Value>,
    ) {
        let answer = ElicitationAnswer { action, content };
        if let Some(resolved_id) = self.resolve(request_id, answer) {
            hub.mark_desktop_decision_resolved(session_id, &resolved_id, true);
            if resolved_id != request_id {
                hub.mark_desktop_decision_resolved(session_id, request_id, true);
            }
        } else {
            hub.mark_desktop_decision_resolved(session_id, request_id, true);
        }
    }

    /// 取消当前所有挂起中的提问并同步通知 `SessionHub` 关闭各附着端抽屉。
    pub(super) fn cancel_all_in_hub(&self, hub: &SessionHub, session_id: &str) {
        for req_id in self.cancel_all() {
            hub.mark_desktop_decision_resolved(session_id, &req_id, true);
        }
    }

    /// 返回当前挂起待答的提问数量。
    pub(super) fn len(&self) -> usize {
        self.inner.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// 当仅存在唯一一条挂起提问且收到外部 IM 文本回复时，将自然语言直接映射为结构化答复并解锁工具。
    ///
    /// 参数:
    /// - `text`: 外部通道收到的用户文本
    ///
    /// 返回:
    /// - 成功解析并解锁时返回 `Some((request_id, 是否取消))`
    pub(super) fn try_resolve_natural_reply(&self, text: &str) -> Option<(String, bool)> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let pending = {
            let mut guard = self.inner.lock().ok()?;
            if guard.len() != 1 {
                return None;
            }
            let only_key = guard.keys().next().cloned()?;
            // 【个人助手】【执行审批】非明确答复保留为新的用户输入
            if guard
                .get(&only_key)?
                .req
                .fields
                .iter()
                .any(|f| f.key == CONFIRM_TOOL)
                && !matches!(
                    trimmed.to_ascii_lowercase().as_str(),
                    "1" | "2"
                        | "是"
                        | "否"
                        | "同意"
                        | "不同意"
                        | "拒绝"
                        | "取消"
                        | "yes"
                        | "no"
                        | "cancel"
                )
            {
                return None;
            }
            guard.remove(&only_key)?
        };
        let resolved_id = pending.request_id.clone();
        let lower = trimmed.to_ascii_lowercase();
        let is_cancel = matches!(
            lower.as_str(),
            "取消" | "算了" | "不答了" | "cancel" | "decline" | "skip"
        );
        let answer = if is_cancel {
            ElicitationAnswer {
                action: "cancel".to_owned(),
                content: None,
            }
        } else {
            ElicitationAnswer {
                action: "accept".to_owned(),
                content: Some(map_natural_text_to_content(&pending.req, trimmed)),
            }
        };
        let _ = pending.tx.send(answer);
        Some((resolved_id, is_cancel))
    }
}

/// 等待用户答复期间的 RAII 守卫：若回合被中途取消导致 Future 被 Drop，自动清理挂起项并通知前端关闭抽屉。
pub(super) struct ElicitationWaitGuard {
    store: PendingBotElicitationStore,
    hub: Arc<SessionHub>,
    session_id: String,
    request_id: String,
    armed: bool,
}

impl ElicitationWaitGuard {
    /// 创建已布防的清理守卫。
    pub(super) fn new(
        store: PendingBotElicitationStore,
        hub: Arc<SessionHub>,
        session_id: String,
        request_id: String,
    ) -> Self {
        Self {
            store,
            hub,
            session_id,
            request_id,
            armed: true,
        }
    }

    /// 正常收到答复后解除守卫。
    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ElicitationWaitGuard {
    fn drop(&mut self) {
        if self.armed {
            self.store.remove_stale(&self.request_id);
            self.hub
                .mark_desktop_decision_resolved(&self.session_id, &self.request_id, true);
        }
    }
}

/// 将 `ElicitationRequest` 格式化为简洁可读的纯文本提问卡片（供微信等文本通道直推）。
///
/// 参数:
/// - `bot_id`: 发起提问的 Bot ID
/// - `req`: 提问表单请求
///
/// 返回:
/// - 可直接发送给 IM 用户的多行纯文本
pub(super) fn format_elicitation_im_card(bot_id: &str, req: &ElicitationRequest) -> String {
    let mut lines = vec![format!("[Bot:{bot_id} · 需要你确认]")];
    let msg = req.message.trim();
    if !msg.is_empty() && req.fields.first().is_none_or(|f| f.title.trim() != msg) {
        lines.push(msg.to_owned());
    }
    for (idx, field) in req.fields.iter().enumerate() {
        if req.fields.len() > 1 {
            lines.push(format!("{}. {}", idx + 1, field.title.trim()));
        } else {
            lines.push(field.title.trim().to_owned());
        }
        match &field.kind {
            ElicitationFieldKind::SingleSelect(opts)
            | ElicitationFieldKind::MultiSelect { options: opts, .. } => {
                for (oi, opt) in opts.iter().enumerate() {
                    lines.push(format!("   {}) {}", oi + 1, opt.label));
                }
            }
            ElicitationFieldKind::Boolean { .. } => {
                lines.push("   1) 是  2) 否".to_owned());
            }
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. } => {}
        }
    }
    lines.push("直接回复选项编号或文字作答，回复「取消」放弃。".to_owned());
    lines.join("\n")
}

/// 将文本通道收到的自由回复按题型映射为 `ask_user` 可识别的 JSON 对象。
fn map_natural_text_to_content(req: &ElicitationRequest, text: &str) -> Value {
    let mut map = Map::new();
    let Some(first) = req.fields.first() else {
        map.insert("answer".into(), Value::String(text.to_owned()));
        return Value::Object(map);
    };
    match &first.kind {
        ElicitationFieldKind::SingleSelect(opts) => {
            if let Some(opt) = match_single_option(opts, text) {
                map.insert(first.key.clone(), Value::String(opt.value.clone()));
            } else if let Some(other_key) = &first.other_key {
                map.insert(other_key.clone(), Value::String(text.to_owned()));
            } else {
                map.insert(first.key.clone(), Value::String(text.to_owned()));
            }
        }
        ElicitationFieldKind::MultiSelect { options, .. } => {
            let mut picked = Vec::new();
            for token in text
                .split([',', '，', '、', ' '])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(opt) = match_single_option(options, token)
                    && !picked.iter().any(|v| v == &opt.value)
                {
                    picked.push(opt.value.clone());
                }
            }
            if !picked.is_empty() {
                map.insert(
                    first.key.clone(),
                    Value::Array(picked.into_iter().map(Value::String).collect()),
                );
            } else if let Some(other_key) = &first.other_key {
                map.insert(other_key.clone(), Value::String(text.to_owned()));
                map.insert(first.key.clone(), Value::Array(Vec::new()));
            } else {
                map.insert(first.key.clone(), json!([text]));
            }
        }
        ElicitationFieldKind::Boolean { default } => {
            let lower = text.to_ascii_lowercase();
            let b = match lower.as_str() {
                "1" | "是" | "好" | "同意" | "yes" | "y" | "true" => true,
                "2" | "否" | "不" | "不同意" | "no" | "n" | "false" => false,
                _ => *default,
            };
            map.insert(first.key.clone(), Value::Bool(b));
        }
        ElicitationFieldKind::Number { integer, .. } => {
            let val = if *integer {
                text.parse::<i64>()
                    .map(Value::from)
                    .unwrap_or_else(|_| Value::String(text.to_owned()))
            } else {
                text.parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map(Value::Number)
                    .unwrap_or_else(|| Value::String(text.to_owned()))
            };
            map.insert(first.key.clone(), val);
        }
        ElicitationFieldKind::Text { .. } => {
            map.insert(first.key.clone(), Value::String(text.to_owned()));
        }
    }
    Value::Object(map)
}

/// 支持按 1-based 编号或文案精确匹配单个选项。
fn match_single_option<'a>(
    opts: &'a [sai_core::acp::ElicitationOption],
    text: &str,
) -> Option<&'a sai_core::acp::ElicitationOption> {
    if let Ok(num) = text.parse::<usize>()
        && num >= 1
        && num <= opts.len()
    {
        return opts.get(num - 1);
    }
    opts.iter()
        .find(|o| o.label.eq_ignore_ascii_case(text) || o.value.eq_ignore_ascii_case(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【个人助手】【审批摘要】无参数，验证多行命令完整显示一次，附加参数及其他工具的输入均保留。
    #[test]
    fn command_approval_preserves_the_full_input_once() {
        let command = "printf 'one'\nprintf 'two'";
        let args = json!({"command":command, "timeout":45});
        let text = approval_message("bash: printf…", Some(args));
        assert_eq!(text, format!("Bash\n{command}\n\n{{\"timeout\":45}}"));
        assert_eq!(
            approval_message("bash: pwd", Some(json!({"command":"pwd"}))),
            "Bash\npwd"
        );
        assert_eq!(
            approval_message("write: file", Some(json!({"path":"file"}))),
            "write: file\n{\"path\":\"file\"}"
        );
    }
}
