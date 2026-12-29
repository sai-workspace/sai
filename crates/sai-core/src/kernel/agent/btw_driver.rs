//! 【内置内核】【/btw 旁路追问驱动】在完全不改写主会话树、不落盘 JSONL、
//! 不打断运行中主回合的前提下，复用当前冻结系统提示词、工具前缀与消息快照发起单轮只读流式问答：
//! 1. 共享 `(system_prompt, tools, messages)` 前缀与 `session_id` 缓存键以最大化提示词缓存命中；
//! 2. 严格禁止任何工具执行与副作用；若模型执意输出空正文伴随工具调用，自动将历史压平为纯文本并无工具重试一次；
//! 3. 拥有独立取消句柄 `btw_cancel`，关闭或新发 `/btw` 时仅中止旁路请求，零干扰主对话。

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::acp::AcpEvent;
use crate::kernel::ai::{
    ContentBlock, LlmContext, LlmMessage, StopReason, StreamDelta, StreamOptions,
};

use super::BuiltinSession;
use super::loop_runner::LoopRuntime;
use super::runtime_context::capture_frozen_system_prompt_with_options;

/// 单次 `/btw` 旁路追问的最大等待超时，避免异常上游无限挂起。
const BTW_REQUEST_TIMEOUT: Duration = Duration::from_secs(90);

/// 【内置内核】【启动 `/btw` 旁路追问】立即在独立后台协程执行单轮只读流式回答，不阻塞或修改主会话。
///
/// 参数:
/// - `runtime`: 内核共享运行时依赖
/// - `session`: 目标内置会话共享状态锁
/// - `session_id`: 当前会话 ID
/// - `btw_id`: 前端生成的旁路追问唯一序号
/// - `question`: 用户提出的旁路问题正文
pub fn spawn_btw_request(
    runtime: LoopRuntime,
    session: Arc<AsyncMutex<BuiltinSession>>,
    session_id: String,
    btw_id: u64,
    question: String,
) {
    let trimmed = question.trim().to_string();
    if trimmed.is_empty() {
        let _ = runtime.event_tx.send(AcpEvent::BtwFinished {
            btw_id,
            session_id,
            usage: None,
            error: Some("追问内容不能为空，请输入问题，例如 `/btw 这个函数为什么这样写？`".into()),
            cancelled: false,
        });
        return;
    }

    tokio::spawn(async move {
        // 1. 短暂持有会话锁，只读快照冻结提示词、历史消息、模型与工具前缀，并登记独立取消句柄
        let (model, thinking, system_prompt, tools_schema, base_messages, cancel_rx) = {
            let mut guard = session.lock().await;
            guard.cancel_pending_btw();
            let (cancel_tx, cancel_rx) = watch::channel(false);
            guard.btw_cancel = Some((btw_id, cancel_tx));

            let system_prompt = if let Some(frozen) = &guard.frozen_system_prompt {
                frozen.text.clone()
            } else {
                let direct_names = guard.tool_router.direct_names();
                let base_prompt = runtime.base_prompt();
                let instr_path = runtime.instruction_file();
                capture_frozen_system_prompt_with_options(
                    &guard.cwd,
                    &direct_names,
                    &guard.agent_shell,
                    base_prompt.as_deref(),
                    instr_path.as_deref(),
                    &guard.skill_policy,
                    guard.jev_routing_enabled,
                )
                .text
            };
            // 【内置内核】【旁路前缀】沿用主请求的标注、状态和权限过滤，客户端回放不包含这些标注
            let context = guard.model_context(&runtime, system_prompt);
            (
                guard.model.clone(),
                guard.thinking,
                context.system_prompt,
                context.tools,
                context.messages,
                cancel_rx,
            )
        };

        // 2. 复用完整上下文前缀追加旁路只读提问（最大化主会话 Prompt Cache 命中）
        let mut messages = base_messages.clone();
        messages.push(build_btw_user_message(&trimmed));

        let llm_ctx = LlmContext {
            system_prompt: system_prompt.clone(),
            messages,
            tools: tools_schema,
        };
        let stream_opts = StreamOptions {
            thinking_level: model.clamp_thinking(thinking),
            max_tokens: Some(model.max_tokens.clamp(512, 4096)),
            temperature: None,
            session_id: Some(session_id.clone()),
            cache_retention: model.cache_retention,
            api_key: None,
        };

        // 3. 发起单轮只读流式请求并实时转发正文与思考增量（完全忽略工具调用，不执行任何工具）
        let outcome = run_single_btw_stream(
            &runtime,
            &model,
            llm_ctx,
            stream_opts.clone(),
            &session_id,
            btw_id,
            cancel_rx.clone(),
        )
        .await;

        // 4. 若模型执意发起工具调用导致首轮正文为空，则压平历史为纯文本并移除工具列表兜底重试一次
        let final_outcome = match outcome {
            BtwStreamOutcome::ToolOnlyNoText if !*cancel_rx.borrow() => {
                let fallback_ctx = LlmContext {
                    system_prompt,
                    messages: build_tool_free_fallback_messages(&base_messages, &trimmed),
                    tools: Vec::new(),
                };
                let fallback_opts = StreamOptions {
                    session_id: None,
                    ..stream_opts
                };
                run_single_btw_stream(
                    &runtime,
                    &model,
                    fallback_ctx,
                    fallback_opts,
                    &session_id,
                    btw_id,
                    cancel_rx.clone(),
                )
                .await
            }
            other => other,
        };

        // 5. 仅清理匹配自身 btw_id 的取消句柄，避免误删后续新发起的旁路追问
        {
            let mut guard = session.lock().await;
            if guard
                .btw_cancel
                .as_ref()
                .is_some_and(|(id, _)| *id == btw_id)
            {
                guard.btw_cancel = None;
            }
        }

        // 6. 发送旁路追问结束事件（绝不修改 guard.tree 或主回合状态）
        match final_outcome {
            BtwStreamOutcome::Done { usage } => {
                let _ = runtime.event_tx.send(AcpEvent::BtwFinished {
                    btw_id,
                    session_id,
                    usage: Some(usage.to_turn_usage()),
                    error: None,
                    cancelled: false,
                });
            }
            BtwStreamOutcome::ToolOnlyNoText => {
                let _ = runtime.event_tx.send(AcpEvent::BtwFinished {
                    btw_id,
                    session_id,
                    usage: None,
                    error: Some("模型未直接返回文本答复（/btw 旁路模式禁止调用工具）".into()),
                    cancelled: false,
                });
            }
            BtwStreamOutcome::Cancelled => {
                let _ = runtime.event_tx.send(AcpEvent::BtwFinished {
                    btw_id,
                    session_id,
                    usage: None,
                    error: None,
                    cancelled: true,
                });
            }
            BtwStreamOutcome::Error(err) => {
                let _ = runtime.event_tx.send(AcpEvent::BtwFinished {
                    btw_id,
                    session_id,
                    usage: None,
                    error: Some(err),
                    cancelled: false,
                });
            }
        }
    });
}

