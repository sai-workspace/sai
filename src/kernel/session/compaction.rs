//! 【内置内核】【上下文压缩引擎】参考 pi 实现阈值判定、安全切分点查找（不割裂工具调用与结果）、
//! 跨轮读写文件足迹累积，以及禁用主缓存写入的独立结构化摘要生成。

use std::collections::BTreeSet;

use tokio::sync::watch;

use crate::kernel::ai::{
    CacheRetention, ContentBlock, LlmClient, LlmContext, LlmMessage, ModelSpec, StopReason,
    StreamOptions, ThinkingLevel,
};

use super::{SessionEntry, SessionEntryKind, SessionTree, estimate_message_tokens};

/// 自动与手动上下文压缩参数。
#[derive(Debug, Clone, Copy)]
pub struct CompactionSettings {
    /// 距离模型上下文窗口上限的预留安全空间（Token）
    pub reserve_tokens: u64,
    /// 压缩后优先完整保留的近期对话 Token 预算
    pub keep_recent_tokens: u64,
    /// 上下文占比达到该比例时触发自动压缩
    pub trigger_ratio: f64,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            reserve_tokens: 16_384,
            keep_recent_tokens: 20_000,
            trigger_ratio: 0.80,
        }
    }
}

/// 单次上下文压缩产出的摘要与文件足迹结果。
#[derive(Debug, Clone)]
pub struct CompactionOutput {
    pub summary: String,
    pub first_kept_entry_id: Option<String>,
    pub tokens_before: u64,
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
}

/// 判断当前上下文 Token 估算值是否达到自动压缩阈值。
///
/// 参数:
/// - `estimated_tokens`: 当前估算上下文 Token 数
/// - `context_window`: 目标模型上下文窗口大小
/// - `settings`: 压缩策略参数
///
/// 返回:
/// - 需要触发自动压缩时返回 `true`
pub fn should_auto_compact(
    estimated_tokens: u64,
    context_window: u64,
    settings: CompactionSettings,
) -> bool {
    if context_window == 0 {
        return false;
    }
    let ratio_limit = (context_window as f64 * settings.trigger_ratio) as u64;
    let reserve_limit = context_window.saturating_sub(settings.reserve_tokens);
    let threshold = ratio_limit.min(reserve_limit).max(context_window / 2);
    estimated_tokens >= threshold
}

/// 在当前路径中查找安全切分点（保证工具调用与对应工具结果不被拆散）。
///
/// 参数:
/// - `path`: 从根到当前叶节点的路径切片
/// - `keep_recent_tokens`: 尾部希望保留的 Token 预算
///
/// 返回:
/// - 切分点索引（该索引及之后的消息将被完整保留）；若无可压缩前缀则返回 `None`
pub fn find_safe_cut_index(path: &[&SessionEntry], keep_recent_tokens: u64) -> Option<usize> {
    let start_after = path
        .iter()
        .rposition(|e| matches!(e.kind, SessionEntryKind::Compaction { .. }))
        .map_or(0, |i| i + 1);

    let mut kept_tokens = 0u64;
    let mut candidate: Option<usize> = None;

    for idx in (start_after..path.len()).rev() {
        let SessionEntryKind::Message { message } = &path[idx].kind else {
            continue;
        };
        kept_tokens = kept_tokens.saturating_add(estimate_message_tokens(message));
        if kept_tokens >= keep_recent_tokens {
            // 仅允许在 User 消息边界或无前置工具调用的节点处切分
            if matches!(message, LlmMessage::User { .. }) {
                candidate = Some(idx);
                break;
            }
        }
    }

    // 若尾部总 Token 未超过保留预算，手动压缩时退化为仅保留最后一条用户回合
    let cut_idx = candidate.or_else(|| {
        (start_after..path.len())
            .rev()
            .find(|&i| matches!(path[i].kind, SessionEntryKind::Message { message: LlmMessage::User { .. } }))
    })?;

    let has_earlier_messages = path[start_after..cut_idx]
        .iter()
        .any(|e| matches!(e.kind, SessionEntryKind::Message { .. }));
    has_earlier_messages.then_some(cut_idx)
}

