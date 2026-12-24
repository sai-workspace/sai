//! 【子代理】【本地只读对话流投影】在具备本机可读日志（本地 `agy` 子会话 `transcript.jsonl`
//! 或内置 `sai` 会话 JSONL）的条件下，限量安全读取并还原为结构化 [`Transcript`]，
//! 供 GUI 切换子 Agent 视图渲染完整工作过程；无法读取时返回 `None`，绝不伪造内容。

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde_json::Value;

use crate::acp::SessionUpdate;
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::paths::{
    agy_transcript_path, canonicalize_clean, is_safe_session_id, kernel_sessions_dir,
};
use crate::transcript::Transcript;

/// 单次加载子代理本地日志的字节读取上限（4 MiB），防止超大历史日志阻塞渲染线程。
pub const SUBAGENT_TRANSCRIPT_READ_CAP: u64 = 4 * 1024 * 1024;

/// 判断指定本地 `agy` 根目录下是否存在可安全读取的子代理 `transcript.jsonl` 日志。
///
/// 参数:
/// - `root`: 已规范化的本地 `agy` 会话根目录
/// - `child_id`: 子代理会话标识
///
/// 返回:
/// - 路径校验通过且对应普通文件存在时返回 `true`
pub fn can_load_local_agy_transcript(root: &Path, child_id: &str) -> bool {
    let Some(path) = agy_transcript_path(root, child_id) else {
        return false;
    };
    canonicalize_clean(&path).ok().as_deref() == Some(path.as_path()) && path.is_file()
}

/// 判断本机内置 `sai` 会话目录中是否存在对应 `child_id` 的可读 JSONL 会话文件。
///
/// 参数:
/// - `child_id`: 子会话标识
///
/// 返回:
/// - 存在可读内置会话文件时返回 `true`
pub fn can_load_builtin_session_transcript(child_id: &str) -> bool {
    if !is_safe_session_id(child_id) {
        return false;
    }
    let store = JsonlSessionStore::new(kernel_sessions_dir());
    store.has_session_fast(child_id)
}