/// 【内置内核】【取消 `/btw` 旁路追问】仅中止匹配会话的旁路追问任务，不影响主对话回合。
///
/// 参数:
/// - `session`: 目标内置会话共享状态锁
/// - `btw_id`: 目标旁路追问 ID（`0` 表示取消当前任意在途旁路追问）
pub async fn cancel_btw_request(session: &Arc<AsyncMutex<BuiltinSession>>, btw_id: u64) {
    let mut guard = session.lock().await;
    if btw_id == 0
        || guard
            .btw_cancel
            .as_ref()
            .is_some_and(|(id, _)| *id == btw_id)
    {
        guard.cancel_pending_btw();
    }
}

enum BtwStreamOutcome {
    Done { usage: crate::kernel::ai::LlmUsage },
    ToolOnlyNoText,
    Cancelled,
    Error(String),
}

/// 执行单次流式 LLM 调用并将文本/思考片段转发至 `AcpEvent::BtwDelta`。
async fn run_single_btw_stream(
    runtime: &LoopRuntime,
    model: &crate::kernel::ai::ModelSpec,
    context: LlmContext,
    options: StreamOptions,
    session_id: &str,
    btw_id: u64,
    cancel_rx: watch::Receiver<bool>,
) -> BtwStreamOutcome {
    let (delta_tx, mut delta_rx) = mpsc::unbounded_channel::<StreamDelta>();
    let fwd_tx = runtime.event_tx.clone();
    let fwd_sid = session_id.to_owned();
    let fwd_task = tokio::spawn(async move {
        let mut streamed_chars = 0usize;
        while let Some(delta) = delta_rx.recv().await {
            match delta {
                StreamDelta::Text(text) if !text.is_empty() => {
                    streamed_chars += text.len();
                    let _ = fwd_tx.send(AcpEvent::BtwDelta {
                        btw_id,
                        session_id: fwd_sid.clone(),
                        text,
                        is_thought: false,
                    });
                }
                StreamDelta::Thinking(text) if !text.is_empty() => {
                    let _ = fwd_tx.send(AcpEvent::BtwDelta {
                        btw_id,
                        session_id: fwd_sid.clone(),
                        text,
                        is_thought: true,
                    });
                }
                _ => {}
            }
        }
        streamed_chars
    });

    let stream_res = tokio::time::timeout(
        BTW_REQUEST_TIMEOUT,
        runtime
            .llm
            .stream(model, &context, &options, Some(delta_tx), cancel_rx.clone()),
    )
    .await;
    let streamed_chars = fwd_task.await.unwrap_or(0);

    if *cancel_rx.borrow() {
        return BtwStreamOutcome::Cancelled;
    }
    let msg = match stream_res {
        Ok(m) => m,
        Err(_) => {
            return BtwStreamOutcome::Error(format!(
                "旁路追问超时（>{}s），请稍后重试",
                BTW_REQUEST_TIMEOUT.as_secs()
            ));
        }
    };

    match msg.stop_reason {
        StopReason::Aborted => BtwStreamOutcome::Cancelled,
        StopReason::Error => BtwStreamOutcome::Error(
            msg.error_message
                .unwrap_or_else(|| "旁路追问请求失败".into()),
        ),
        _ => {
            let joined = msg.joined_text();
            if streamed_chars == 0 && !joined.trim().is_empty() {
                let _ = runtime.event_tx.send(AcpEvent::BtwDelta {
                    btw_id,
                    session_id: session_id.to_owned(),
                    text: joined.clone(),
                    is_thought: false,
                });
            }
            if streamed_chars == 0 && joined.trim().is_empty() && !msg.tool_calls().is_empty() {
                BtwStreamOutcome::ToolOnlyNoText
            } else {
                BtwStreamOutcome::Done { usage: msg.usage }
            }
        }
    }
}

