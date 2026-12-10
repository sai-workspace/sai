//! 子代理协议状态、日志增量游标与会话隔离测试。

use super::*;
use serde_json::json;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
struct Logs(PathBuf);

impl Logs {
    /// 创建当前测试专用的空日志根目录并返回清理守卫。
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "agy-tui-agents-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(crate::paths::canonicalize_clean(&path).unwrap())
    }

    /// 向 `id` 对应的模拟日志追加原始字节 `text`。
    fn append(&self, id: &str, text: &str) {
        let file = crate::paths::agy_transcript_path(&self.0, id).unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }
}

impl Drop for Logs {
    /// 移除本测试创建的临时目录。
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 按 `entry`、`args`、`output` 和 `status` 构造一个 ACP 启动快照。
fn tool<'a>(entry: u64, args: &'a Value, output: &'a str, status: &'a str) -> ToolSnapshot<'a> {
    ToolSnapshot {
        entry_id: entry,
        name: "invoke_subagent",
        title: "invoke_subagent",
        status,
        raw_input: Some(args),
        output,
    }
}

/// 模拟下一次节拍，读取当前 `root` 对应的父子日志。
fn refresh(tracker: &mut Tracker, root: &Path) {
    tracker.enable_local(root.to_path_buf());
    tracker.last_poll = None;
    tracker.poll(Some("parent"));
}

/// 验证启动完成与子任务完成不同，且增量读取不会重复统计或提前处理半行。
#[test]
fn launcher_and_child_have_independent_lifetimes() {
    let logs = Logs::new();
    let mut tracker = Tracker::default();
    let args = json!({"Role":"校对","Model":"预设模型"});
    tracker.update(tool(1, &args, "", "in_progress"));
    tracker.update(tool(
        1,
        &args,
        "Created:\n{\"conversationId\":\"child\"}\nend",
        "completed",
    ));
    assert_eq!(tracker.agents.len(), 1);
    assert_eq!(tracker.agents[0].phase, Phase::Launched);
    assert!(!tracker.watching());
    logs.append("child", "not-json\n{\"type\":\"PLANNER_RESPONSE\",\"model\":\"实际模型\",\"output_tokens\":7,\"status\":\"DONE\",\"tool_calls\":[{\"name\":\"read\"}]}\n{\"type\":");
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].phase, Phase::Running);
    assert_eq!(tracker.agents[0].current_tool, "read");
    assert_eq!(tracker.agents[0].observed_model, "实际模型");
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].tokens, 7);
    logs.append("child", "\"PLANNER_RESPONSE\",\"tool_calls\":[{\"name\":\"send_message\",\"args\":{\"Recipient\":\"\\\"parent\\\"\"}}]}\n{\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"content\":\"完成\",\"output_tokens\":3}\n");
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].phase, Phase::Completed);
    assert_eq!(tracker.agents[0].tokens, 10);
    assert!(!tracker.watching());
    tracker.update(tool(1, &args, "", "completed"));
    assert_eq!(tracker.agents[0].phase, Phase::Completed);
}

/// 验证缺少 ACP 输出时可由当前父日志关联，且不能复用上次会话的缓存。
#[test]
fn parent_replay_matches_arguments_and_resets() {
    let logs = Logs::new();
    let launch = json!({"type":"PLANNER_RESPONSE", "tool_calls":[{"name":"invoke_subagent","args":{"Role":"\"研究\"","Prompt":"\"任务\""}}]});
    let result = json!({"type":"GENERIC","content":"Created the following subagent:\n{\"conversationId\":\"child\"}"});
    logs.append("parent", &format!("{launch}\n{result}\n"));
    let args = json!({"Role":"研究","Prompt":"任务"});
    let mut tracker = Tracker::default();
    tracker.update(tool(1, &args, "", "completed"));
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].id.as_deref(), Some("child"));
    tracker.clear();
    tracker.update(tool(2, &args, "", "completed"));
    tracker.poll(Some("unrelated"));
    assert_eq!(tracker.agents[0].id, None);
}

/// 验证多代理去重、失败状态和外部 URI 不会造成任意路径读取。
#[test]
fn group_results_keep_only_valid_distinct_ids() {
    let logs = Logs::new();
    let args = json!({"Role":"检查"});
    let mut tracker = Tracker::default();
    let result = r#"[{"conversationId":"one"},{"conversationId":"two"},{"conversationId":"../bad"},{"conversationId":"one"},{"logAbsoluteUri":"file:///etc/passwd"}]"#;
    tracker.update(tool(1, &args, result, "completed"));
    tracker.update(tool(1, &args, result, "completed"));
    assert_eq!(tracker.agents.len(), 2);
    logs.append("two", "{\"type\":\"SESSION_FAILED\"}\n");
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].phase, Phase::Launched);
    assert_eq!(tracker.agents[1].phase, Phase::Failed);
}

