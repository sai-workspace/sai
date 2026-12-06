//! 【Worker 编排】【Artifact 外置与协作审计】将 Worker 每轮完整输出与结构化元数据自动落盘，
//! 正文超长时仅向父会话回传元信息、摘要与 Artifact 路径，并追加记录协作树事件时间线。

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// 直接内联回传给父会话的最大正文字符数；超出时转为“摘要 + Artifact 路径”模式防撑爆上下文。
pub const INLINE_REPLY_CHAR_LIMIT: usize = 1200;
const SUMMARY_PREVIEW_CHARS: usize = 420;

/// 落盘到 `meta.json` 的单轮 Worker 结构化结果契约。
#[derive(Debug, Clone, Serialize)]
pub struct WorkerTurnArtifactMeta {
    pub run_id: String,
    pub worker_id: String,
    pub name: String,
    pub turn: usize,
    pub acp: String,
    pub model: String,
    pub role: Option<String>,
    pub group: Option<String>,
    pub exit_reason: String,
    pub duration_ms: u64,
    pub tool_calls_count: usize,
    pub changed_files: Vec<String>,
    pub diff_stat: Option<String>,
    pub worktree_branch: Option<String>,
    pub reply_chars: usize,
    pub created_at: String,
}

/// 写入协作树 `timeline.jsonl` 的单条审计事件。
#[derive(Debug, Clone, Serialize)]
pub struct WorkerTimelineEvent {
    pub ts: String,
    pub run_id: String,
    pub event: String,
    pub worker_id: String,
    pub name: String,
    pub parent_session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// 生成一次 TUI 运行期唯一的协作树 `run_id`。
///
/// 返回:
/// - 形如 `20261204-213000-a1b2` 的短 ID
pub fn new_run_id() -> String {
    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let rand_part: u16 = rand::random();
    format!("{ts}-{rand_part:04x}")
}

/// 【Worker 编排】【保存单轮 Artifact】将完整正文写入 `turn-<n>.md` 并保存同级 `meta.json`。
///
/// 参数:
/// - `runs_root`: Artifact 根目录
/// - `meta`: 结构化轮次元数据
/// - `full_reply`: Worker 本轮完整正文
///
/// 返回:
/// - 成功时返回正文文件绝对路径 `turn-<n>.md`
pub fn save_turn_artifact(
    runs_root: &Path,
    meta: &WorkerTurnArtifactMeta,
    full_reply: &str,
) -> Option<PathBuf> {
    let dir = runs_root.join(&meta.run_id).join(&meta.worker_id);
    std::fs::create_dir_all(&dir).ok()?;

    // 1. 写入完整 Markdown 输出
    let reply_path = dir.join(format!("turn-{}.md", meta.turn.max(1)));
    std::fs::write(&reply_path, full_reply).ok()?;

    // 2. 写入同级结构化元数据 JSON
    let meta_path = dir.join(format!("turn-{}.meta.json", meta.turn.max(1)));
    if let Ok(json_text) = serde_json::to_string_pretty(meta) {
        let _ = std::fs::write(&meta_path, json_text);
    }

    Some(reply_path)
}

/// 【Worker 编排】【追加协作树时间线】向 `<runs_root>/<run_id>/timeline.jsonl` 追加单行审计事件。
///
/// 参数:
/// - `runs_root`: Artifact 根目录
/// - `event`: 审计事件对象
pub fn append_timeline_event(runs_root: &Path, event: &WorkerTimelineEvent) {
    let dir = runs_root.join(&event.run_id);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("timeline.jsonl");
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    if let Ok(line) = serde_json::to_string(event) {
        let _ = writeln!(file, "{line}");
    }
}

/// 【Worker 编排】【生成上下文友好回传正文】正文未超阈值时原样返回；超长时截断为简短摘要并附 Artifact 路径。
///
/// 参数:
/// - `full_reply`: Worker 完整输出正文
/// - `artifact_path`: 已落盘的 Artifact 文件路径（可选）
///
/// 返回:
/// - 适合直接注入父会话上下文的正文文本
pub fn format_compact_reply(full_reply: &str, artifact_path: Option<&Path>) -> String {
    let trimmed = full_reply.trim();
    let total_chars = trimmed.chars().count();
    if total_chars <= INLINE_REPLY_CHAR_LIMIT {
        return trimmed.to_string();
    }
    let preview: String = trimmed.chars().take(SUMMARY_PREVIEW_CHARS).collect();
    match artifact_path {
        Some(path) => format!(
            "{preview}\n...\n[正文共 {total_chars} 字，已折叠以保护主会话上下文；完整产物: {}]",
            path.display()
        ),
        None => format!("{preview}\n...\n[正文共 {total_chars} 字，已截断]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_turn_artifact_timeline_and_compacts_long_reply() {
        let dir = std::env::temp_dir().join(format!(
            "agy_tui_art_test_{}_{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        let long_body = "架构评审详细内容。".repeat(200);
        let meta = WorkerTurnArtifactMeta {
            run_id: "run-1".into(),
            worker_id: "w-1".into(),
            name: "architect".into(),
            turn: 1,
            acp: "agy".into(),
            model: "Gemini".into(),
            role: Some("reviewer".into()),
            group: Some("batch-1".into()),
            exit_reason: "completed".into(),
            duration_ms: 1234,
            tool_calls_count: 3,
            changed_files: vec!["src/main.rs".into()],
            diff_stat: Some("1 file changed".into()),
            worktree_branch: None,
            reply_chars: long_body.chars().count(),
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        let path = save_turn_artifact(&dir, &meta, &long_body).unwrap();
        assert!(path.is_file());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), long_body);

        let compact = format_compact_reply(&long_body, Some(&path));
        assert!(compact.contains("完整产物:"));
        assert!(compact.chars().count() < long_body.chars().count());

        append_timeline_event(
            &dir,
            &WorkerTimelineEvent {
                ts: chrono::Utc::now().to_rfc3339(),
                run_id: "run-1".into(),
                event: "turn_finished".into(),
                worker_id: "w-1".into(),
                name: "architect".into(),
                parent_session_id: "s-parent".into(),
                group: Some("batch-1".into()),
                role: Some("reviewer".into()),
                duration_ms: Some(1234),
                exit_reason: Some("completed".into()),
                detail: None,
            },
        );
        let tl = std::fs::read_to_string(dir.join("run-1").join("timeline.jsonl")).unwrap();
        assert!(tl.contains("turn_finished"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