/// 组装附带只读旁路约束的用户追问消息。
fn build_btw_user_message(question: &str) -> LlmMessage {
    let wrapped = format!(
        "<btw-side-question>\n\
         The user is asking a quick ephemeral side question (`/btw`) while inspecting or waiting on the main conversation.\n\
         Rules:\n\
         - Answer directly, accurately, and concisely in Markdown based ONLY on the existing conversation context above.\n\
         - Do NOT invoke any tools, do NOT propose running commands/edits unless asked, and do NOT assume this side exchange will be saved into the main thread.\n\
         - Match the user's language.\n\n\
         Question:\n{question}\n\
         </btw-side-question>"
    );
    LlmMessage::User {
        content: vec![ContentBlock::Text { text: wrapped }],
        timestamp: chrono::Utc::now().timestamp_millis(),
    }
}

/// 将含工具块的历史消息压平为纯文本对话摘要，供无工具兜底重试使用（避免 Anthropic/Gemini 协议报 400）。
fn build_tool_free_fallback_messages(history: &[LlmMessage], question: &str) -> Vec<LlmMessage> {
    let mut out = Vec::new();
    let ts = chrono::Utc::now().timestamp_millis();
    for msg in history {
        match msg {
            LlmMessage::User { content, timestamp } => {
                let text = join_text_blocks(content);
                if !text.trim().is_empty() {
                    out.push(LlmMessage::User {
                        content: vec![ContentBlock::Text { text }],
                        timestamp: *timestamp,
                    });
                }
            }
            LlmMessage::Assistant(asst) => {
                let mut parts = Vec::new();
                let txt = asst.joined_text();
                if !txt.trim().is_empty() {
                    parts.push(txt);
                }
                for (_, name, _) in asst.tool_calls() {
                    parts.push(format!("[called tool `{name}`]"));
                }
                if !parts.is_empty() {
                    let mut plain = asst.clone();
                    plain.content = vec![ContentBlock::Text {
                        text: parts.join("\n"),
                    }];
                    plain.stop_reason = StopReason::Stop;
                    out.push(LlmMessage::Assistant(plain));
                }
            }
            LlmMessage::ToolResult {
                tool_name,
                content,
                timestamp,
                ..
            } => {
                let text = join_text_blocks(content);
                let preview: String = text.chars().take(1200).collect();
                if !preview.trim().is_empty() {
                    out.push(LlmMessage::User {
                        content: vec![ContentBlock::Text {
                            text: format!("[tool `{tool_name}` output]\n{preview}"),
                        }],
                        timestamp: *timestamp,
                    });
                }
            }
        }
    }
    out.push(LlmMessage::User {
        content: vec![ContentBlock::Text {
            text: format!(
                "Side question (/btw, no tools available; answer directly from context above):\n{question}"
            ),
        }],
        timestamp: ts,
    });
    out
}

/// 提取消息内容块中的纯文本片段。
fn join_text_blocks(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}
