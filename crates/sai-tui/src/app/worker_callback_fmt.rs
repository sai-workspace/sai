//! 【Worker 编排】【异步回调与接管消息格式化】负责将单条或多条 Worker 回执
//! 组装为送达父会话的统一信封文本，并在用户曾直接接管 Worker 发言时附带近期人工消息上下文。

use super::acp_pool::PendingCallbackEntry;

/// 将近期用户直接接管该 Worker 的人工消息格式化为可读区块（为空时返回 `None`）。
///
/// 参数:
/// - `recent_user_messages`: 已脱敏与裁剪的用户接管消息列表
///
/// 返回:
/// - 非空时返回带标题的 Markdown 列表片段，为空返回 `None`
pub(super) fn format_human_takeover_block(recent_user_messages: &[String]) -> Option<String> {
    let lines: Vec<String> = recent_user_messages
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| format!("- {s}"))
        .collect();
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "[近期用户直接接管消息（用户曾直接与该 Worker 对话，请结合以下上下文理解回复变化）]\n{}",
        lines.join("\n")
    ))
}

/// 将单条或多条 Worker 回执格式化为送达父会话的统一信封文本。
///
/// 参数:
/// - `entries`: 待合并投递的回执条目切片
/// - `group`: 可选批次分组名称
///
/// 返回:
/// - 送达父会话的完整文本信封
pub(super) fn format_callback_envelope(
    entries: &[PendingCallbackEntry],
    group: Option<&str>,
) -> String {
    if entries.len() == 1 {
        let e = &entries[0];
        let mut header = format!(
            "[Worker 回复] name={} id={} acp={} model={} status={}",
            e.name, e.worker_id, e.acp_label, e.model_label, e.status_word
        );
        if let Some(ms) = e.duration_ms {
            header.push_str(&format!(" duration={ms}ms"));
        }
        if !e.changed_files.is_empty() {
            header.push_str(&format!(" changed={}", e.changed_files.join(",")));
        }
        if let Some(art) = &e.artifact_path {
            header.push_str(&format!(" artifact={art}"));
        }
        if let Some(block) = format_human_takeover_block(&e.recent_user_messages) {
            return format!("{header}\n{block}\n\n[Worker 输出]\n{}", e.body);
        }
        return format!("{header}\n{}", e.body);
    }

    let group_tag = group.map(|g| format!(" group={g}")).unwrap_or_default();
    let mut out = format!("[Worker 汇总] count={}{group_tag}", entries.len());
    for e in entries {
        out.push_str(&format!(
            "\n\n--- {} ({}) [acp={} model={} status={}",
            e.name, e.worker_id, e.acp_label, e.model_label, e.status_word
        ));
        if let Some(ms) = e.duration_ms {
            out.push_str(&format!(" duration={ms}ms"));
        }
        if !e.changed_files.is_empty() {
            out.push_str(&format!(" changed={}", e.changed_files.join(",")));
        }
        if let Some(art) = &e.artifact_path {
            out.push_str(&format!(" artifact={art}"));
        }
        out.push_str("] ---\n");
        if let Some(block) = format_human_takeover_block(&e.recent_user_messages) {
            out.push_str(&block);
            out.push_str("\n\n[Worker 输出]\n");
        }
        out.push_str(&e.body);
    }
    out
}