/// 从本地 `agy` 子代理日志文件限量读取并投影为完整 [`Transcript`]。
///
/// 参数:
/// - `root`: 已规范化的本地 `agy` 会话根目录
/// - `child_id`: 子代理会话标识
/// - `max_bytes`: 最大读取字节上限
///
/// 返回:
/// - 成功解析时返回 `Some(Transcript)`，不可读或无有效记录时返回 `None`
pub fn load_local_agy_transcript(
    root: &Path,
    child_id: &str,
    max_bytes: u64,
) -> Option<Transcript> {
    let path = agy_transcript_path(root, child_id)?;
    if canonicalize_clean(&path).ok().as_deref() != Some(path.as_path()) || !path.is_file() {
        return None;
    }
    let file = File::open(&path).ok()?;
    let mut raw = Vec::new();
    file.take(max_bytes).read_to_end(&mut raw).ok()?;

    let mut transcript = Transcript::new();
    transcript.session_id = Some(child_id.to_owned());
    let mut seen_steps: HashMap<u64, ()> = HashMap::new();
    let mut call_seq: u64 = 0;
    let mut last_call_id: Option<String> = None;

    // 1. 逐行解析本地 JSONL 轨迹，映射为用户消息、思考块、工具调用、工具输出与助手正文
    for part in raw.split(|b| *b == b'\n') {
        if part.is_empty() || part.len() > 1024 * 1024 {
            continue;
        }
        let Ok(row) = serde_json::from_slice::<Value>(part) else {
            continue;
        };
        if let Some(step) = row["step_index"].as_u64()
            && seen_steps.insert(step, ()).is_some()
        {
            continue;
        }
        let kind = row["type"].as_str().unwrap_or("");
        match kind {
            "USER_INPUT" | "USER_MESSAGE" => {
                let text = first_non_empty_str(&row, &["content", "text", "prompt", "message"]);
                if !text.is_empty() {
                    transcript.begin_turn();
                    transcript.push_user_at(
                        text.to_owned(),
                        Vec::new(),
                        row["sent_at_ms"].as_i64(),
                    );
                }
            }
            "PLANNER_RESPONSE" => {
                let thought = first_non_empty_str(&row, &["thought", "thinking", "reasoning"]);
                if !thought.is_empty() {
                    transcript.append_thought(thought);
                }
                let content = first_non_empty_str(&row, &["content", "response", "text"]);
                if !content.is_empty() {
                    transcript.append_assistant(content);
                }
                let has_calls = row["tool_calls"]
                    .as_array()
                    .is_some_and(|arr| !arr.is_empty());
                if let Some(calls) = row["tool_calls"].as_array() {
                    for call in calls {
                        call_seq += 1;
                        let name = call["name"].as_str().unwrap_or("tool").to_owned();
                        let cid = call["id"]
                            .as_str()
                            .filter(|s| !s.trim().is_empty())
                            .map(ToOwned::to_owned)
                            .unwrap_or_else(|| format!("sub-call-{call_seq}"));
                        let args = call.get("args").or_else(|| call.get("arguments")).cloned();
                        let title = format_subagent_tool_title(&name, args.as_ref());
                        let tool_kind = infer_tool_kind(&name).to_owned();
                        transcript.upsert_tool(
                            cid.clone(),
                            Some(name),
                            Some(title),
                            Some(tool_kind),
                            Some("completed".into()),
                            args,
                            None,
                            Vec::new(),
                        );
                        last_call_id = Some(cid);
                    }
                }
                let status = row["status"].as_str().unwrap_or("");
                if !has_calls && status.eq_ignore_ascii_case("DONE") {
                    let model = row["model"].as_str().unwrap_or("subagent");
                    transcript.finish_turn(model, "end_turn", None);
                }
            }
            "TOOL_RESULT" | "TOOL_RESPONSE" => {
                let cid = first_non_empty_str(&row, &["tool_call_id", "call_id", "id"]);
                let target_id = if !cid.is_empty() {
                    Some(cid.to_owned())
                } else {
                    last_call_id.clone()
                };
                if let Some(id) = target_id {
                    let output =
                        first_non_empty_str(&row, &["output", "content", "result", "text"]);
                    let is_err = row["is_error"].as_bool().unwrap_or(false)
                        || row["error"].as_str().is_some_and(|s| !s.trim().is_empty());
                    transcript.upsert_tool(
                        id,
                        None,
                        None,
                        None,
                        Some(if is_err { "failed" } else { "completed" }.into()),
                        None,
                        (!output.is_empty()).then(|| output.to_owned()),
                        Vec::new(),
                    );
                }
            }
            "SESSION_FAILED" | "CONVERSATION_FAILED" | "CANCELLED" => {
                let detail = first_non_empty_str(&row, &["error", "message", "content"]);
                let notice = if detail.is_empty() {
                    format!("子代理状态：{kind}")
                } else {
                    format!("子代理异常（{kind}）：{detail}")
                };
                transcript.push_notice(notice, true);
            }
            _ => {}
        }
    }

    (!transcript.entries.is_empty()).then_some(transcript)
}

/// 从本机内置 `sai` JSONL 会话仓库加载指定子会话并回放为完整 [`Transcript`]。
///
/// 参数:
/// - `child_id`: 内置子会话 ID
///
/// 返回:
/// - 会话存在且可回放时返回 `Some(Transcript)`
pub fn load_builtin_session_transcript(child_id: &str) -> Option<Transcript> {
    if !is_safe_session_id(child_id) {
        return None;
    }
    let store = JsonlSessionStore::new(kernel_sessions_dir());
    let (_, tree) = store.load(child_id, None).ok()?;
    let mut transcript = Transcript::new();
    transcript.session_id = Some(tree.header.id.clone());
    transcript.title = tree.explicit_title();
    for update in tree.replay_updates() {
        apply_replay_update(&mut transcript, update);
    }
    transcript.mark_loaded_turns_finished();
    (!transcript.entries.is_empty()).then_some(transcript)
}

