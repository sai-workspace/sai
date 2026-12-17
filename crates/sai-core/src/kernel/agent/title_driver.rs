//! 【内置内核】【旁路会话标题生成驱动】以完全独立的单轮旁路请求（空工具面、独立系统提示词、
//! 关闭会话缓存键与推理思考）在首轮助手回复落盘后异步命名会话，零污染主对话 KV Cache；
//! 同时提供 `/rename [新标题|--auto]` 手动命名与按近 3 轮重新概括能力，保证人工标题永不被自动结果覆盖。

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, watch};

use crate::acp::{AcpEvent, SessionUpdate};
use crate::kernel::ai::{
    CacheRetention, ContentBlock, LlmContext, LlmMessage, ModelSpec, StopReason, StreamOptions,
    ThinkingLevel,
};
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::session::title::{
    SESSION_TITLE_SYSTEM_PROMPT, build_first_exchange_title_prompt, build_recent_title_prompt,
    sanitize_generated_title,
};
use crate::kernel::session::{SessionEntryKind, SessionTitleSource};

use super::BuiltinSession;
use super::loop_runner::{LoopRuntime, persist_entry_best_effort};

/// 单次旁路标题请求的硬超时上限，防止慢节点长期挂起后台任务。
const TITLE_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// 手动 `/rename <新标题>` 允许保留的最大字符数。
const MANUAL_TITLE_MAX_CHARS: usize = 80;

/// 【内置内核】【解析标题模型】优先使用 `models.json -> title.model` 指定的独立轻量模型；
/// 未配置或未命中注册表时自动回退至当前会话激活模型。
///
/// 参数:
/// - `runtime`: 内核共享运行时依赖
/// - `session_model`: 当前会话激活模型规格
///
/// 返回:
/// - 最终用于执行标题请求的 [`ModelSpec`]
pub fn resolve_title_model(runtime: &LoopRuntime, session_model: &ModelSpec) -> ModelSpec {
    let cfg = runtime.session_title_config();
    let Some(configured_key) = cfg.model.as_deref() else {
        return session_model.clone();
    };
    let resolved = runtime
        .config
        .with_registry(|reg| reg.find_or_derive(configured_key));
    match resolved {
        Some(model) => model,
        None => session_model.clone(),
    }
}

/// 【内置内核】【首轮后触发异步自动命名】仅对主会话（非子 Worker）、开启自动命名、
/// 尚未尝试自动命名且尚无 `Auto`/`Manual` 标题的会话，在首轮产生非空助手正文后拉起独立旁路任务。
///
/// 参数:
/// - `runtime`: 内核共享运行时依赖
/// - `session`: 目标内置会话共享锁
/// - `session_id`: 目标会话 ID
pub async fn maybe_spawn_auto_title(
    runtime: LoopRuntime,
    session: Arc<AsyncMutex<BuiltinSession>>,
    session_id: String,
) {
    // 1. 跳过子 Worker 会话与已关闭自动命名的配置
    if runtime.worker_depth > 0 {
        return;
    }
    let cfg = runtime.session_title_config();
    if !cfg.auto_enabled {
        return;
    }

    // 2. 在会话锁内校验状态并构建首轮问答节选，登记取消句柄防止与手动改名产生竞态
    let (prompt_text, title_model, cancel_rx) = {
        let mut guard = session.lock().await;
        if guard.auto_title_attempted || guard.tree.has_ai_or_manual_title() {
            return;
        }
        let Some(prompt) = build_first_exchange_title_prompt(&guard.tree) else {
            return;
        };
        guard.auto_title_attempted = true;
        guard.cancel_pending_title();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        guard.title_cancel = Some(cancel_tx);
        let model = resolve_title_model(&runtime, &guard.model);
        (prompt, model, cancel_rx)
    };

    // 3. 启动后台旁路协程，自动命名失败静默保留兜底占位标题，绝不阻塞或打扰主对话
    tokio::spawn(async move {
        let generated =
            run_title_llm_request(&runtime, &title_model, prompt_text, cancel_rx.clone()).await;

        let mut guard = session.lock().await;
        guard.title_cancel = None;
        if *cancel_rx.borrow() || guard.tree.has_manual_title() {
            return;
        }
        match generated {
            Ok(title) => {
                let entry = guard.tree.append(SessionEntryKind::SessionInfo {
                    title: title.clone(),
                    source: Some(SessionTitleSource::Auto),
                });
                persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
                let has_file = guard.file_path.is_some();
                drop(guard);

                let _ = runtime.event_tx.send(AcpEvent::Update {
                    session_id,
                    update: SessionUpdate::SessionTitle(title),
                });
                if has_file && let Some(st) = &runtime.store {
                    let _ = runtime
                        .event_tx
                        .send(AcpEvent::SessionsListed(st.list(None)));
                }
            }
            Err(_err) => {
                // 自动命名静默降级为占位标题，绝不打断或噪声干扰主对话
            }
        }
    });
}

