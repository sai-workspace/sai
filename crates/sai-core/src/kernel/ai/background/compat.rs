//! 【后台任务】【协议兼容】只对明确拒绝中途系统消息的网关回退一次，不改变会话记录或全局提示。

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use super::Wakeup;
use crate::kernel::ai::{AssistantMessage, LlmContext, LlmMessage, ModelSpec, StopReason, WireApi};

/// 【后台任务】【能力范围】按模型和实际路由区分网关，避免同名模型相互影响。
#[derive(PartialEq, Eq, Hash)]
pub(crate) struct Route {
    api: WireApi,
    endpoint: String,
    provider: String,
    model: String,
    role: &'static str,
}

/// 【后台任务】【兼容记录】仅在当前客户端及其副本间共享已验证的回退结果。
#[derive(Clone, Default)]
pub(crate) struct Compatibility(Arc<Mutex<HashSet<Route>>>);

impl Compatibility {
    /// 【后台任务】【选择角色】依据 model 和请求副本 context 应用已知回退，返回仍需检查拒绝响应的路由。
    pub(crate) fn prepare(&self, model: &ModelSpec, context: &mut LlmContext) -> Option<Route> {
        // 1. 【后台任务】【协议范围】只有 OpenAI 两种协议会在消息序列中插入系统通知
        let role = match model.api {
            WireApi::OpenAiCompletions => super::chat_role(model),
            WireApi::OpenAiResponses => "system",
            WireApi::AnthropicMessages | WireApi::GoogleGenerativeAi => return None,
        };
        if !context.messages.iter().any(|msg| {
            matches!(msg, LlmMessage::User { content, .. } if Wakeup::parse(content).is_some())
        }) {
            return None;
        }
        // 2. 【后台任务】【历史兼容】命中已验证的路由时直接沿用原始正文，不再探测
        let route = Route {
            api: model.api,
            endpoint: model.base_url.trim_end_matches('/').to_owned(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            role,
        };
        if self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&route)
        {
            use_user_role(context);
            return None;
        }
        Some(route)
    }

    /// 【后台任务】【记录兼容】仅当回退响应 reply 成功时记住 route，无返回值。
    pub(crate) fn remember(&self, route: Route, reply: &AssistantMessage) {
        if !matches!(reply.stop_reason, StopReason::Error | StopReason::Aborted) {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(route);
        }
    }
}

impl Route {
    /// 【后台任务】【判定拒绝】检查 reply 是否在生成内容前明确拒绝了本次系统角色，返回是否允许重发。
    pub(crate) fn rejected(&self, reply: &AssistantMessage) -> bool {
        if reply.stop_reason != StopReason::Error
            || !reply.content.is_empty()
            || reply.usage.total_tokens != 0
        {
            return false;
        }
        let Some(error) = reply.error_message.as_deref() else {
            return false;
        };
        // 1. 【后台任务】【错误范围】保留原有网络、鉴权与限流处理，流式接口也可能在首个事件返回校验错误
        let detail = match error.strip_prefix("HTTP ") {
            Some(http) => match http.split_once(": ") {
                Some(("400" | "422", detail)) => detail,
                _ => return false,
            },
            None if error.starts_with("网络请求失败") || error.starts_with("读取流式响应失败") =>
            {
                return false;
            }
            None => error,
        };
        // 2. 【后台任务】【角色限制】只接受角色或位置限制，不因系统提示长度、工具参数等校验失败而重发
        rejects_role(detail, self.role)
    }
}

/// 【后台任务】【角色限制】判断 detail 是否直接拒绝 role、其位置或数量，排除不支持某种消息内容的错误。
fn rejects_role(detail: &str, role: &str) -> bool {
    let detail = detail
        .to_ascii_lowercase()
        .replace(['\'', '"', '`'], "")
        .replace([':', '='], " ");
    let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    // 1. 【后台任务】【字段错误】只识别直接拒绝指定角色的报错，忽略其他角色错误中的可选值列表
    if [
        "unsupported role",
        "invalid role",
        "unexpected role",
        "role does not support",
        "unsupported message role",
        "role is not supported",
        "不支持角色",
    ]
    .iter()
    .any(|prefix| detail.contains(&format!("{prefix} {role}")))
    {
        return true;
    }
    // 2. 【后台任务】【角色和位置】限制词必须直接修饰消息或角色，不能仅凭两者出现在同一错误中判断
    [" message", " role", " 消息", " 角色", "消息", "角色"]
        .iter()
        .map(|suffix| format!("{role}{suffix}"))
        .chain([format!("role {role}")])
        .any(|subject| {
            detail.match_indices(&subject).any(|(index, _)| {
                let before = detail[..index].trim_end();
                let after = detail[index + subject.len()..]
                    .trim_start_matches('s')
                    .trim_start();
                if after.starts_with(['中', '的']) || after.starts_with("content") {
                    return false;
                }
                [
                    "only one",
                    "only a single",
                    "at most one",
                    "unsupported",
                    "does not support",
                    "不支持",
                    "只允许一条",
                ]
                .iter()
                .any(|prefix| before.ends_with(prefix))
                    || restricted_role_suffix(after)
            })
        })
}

/// 【后台任务】【位置限制】判断角色后的 after 是否限制角色本身或要求放在首位，返回是否应回退。
fn restricted_role_suffix(after: &str) -> bool {
    let constraint = after
        .strip_prefix("is ")
        .or_else(|| after.strip_prefix("are "))
        .unwrap_or(after);
    if [
        "not supported",
        "unsupported",
        "not allowed",
        "not permitted",
        "must come first",
        "只能出现在开头",
        "只能位于开头",
        "必须位于开头",
        "必须是第一条",
    ]
    .iter()
    .any(|prefix| constraint.starts_with(prefix))
    {
        return true;
    }
    [
        "only allowed ",
        "only supported ",
        "must be ",
        "should be ",
        "can only be ",
        "only ",
    ]
    .iter()
    .filter_map(|prefix| constraint.strip_prefix(prefix))
    .any(|position| {
        [
            "first",
            "the first",
            "at the beginning",
            "at the start",
            "at position 0",
            "at index 0",
            "as the first",
        ]
        .iter()
        .any(|prefix| position.starts_with(prefix))
    })
}

/// 【后台任务】【原文回退】从请求副本 context 移除后台标记，按原位置发送完整旧版通知，无返回值。
pub(crate) fn use_user_role(context: &mut LlmContext) {
    for msg in &mut context.messages {
        if let LlmMessage::User { content, .. } = msg
            && Wakeup::parse(content).is_some()
        {
            content.pop();
        }
    }
}

/// 【后台任务】【限制措辞】检查常见中英文网关的角色、位置和内容限制，无参数和返回值。
#[test]
fn role_constraints_are_distinct_from_content_errors() {
    for detail in [
        "System messages are only supported at the beginning of a conversation",
        "System message should be the first message",
        "System message must be at position 0",
        "Only a single system message is allowed",
        "Unsupported role:system",
        "Unexpected role 'system'. The Messages API accepts a top-level system parameter.",
        "messages[2].role does not support 'system' with this model",
        "system 消息只能出现在开头",
        "不支持 system 角色",
    ] {
        assert!(rejects_role(detail, "system"), "{detail}");
    }
    for detail in [
        "system 消息不支持图片",
        "不支持 system 消息中的图片",
        "system 消息只能包含文本",
        "System message can only be a string",
        "System message content is not supported",
        "Invalid role: assistant. Supported roles: user, system",
        "Unsupported role: developer",
    ] {
        assert!(!rejects_role(detail, "system"), "{detail}");
    }
}