/// 将单条历史回放 `SessionUpdate` 写入只读 `Transcript`。
fn apply_replay_update(transcript: &mut Transcript, update: SessionUpdate) {
    match update {
        SessionUpdate::UserMessageChunk {
            text, sent_at_ms, ..
        } => {
            transcript.push_user_at(text, Vec::new(), sent_at_ms);
        }
        SessionUpdate::AgentMessageChunk(text) => transcript.append_assistant(&text),
        SessionUpdate::AgentThoughtChunk(text) => transcript.append_thought(&text),
        SessionUpdate::ToolCall {
            call_id,
            name,
            title,
            kind,
            status,
            raw_input,
            output,
            diffs,
            ..
        } => {
            transcript.upsert_tool(
                call_id,
                Some(name),
                Some(title),
                Some(kind),
                Some(status),
                raw_input,
                output,
                diffs,
            );
        }
        SessionUpdate::ToolCallUpdate {
            call_id,
            name,
            title,
            kind,
            status,
            raw_input,
            output,
            diffs,
            ..
        } => {
            transcript.upsert_tool(call_id, name, title, kind, status, raw_input, output, diffs);
        }
        SessionUpdate::ToolCallOutputDelta { call_id, chunk } => {
            transcript.append_tool_output_delta(&call_id, &chunk);
        }
        SessionUpdate::ToolCallPreparing { call_id, name } => {
            transcript.mark_tool_call_preparing(&call_id, &name);
        }
        SessionUpdate::ToolCallArgumentDelta { call_id, chunk } => {
            transcript.append_tool_argument_delta(&call_id, &chunk);
        }
        SessionUpdate::RequestUsage(usage) => transcript.apply_request_usage(&usage),
        SessionUpdate::TurnMetrics(metrics) => transcript.apply_turn_metrics(metrics),
        SessionUpdate::Plan(items) => transcript.update_plan(items),
        SessionUpdate::SessionTitle(t) => transcript.title = Some(t),
        _ => {}
    }
}

fn first_non_empty_str<'a>(val: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .filter_map(|k| val.get(*k).and_then(Value::as_str).map(str::trim))
        .find(|s| !s.is_empty())
        .unwrap_or("")
}

fn format_subagent_tool_title(name: &str, args: Option<&Value>) -> String {
    let Some(v) = args else {
        return name.to_owned();
    };
    let hint = first_non_empty_str(
        v,
        &[
            "Path",
            "path",
            "file_path",
            "CommandLine",
            "command",
            "cmd",
            "query",
            "Query",
        ],
    );
    if hint.is_empty() {
        name.to_owned()
    } else {
        let short: String = hint.chars().take(72).collect();
        format!("{name} · {short}")
    }
}

fn infer_tool_kind(name: &str) -> &'static str {
    let low = name.to_ascii_lowercase();
    if low.contains("read") || low.contains("view") {
        "read"
    } else if low.contains("search") || low.contains("grep") || low.contains("find") {
        "search"
    } else if low.contains("edit") || low.contains("write") || low.contains("patch") {
        "edit"
    } else if low.contains("bash") || low.contains("command") || low.contains("exec") {
        "execute"
    } else {
        "other"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::EntryKind;

    #[test]
    fn loads_local_agy_subagent_jsonl_into_structured_transcript() {
        let root = std::env::temp_dir().join(format!(
            "sai-subagent-view-{}",
            crate::kernel::session::generate_entry_id()
        ));
        let child_id = "sub-conv-123";
        let log_dir = root.join(child_id).join(".system_generated").join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        let path = log_dir.join("transcript.jsonl");
        let content = concat!(
            "{\"step_index\":1,\"type\":\"USER_INPUT\",\"content\":\"请检索 worker 渲染逻辑\"}\n",
            "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"thought\":\"先读取 worker_detail.rs\",\"tool_calls\":[{\"id\":\"tc-1\",\"name\":\"read_file\",\"args\":{\"Path\":\"src/worker_detail.rs\"}}]}\n",
            "{\"step_index\":3,\"type\":\"TOOL_RESULT\",\"tool_call_id\":\"tc-1\",\"output\":\"fn draw() {}\"}\n",
            "{\"step_index\":4,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"model\":\"gpt-5\",\"content\":\"已完成 worker 渲染逻辑排查。\"}\n"
        );
        std::fs::write(&path, content).unwrap();

        let canon_root = canonicalize_clean(&root).unwrap();
        assert!(can_load_local_agy_transcript(&canon_root, child_id));
        let tr = load_local_agy_transcript(&canon_root, child_id, SUBAGENT_TRANSCRIPT_READ_CAP)
            .expect("应成功还原本地子代理 Transcript");
        assert!(
            tr.entries
                .iter()
                .any(|e| matches!(e.kind, EntryKind::User { .. }))
        );
        assert!(
            tr.entries
                .iter()
                .any(|e| matches!(e.kind, EntryKind::Thought { .. }))
        );
        assert!(
            tr.entries
                .iter()
                .any(|e| matches!(e.kind, EntryKind::Tool { .. }))
        );
        assert!(
            tr.entries
                .iter()
                .any(|e| matches!(e.kind, EntryKind::Assistant { .. }) && e.text.contains("已完成"))
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