/// 【内置内核】【处理 `/rename` 斜杠命令】支持 `/rename <新标题>` 手动改名，
/// 以及 `/rename` 或 `/rename --auto` 按最近 3 轮对话显式重新生成标题。
///
/// 参数:
/// - `runtime`: 内核共享运行时依赖
/// - `session`: 目标内置会话共享锁
/// - `store`: 可选 JSONL 持久化仓库
/// - `session_id`: 当前会话 ID
/// - `arg`: `/rename` 后的参数文本
///
/// 返回:
/// - 面向用户反馈的中文执行结果文本
pub async fn handle_rename_slash(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    store: &Option<JsonlSessionStore>,
    session_id: &str,
    arg: &str,
) -> String {
    let trimmed = arg.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("--auto")
        || trimmed.eq_ignore_ascii_case("auto")
    {
        match regenerate_session_title_now(runtime, session, store, session_id).await {
            Ok((title, model_key)) => {
                format!("已使用 `{model_key}` 重新生成会话标题：`{title}`")
            }
            Err(err) => format!("重新生成会话标题失败：{err}"),
        }
    } else {
        match apply_manual_session_rename(runtime, session, store, session_id, trimmed).await {
            Ok(title) => format!("会话标题已更新为：`{title}`"),
            Err(err) => format!("修改会话标题失败：{err}"),
        }
    }
}

/// 【内置内核】【手动重命名会话】取消在途自动命名，以 `Manual` 来源写入标题并向前端广播。
/// 若会话尚未发送实质消息（未落盘），仅写入内存会话树，不提前创建空会话文件。
///
/// 参数:
/// - `runtime`: 内核共享运行时依赖
/// - `session`: 目标内置会话共享锁
/// - `store`: 可选 JSONL 持久化仓库
/// - `session_id`: 当前会话 ID
/// - `raw_title`: 用户输入的新标题
///
/// 返回:
/// - 成功返回规范化后的新标题，输入为空返回 `Err(String)`
pub async fn apply_manual_session_rename(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    store: &Option<JsonlSessionStore>,
    session_id: &str,
    raw_title: &str,
) -> Result<String, String> {
    let cleaned: String = raw_title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MANUAL_TITLE_MAX_CHARS)
        .collect();
    let title = cleaned.trim().to_string();
    if title.is_empty() {
        return Err("标题不能为空".into());
    }

    let has_file = {
        let mut guard = session.lock().await;
        guard.cancel_pending_title();
        guard.auto_title_attempted = true;
        let entry = guard.tree.append(SessionEntryKind::SessionInfo {
            title: title.clone(),
            source: Some(SessionTitleSource::Manual),
        });
        persist_entry_best_effort(store, guard.file_path.as_deref(), &entry);
        guard.file_path.is_some()
    };

    let _ = runtime.event_tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::SessionTitle(title.clone()),
    });
    if has_file && let Some(st) = store {
        let _ = runtime
            .event_tx
            .send(AcpEvent::SessionsListed(st.list(None)));
    }
    Ok(title)
}