/// 验证单回合多并行子代理能通过父日志 FIFO 关联，且恢复历史会话时未完成子代理会收敛为 Completed / Stopped。
#[test]
fn resumed_session_reconciles_parallel_subagents_and_stops_stale_entries() {
    let logs = Logs::new();
    // 1. 父日志同一 PLANNER_RESPONSE 并行调用两个 invoke_subagent，附带一个普通 read_file
    let launch_row = json!({
        "type": "PLANNER_RESPONSE",
        "tool_calls": [
            {"name": "invoke_subagent", "args": {"Role": "\"审计员 A\"", "Prompt": "\"查布局\""}},
            {"name": "invoke_subagent", "args": {"Role": "\"审计员 B\"", "Prompt": "\"查配色\""}},
            {"name": "read_file", "args": {"Path": "\"src/main.rs\""}}
        ]
    });
    let res_a = json!({"type": "GENERIC", "content": "Created the following subagent:\n{\"conversationId\":\"child-a\"}"});
    let res_b = json!({"type": "GENERIC", "content": "Created the following subagent:\n{\"conversationId\":\"child-b\"}"});
    logs.append("parent", &format!("{launch_row}\n{res_a}\n{res_b}\n"));

    // 2. child-a 已向父会话汇报并完成；child-b 仅运行到旧时间戳后因服务重启中断
    logs.append(
        "child-a",
        concat!(
            "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-01-01T00:00:00Z\",\"tool_calls\":[{\"name\":\"send_message\",\"args\":{\"Recipient\":\"\\\"parent\\\"\",\"Message\":\"\\\"报告完成\\\"\"}}]}\n",
            "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-01-01T00:00:12Z\",\"status\":\"DONE\",\"content\":\"已完成\"}\n"
        ),
    );
    logs.append(
        "child-b",
        "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-01-01T00:00:05Z\",\"tool_calls\":[{\"name\":\"read_file\"}]}\n",
    );

    let args_a = json!({"Role": "审计员 A", "Prompt": "查布局"});
    let args_b = json!({"Role": "审计员 B", "Prompt": "查配色"});
    let args_c = json!({"Role": "无日志子代理", "Prompt": "历史回放"});
    let mut tracker = Tracker::default();
    tracker.enable_local(logs.0.clone());
    tracker.update(tool(1, &args_a, "", "completed"));
    tracker.update(tool(2, &args_b, "", "completed"));
    tracker.update(tool(3, &args_c, "", "completed"));

    tracker.on_session_loaded(Some("parent"));

    assert_eq!(tracker.agents[0].id.as_deref(), Some("child-a"));
    assert_eq!(tracker.agents[0].phase, Phase::Completed);
    assert_eq!(tracker.agents[1].id.as_deref(), Some("child-b"));
    assert_eq!(tracker.agents[1].phase, Phase::Stopped);
    assert_eq!(tracker.agents[2].phase, Phase::Stopped);
    assert!(!tracker.watching());
    assert_eq!(
        tracker.agents[0].headline_styled(crate::transcript::ToolLabelStyle::Semantic),
        "Completed · 审计员 A"
    );
    assert_eq!(
        tracker.agents[1].headline_styled(crate::transcript::ToolLabelStyle::Semantic),
        "Stopped · 审计员 B"
    );
}

/// 验证 `worker` 非 spawn 管理调用不污染子代理列表，`wait=true` 完工直入 `Completed`，`close` 收敛 `Stopped`。
#[test]
fn worker_management_calls_are_ignored_and_spawn_lifecycle_reconciles() {
    let mut tracker = Tracker::default();
    let sessions_args = json!({"action": "sessions"});
    let status_args = json!({"action": "status", "target": "wa-1"});
    let send_args = json!({"action": "send", "target": "wa-1", "prompt": "继续"});
    let attach_args = json!({"action": "attach", "session_id": "agy-1"});

    for (eid, title, args) in [
        (1, "worker sessions", &sessions_args),
        (2, "worker status wa-1", &status_args),
        (3, "worker send wa-1", &send_args),
        (4, "worker attach", &attach_args),
    ] {
        tracker.update(ToolSnapshot {
            entry_id: eid,
            name: "worker",
            title,
            status: "completed",
            raw_input: Some(args),
            output: "ok",
        });
    }
    assert!(
        tracker.agents.is_empty(),
        "非 spawn 的 worker 控制调用不应生成子代理条目"
    );

    // 1. 同步 wait=true 派生完成后直接标记 Completed 并提取 worker_id
    let sync_spawn = json!({"action": "spawn", "name": "quick-check", "wait": true});
    tracker.update(ToolSnapshot {
        entry_id: 10,
        name: "worker",
        title: "worker spawn quick-check",
        status: "completed",
        raw_input: Some(&sync_spawn),
        output: "已启动 Worker `quick-check` (w-1) [builtin]",
    });
    assert_eq!(tracker.agents.len(), 1);
    assert_eq!(tracker.agents[0].id.as_deref(), Some("w-1"));
    assert_eq!(tracker.agents[0].phase, Phase::Completed);

    // 2. 异步派生在 close 后收敛为 Stopped
    let async_spawn = json!({"action": "spawn", "name": "context-finder", "acp": "agy"});
    tracker.update(ToolSnapshot {
        entry_id: 11,
        name: "worker",
        title: "worker spawn context-finder",
        status: "completed",
        raw_input: Some(&async_spawn),
        output: "已启动 Worker `context-finder` (w-2) [agy]",
    });
    assert_eq!(tracker.agents.len(), 2);
    assert_eq!(tracker.agents[1].id.as_deref(), Some("w-2"));
    assert_eq!(tracker.agents[1].phase, Phase::Launched);

    let close_args = json!({"action": "close", "target": "w-2"});
    tracker.update(ToolSnapshot {
        entry_id: 12,
        name: "worker",
        title: "worker close w-2",
        status: "completed",
        raw_input: Some(&close_args),
        output: "已关闭 Worker w-2",
    });
    assert_eq!(tracker.agents.len(), 2);
    assert_eq!(tracker.agents[1].phase, Phase::Stopped);
}