/// 从待压缩路径节点及上次压缩检查点中累积提取读过与改过的文件清单。
///
/// 参数:
/// - `entries`: 截止切分点的路径节点列表
///
/// 返回:
/// - `(read_only_files, modified_files)` 两个去重有序路径列表
pub fn extract_file_operations(entries: &[&SessionEntry]) -> (Vec<String>, Vec<String>) {
    let mut read_set: BTreeSet<String> = BTreeSet::new();
    let mut modified_set: BTreeSet<String> = BTreeSet::new();

    for entry in entries {
        match &entry.kind {
            SessionEntryKind::Compaction {
                read_files,
                modified_files,
                ..
            } => {
                for f in read_files {
                    read_set.insert(f.clone());
                }
                for f in modified_files {
                    modified_set.insert(f.clone());
                }
            }
            SessionEntryKind::Message {
                message: LlmMessage::Assistant(asst),
            } => {
                for (_, name, args) in asst.tool_calls() {
                    let Some(path) = args["path"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    match name.as_str() {
                        "read" => {
                            read_set.insert(path.to_string());
                        }
                        "edit" | "write" => {
                            modified_set.insert(path.to_string());
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    // 已经修改过的文件不再重复出现在只读列表中
    let read_only: Vec<String> = read_set
        .into_iter()
        .filter(|f| !modified_set.contains(f))
        .collect();
    let modified: Vec<String> = modified_set.into_iter().collect();
    (read_only, modified)
}

/// 【内置内核】【执行上下文压缩】将切分点之前的历史序列化并调用独立无缓存 LLM 生成结构化摘要。
///
/// 参数:
/// - `llm`: 模型流式调用客户端
/// - `model`: 当前会话模型规格
/// - `tree`: 当前会话树
/// - `settings`: 压缩预算配置
/// - `custom_instructions`: 用户通过 `/compact <说明>` 传入的附加关注指令
/// - `cancel`: 取消监听通道
///
/// 返回:
/// - 成功时返回 `CompactionOutput`，无需压缩或失败返回可读错误说明
pub async fn run_compaction(
    llm: &dyn LlmClient,
    model: &ModelSpec,
    tree: &SessionTree,
    settings: CompactionSettings,
    custom_instructions: Option<&str>,
    cancel: watch::Receiver<bool>,
) -> Result<CompactionOutput, String> {
    let path = tree.path_to_leaf();
    let tokens_before = tree.estimate_context_tokens();
    let Some(cut_idx) = find_safe_cut_index(&path, settings.keep_recent_tokens) else {
        return Err("当前会话历史较短，暂无需压缩".into());
    };

    // 1. 提取上一次摘要与待压缩区段文件足迹
    let prefix = &path[..cut_idx];
    let prev_summary = prefix.iter().rev().find_map(|e| match &e.kind {
        SessionEntryKind::Compaction { summary, .. } => Some(summary.as_str()),
        _ => None,
    });
    let (read_files, modified_files) = extract_file_operations(prefix);

    // 2. 将待压缩对话序列化为纯文本送入独立无缓存摘要请求
    let transcript_text = serialize_entries_for_summary(prefix);
    if transcript_text.trim().is_empty() {
        return Err("未找到可供摘要的历史对话内容".into());
    }

    let mut user_prompt = String::new();
    if let Some(prev) = prev_summary {
        user_prompt.push_str("<previous-summary>\n");
        user_prompt.push_str(prev);
        user_prompt.push_str("\n</previous-summary>\n\n");
    }
    user_prompt.push_str("<conversation>\n");
    user_prompt.push_str(&transcript_text);
    user_prompt.push_str("\n</conversation>\n\n");
    if let Some(extra) = custom_instructions.map(str::trim).filter(|s| !s.is_empty()) {
        user_prompt.push_str(&format!("Additional focus instructions: {extra}\n\n"));
    }
    user_prompt.push_str(COMPACTION_INSTRUCTIONS);

    let ctx = LlmContext {
        system_prompt: COMPACTION_SYSTEM_PROMPT.into(),
        messages: vec![LlmMessage::User {
            content: vec![ContentBlock::Text { text: user_prompt }],
            timestamp: chrono::Utc::now().timestamp_millis(),
        }],
        tools: Vec::new(),
    };
    let opts = StreamOptions {
        thinking_level: ThinkingLevel::Off,
        max_tokens: Some(4096),
        temperature: Some(0.2),
        session_id: None,
        cache_retention: CacheRetention::None,
        api_key: None,
    };

    let resp = llm.stream(model, &ctx, &opts, None, cancel).await;
    if resp.stop_reason == StopReason::Aborted {
        return Err("上下文压缩已取消".into());
    }
    if resp.stop_reason == StopReason::Error {
        return Err(resp
            .error_message
            .unwrap_or_else(|| "生成压缩摘要失败".into()));
    }
    let summary = resp.joined_text().trim().to_string();
    if summary.is_empty() {
        return Err("模型返回了空的压缩摘要".into());
    }

    let first_kept_entry_id = path.get(cut_idx).map(|e| e.id.clone());
    Ok(CompactionOutput {
        summary,
        first_kept_entry_id,
        tokens_before,
        read_files,
        modified_files,
    })
}

fn serialize_entries_for_summary(entries: &[&SessionEntry]) -> String {
    let mut lines = Vec::new();
    for entry in entries {
        let SessionEntryKind::Message { message } = &entry.kind else {
            continue;
        };
        match message {
            LlmMessage::User { content, .. } => {
                let text = join_text_blocks(content);
                if !text.is_empty() {
                    lines.push(format!("[User]: {}", clip_text(&text, 4000)));
                }
            }
            LlmMessage::Assistant(asst) => {
                let text = asst.joined_text();
                if !text.trim().is_empty() {
                    lines.push(format!("[Assistant]: {}", clip_text(&text, 4000)));
                }
                for (_, name, args) in asst.tool_calls() {
                    let arg_s = serde_json::to_string(&args).unwrap_or_default();
                    lines.push(format!("[ToolCall {name}]: {}", clip_text(&arg_s, 600)));
                }
            }
            LlmMessage::ToolResult {
                tool_name,
                content,
                is_error,
                ..
            } => {
                let text = join_text_blocks(content);
                let tag = if *is_error { "Error" } else { "Ok" };
                lines.push(format!(
                    "[ToolResult {tool_name} ({tag})]: {}",
                    clip_text(&text, 1200)
                ));
            }
        }
    }
    lines.join("\n")
}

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

fn clip_text(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push_str("...[truncated]");
    }
    out
}

const COMPACTION_SYSTEM_PROMPT: &str = "You are a precise context summarization assistant. Summarize the coding session checkpoint so another agent can seamlessly continue work without losing constraints, file paths, decisions, or remaining tasks. Never execute tools or answer the user directly.";

const COMPACTION_INSTRUCTIONS: &str = "Produce a concise structured checkpoint using these headings:\n\
## Goal\n\
## Constraints & Preferences\n\
## Progress (Done / In Progress)\n\
## Key Decisions\n\
## Next Steps\n\
## Critical Context (exact file paths, symbols, commands, error messages)";