/// 【内置内核】【立即重起会话标题】按最近 3 轮对话调用标题模型重新概括会话，
/// 成功后以 `Manual` 来源保存（防止后续被自动命名覆写），失败时返回可读错误原因。
///
/// 参数:
/// - `runtime`: 内核共享运行时依赖
/// - `session`: 目标内置会话共享锁
/// - `store`: 可选 JSONL 持久化仓库
/// - `session_id`: 当前会话 ID
///
/// 返回:
/// - 成功返回 `(新标题, 实际调用模型键)`，失败返回错误说明
pub async fn regenerate_session_title_now(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    store: &Option<JsonlSessionStore>,
    session_id: &str,
) -> Result<(String, String), String> {
    // 1. 取消在途自动命名并抽取最近 3 轮对话节选
    let (prompt_text, title_model, cancel_rx) = {
        let mut guard = session.lock().await;
        let Some(prompt) = build_recent_title_prompt(&guard.tree) else {
            return Err("当前会话尚无可供概括的对话内容".into());
        };
        guard.cancel_pending_title();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        guard.title_cancel = Some(cancel_tx);
        let model = resolve_title_model(runtime, &guard.model);
        (prompt, model, cancel_rx)
    };
    let model_key = title_model.full_key();

    // 2. 执行独立旁路模型调用并解析清洗标题
    let title = run_title_llm_request(runtime, &title_model, prompt_text, cancel_rx.clone()).await;
    {
        let mut guard = session.lock().await;
        guard.title_cancel = None;
    }
    let title = title?;
    if *cancel_rx.borrow() {
        return Err("标题生成已取消".into());
    }

    // 3. 写入 Manual 标题并同步刷新前端与会话列表
    let has_file = {
        let mut guard = session.lock().await;
        guard.auto_title_attempted = true;
        let entry = guard.tree.append(SessionEntryKind::SessionInfo {
            title: title.clone(),
            source: Some(SessionTitleSource::Manual),
        });
        persist_entry_best_effort(store, guard.file_path.as_deref(), &entry);
        guard.file_path.is_some()
    };

    let _ = runtime.event_tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::SessionTitle(title.clone()),
    });
    if has_file && let Some(st) = store {
        let _ = runtime
            .event_tx
            .send(AcpEvent::SessionsListed(st.list(None)));
    }
    Ok((title, model_key))
}

/// 格式化 `/session` 命令中展示的自动命名与标题模型摘要行。
///
/// 参数:
/// - `runtime`: 内核共享运行时依赖
/// - `session_model`: 当前会话激活模型规格
///
/// 返回:
/// - 单行中文状态描述
pub fn format_title_config_summary(runtime: &LoopRuntime, session_model: &ModelSpec) -> String {
    let cfg = runtime.session_title_config();
    let switch = if cfg.auto_enabled { "开启" } else { "关闭" };
    let model_label = match cfg.model.as_deref() {
        Some(key) => format!("`{key}`"),
        None => format!("跟随当前模型 (`{}`)", session_model.full_key()),
    };
    format!("{switch} · 标题模型：{model_label}")
}

/// 执行单次隔离的标题模型流式请求（无工具、关闭缓存键、最小思考强度、15 秒硬超时）。
async fn run_title_llm_request(
    runtime: &LoopRuntime,
    model: &ModelSpec,
    prompt_text: String,
    cancel_rx: watch::Receiver<bool>,
) -> Result<String, String> {
    let eff_thinking = model.clamp_thinking(ThinkingLevel::Off);
    let max_tokens = if model.reasoning && eff_thinking != ThinkingLevel::Off {
        1024u32.min(model.max_tokens.max(128))
    } else {
        256u32.min(model.max_tokens.max(64))
    };
    let llm_ctx = LlmContext {
        system_prompt: SESSION_TITLE_SYSTEM_PROMPT.to_string(),
        messages: vec![LlmMessage::User {
            content: vec![ContentBlock::Text { text: prompt_text }],
            timestamp: chrono::Utc::now().timestamp_millis(),
        }],
        tools: Vec::new(),
    };
    let stream_opts = StreamOptions {
        thinking_level: eff_thinking,
        max_tokens: Some(max_tokens),
        temperature: Some(0.2),
        session_id: None,
        cache_retention: CacheRetention::None,
        api_key: None,
    };

    let response = tokio::time::timeout(
        TITLE_REQUEST_TIMEOUT,
        runtime
            .llm
            .stream(model, &llm_ctx, &stream_opts, None, cancel_rx),
    )
    .await
    .map_err(|_| "标题模型请求超时（15s）".to_string())?;

    if response.stop_reason == StopReason::Aborted {
        return Err("标题生成已取消".into());
    }
    if response.stop_reason == StopReason::Error {
        return Err(response
            .error_message
            .unwrap_or_else(|| "标题模型返回错误".into()));
    }
    let raw = response.joined_text();
    sanitize_generated_title(&raw).ok_or_else(|| "标题模型未返回有效标题文本".into())
}
