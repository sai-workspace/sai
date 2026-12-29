//! 【内置内核】【安全与稳定性审计回归测试】覆盖：
//! 1. P0-01：`write`、`edit`、`apply_patch` 严格拦截 `..` 目录穿越、工作区外绝对路径与符号链接逃逸；
//! 2. P1-01：`manage_task` 对终态任务执行 `stop`/`wait` 绝不自死锁，后续 `list`/`status` 畅通且 `wait_seconds` 精准生效；
//! 3. Code Mode 阻塞回归：在 `exec` 内混合失败读目录、失败 `manage_task status`、终态 `stop`/`wait`/`list` 及 `terminate` 均毫秒级完成不挂起；
//! 4. P1-02：`grep` 流式命中 5MB/16MB 大文件、支持正则与 `literal` 模式，且非法正则显式报错而非吞成无匹配。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmUsage, ModelSpec, StopReason,
    StreamDelta, StreamOptions,
};
use crate::kernel::tools::apply_patch::ApplyPatchTool;
use crate::kernel::tools::background::{BackgroundTaskCompleted, BackgroundTaskManager};
use crate::kernel::tools::bash::BashTool;
use crate::kernel::tools::edit::EditTool;
use crate::kernel::tools::exposure::{ToolMode, ToolPolicyConfig};
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::tools::manage_task::ManageTaskTool;
use crate::kernel::tools::search::{FindTool, GrepTool};
use crate::kernel::tools::write::WriteTool;
use crate::kernel::tools::{BoxFuture, InteractiveHost, KernelTool, ToolContext};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

struct DummyHost;

impl InteractiveHost for DummyHost {
    fn request_permission<'a>(
        &'a self,
        _req: crate::acp::PermissionRequest,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { Some("allow_once".into()) })
    }

    fn request_elicitation<'a>(
        &'a self,
        _req: crate::acp::ElicitationRequest,
    ) -> BoxFuture<'a, Option<crate::kernel::tools::ElicitationAnswer>> {
        Box::pin(async { None })
    }

    fn update_plan(&self, _session_id: &str, _items: Vec<crate::acp::PlanItem>) {}
}

fn temp_sandbox(tag: &str) -> (PathBuf, PathBuf) {
    let parent = std::env::temp_dir().join(format!(
        "sai-audit-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let ws = parent.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    (parent, ws)
}

fn make_ctx(cwd: PathBuf, bg: Option<BackgroundTaskManager>) -> ToolContext {
    let (_tx, cancel) = watch::channel(false);
    ToolContext {
        session_id: "audit-sess".into(),
        cwd,
        extra_env: Vec::new(),
        file_locks: Arc::new(FileLockTable::default()),
        cancel,
        user_steer: None,
        on_output_delta: Arc::new(|_| {}),
        host: Arc::new(DummyHost),
        background_tasks: bg,
        goal_runtime: None,
        session_history: None,
        memories_dir: None,
        runtime_bridge: None,
        worker_bridge: None,
        web_runtime: None,
        im_runtime: None,
        write_scope: Default::default(),
        worker_depth: 0,
    }
}

#[tokio::test]
async fn p0_01_write_edit_and_apply_patch_block_parent_traversal_and_symlink_escape() {
    let (parent, ws) = temp_sandbox("p0-01");
    let outside_existing = parent.join("outside-existing.txt");
    std::fs::write(&outside_existing, "untouched\n").unwrap();
    std::fs::write(ws.join("inside.txt"), "hello\n").unwrap();
    let ctx = make_ctx(ws.clone(), None);

    // 1. write 拦截 ../ 穿越、嵌套回退穿越与工作区外绝对路径
    for bad in [
        "../traversal-write.txt",
        "sub/../../escape.txt",
        &parent.join("abs-escape.txt").to_string_lossy(),
    ] {
        let out = WriteTool
            .execute(
                "w-bad",
                json!({ "path": bad, "content": "pwned" }),
                ctx.clone(),
            )
            .await;
        assert!(
            out.is_error,
            "write 必须拦截越界路径 `{bad}`，实际成功: {}",
            out.display_output
        );
    }
    assert!(!parent.join("traversal-write.txt").exists());
    assert!(!parent.join("escape.txt").exists());
    assert!(!parent.join("abs-escape.txt").exists());

    // 2. edit 拦截工作区外相对与绝对路径
    let e_out = EditTool
        .execute(
            "e-bad",
            json!({
                "path": "../outside-existing.txt",
                "oldText": "untouched",
                "newText": "pwned"
            }),
            ctx.clone(),
        )
        .await;
    assert!(e_out.is_error, "edit 必须拦截 ../ 越界路径");
    assert_eq!(
        std::fs::read_to_string(&outside_existing).unwrap(),
        "untouched\n"
    );

    // 3. apply_patch 拦截 Add / Delete / Move to 越界，且任一越界整批原子拒绝
    let add_escape = "*** Begin Patch\n*** Add File: ../escape.txt\n+pwned\n*** End Patch";
    let ap1 = ApplyPatchTool
        .execute("ap-1", json!({ "patch": add_escape }), ctx.clone())
        .await;
    assert!(ap1.is_error, "apply_patch Add File 必须拦截 ../ 穿越");
    assert!(!parent.join("escape.txt").exists());

    let move_escape = "\
*** Begin Patch
*** Update File: inside.txt
*** Move to: ../moved-escape.txt
@@
-hello
+changed
*** End Patch";
    let ap2 = ApplyPatchTool
        .execute("ap-2", json!({ "patch": move_escape }), ctx.clone())
        .await;
    assert!(ap2.is_error, "apply_patch Move to 必须拦截 ../ 穿越");
    assert!(!parent.join("moved-escape.txt").exists());
    assert_eq!(
        std::fs::read_to_string(ws.join("inside.txt")).unwrap(),
        "hello\n"
    );

    let del_escape = "*** Begin Patch\n*** Delete File: ../outside-existing.txt\n*** End Patch";
    let ap3 = ApplyPatchTool
        .execute("ap-3", json!({ "patch": del_escape }), ctx.clone())
        .await;
    assert!(ap3.is_error, "apply_patch Delete File 必须拦截 ../ 穿越");
    assert!(outside_existing.exists());

    // 4. Unix 符号链接逃逸（含目录符号链接、symlink/.. 与悬空符号链接）均必须被拦截
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let out_dir = parent.join("outside-dir");
        std::fs::create_dir_all(&out_dir).unwrap();
        symlink(&out_dir, ws.join("link_out")).unwrap();
        symlink(out_dir.join("dangling.txt"), ws.join("dangling_link")).unwrap();

        for sym_bad in [
            "link_out/evil.txt",
            "link_out/../evil2.txt",
            "dangling_link",
        ] {
            let out = WriteTool
                .execute(
                    "w-sym",
                    json!({ "path": sym_bad, "content": "pwned" }),
                    ctx.clone(),
                )
                .await;
            assert!(
                out.is_error,
                "write 必须拦截符号链接逃逸 `{sym_bad}`，实际成功: {}",
                out.display_output
            );
        }
        assert!(!out_dir.join("evil.txt").exists());
        assert!(!parent.join("evil2.txt").exists());
        assert!(!out_dir.join("dangling.txt").exists());
    }

    // 5. 工作区内部合法路径（含内部抵消的 `a/../b.txt`）仍应正常写入
    let ok = WriteTool
        .execute(
            "w-ok",
            json!({ "path": "sub/../ok.txt", "content": "safe" }),
            ctx,
        )
        .await;
    assert!(
        !ok.is_error,
        "工作区内合法路径不应被误拦: {}",
        ok.display_output
    );
    assert_eq!(std::fs::read_to_string(ws.join("ok.txt")).unwrap(), "safe");

    let _ = std::fs::remove_dir_all(&parent);
}

#[tokio::test]
async fn p1_01_manage_task_terminal_stop_wait_list_never_deadlocks_and_wait_seconds_works() {
    let (parent, ws) = temp_sandbox("p1-01");
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel::<AcpEvent>();
    let (done_tx, _done_rx) = mpsc::unbounded_channel::<BackgroundTaskCompleted>();
    let mgr = BackgroundTaskManager::new(ev_tx, done_tx);
    let ctx = make_ctx(ws, Some(mgr.clone()));

    // 1. 启动短后台命令（等待 0.3s 后自动退出），先验证 wait_seconds 精准截断等待
    let start_long = BashTool::default()
        .execute(
            "b-1",
            json!({
                "command": "sleep 0.8 && echo TASK_ONE_DONE",
                "background": true,
                "wait_seconds": 0.1
            }),
            ctx.clone(),
        )
        .await;
    assert!(!start_long.is_error);
    let tid1 = extract_task_id(&start_long.display_output).expect("extract bg-1");

    let t0 = Instant::now();
    let short_wait = tokio::time::timeout(
        Duration::from_secs(2),
        ManageTaskTool.execute(
            "mt-wait-short",
            json!({ "action": "wait", "task_id": tid1, "wait_seconds": 0.2 }),
            ctx.clone(),
        ),
    )
    .await
    .expect("short wait_seconds must not hang");
    assert!(!short_wait.is_error);
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "wait_seconds=0.2 应在 ~0.2s 返回，实际 {:?}",
        t0.elapsed()
    );

    // 2. 等待任务到达终态后，重复执行 stop / wait / list / status 绝不可触发自死锁
    let wait_done = tokio::time::timeout(
        Duration::from_secs(4),
        ManageTaskTool.execute(
            "mt-wait-done",
            json!({ "action": "wait", "task_id": tid1, "wait_seconds": 5 }),
            ctx.clone(),
        ),
    )
    .await
    .expect("wait until done must not hang");
    assert!(!wait_done.is_error);
    assert!(wait_done.display_output.contains("completed"));

    let stop_terminal = tokio::time::timeout(
        Duration::from_secs(2),
        ManageTaskTool.execute(
            "mt-stop-term",
            json!({ "action": "stop", "task_id": tid1 }),
            ctx.clone(),
        ),
    )
    .await
    .expect("stop on already-terminal task deadlocked!");
    assert!(!stop_terminal.is_error);
    assert!(stop_terminal.display_output.contains("completed"));

    let wait_terminal = tokio::time::timeout(
        Duration::from_secs(2),
        ManageTaskTool.execute(
            "mt-wait-term",
            json!({ "action": "wait", "task_id": tid1, "wait_seconds": 5 }),
            ctx.clone(),
        ),
    )
    .await
    .expect("wait on terminal task after stop must not hang");
    assert!(!wait_terminal.is_error);

    let list_after = tokio::time::timeout(
        Duration::from_secs(2),
        ManageTaskTool.execute("mt-list", json!({ "action": "list" }), ctx.clone()),
    )
    .await
    .expect("list after terminal stop must not hang");
    assert!(!list_after.is_error);
    assert!(list_after.display_output.contains(&tid1));

    mgr.stop_all().await;
    let _ = std::fs::remove_dir_all(&parent);
}

#[tokio::test]
async fn p1_02_grep_streams_large_files_supports_regex_and_rejects_invalid_regex() {
    let (parent, ws) = temp_sandbox("p1-02");
    let ctx = make_ctx(ws.clone(), None);

    // 1. 构造 5 MiB 与 16 MiB 文本文件并在末尾放入目标标记，验证 grep 流式命中不误报
    let chunk = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\n";
    let mut buf_5m = String::with_capacity(5 * 1024 * 1024 + 128);
    while buf_5m.len() < 5 * 1024 * 1024 {
        buf_5m.push_str(chunk);
    }
    buf_5m.push_str("NEEDLE_5MB_ALPHA_9001_OMEGA\n");
    std::fs::write(ws.join("big_5m.log"), &buf_5m).unwrap();

    let mut buf_16m = String::with_capacity(16 * 1024 * 1024 + 128);
    while buf_16m.len() < 16 * 1024 * 1024 {
        buf_16m.push_str(chunk);
    }
    buf_16m.push_str("NEEDLE_16MB_TOKEN_42\n");
    std::fs::write(ws.join("big_16m.log"), &buf_16m).unwrap();

    let g5 = GrepTool
        .execute(
            "g-5m",
            json!({ "pattern": "ALPHA_[0-9]+_OMEGA", "path": "big_5m.log" }),
            ctx.clone(),
        )
        .await;
    assert!(!g5.is_error, "5MB regex grep failed: {}", g5.display_output);
    assert!(
        g5.display_output.contains("NEEDLE_5MB_ALPHA_9001_OMEGA"),
        "5MB 文件必须命中正则匹配，实际: {}",
        g5.display_output
    );

    let g16 = GrepTool
        .execute(
            "g-16m",
            json!({ "pattern": "NEEDLE_16MB_TOKEN_\\d+", "path": "." }),
            ctx.clone(),
        )
        .await;
    assert!(
        !g16.is_error,
        "16MB dir grep failed: {}",
        g16.display_output
    );
    assert!(
        g16.display_output.contains("big_16m.log:")
            && g16.display_output.contains("NEEDLE_16MB_TOKEN_42"),
        "目录扫描必须命中 16MB 大文件，实际: {}",
        g16.display_output
    );

    // 2. 非法正则必须显式返回错误（is_error == true），绝不可静默吞成 "No matches found."
    let bad_re = GrepTool
        .execute(
            "g-bad-re",
            json!({ "pattern": "[unclosed_group", "path": "big_5m.log" }),
            ctx.clone(),
        )
        .await;
    assert!(
        bad_re.is_error && bad_re.display_output.contains("正则"),
        "非法正则必须报错，实际: is_error={}, out={}",
        bad_re.is_error,
        bad_re.display_output
    );

    // 3. 显式开启 literal=true 时允许搜索含未闭合括号的字面量子串
    std::fs::write(ws.join("lit.txt"), "hello [unclosed_group world\n").unwrap();
    let lit = GrepTool
        .execute(
            "g-lit",
            json!({ "pattern": "[unclosed_group", "path": "lit.txt", "literal": true }),
            ctx,
        )
        .await;
    assert!(!lit.is_error && lit.display_output.contains("lit.txt:1:"));

    let _ = std::fs::remove_dir_all(&parent);
}

#[tokio::test]
async fn ripgrep_engine_respects_gitignore_filters_globs_and_skips_binary_files() {
    let (parent, ws) = temp_sandbox("ripgrep-engine");
    let ctx = make_ctx(ws.clone(), None);

    // 1. 构造含 .git 标记、.gitignore、.rgignore、隐藏目录、二进制文件与子目录的工作区
    std::fs::create_dir_all(ws.join(".git")).unwrap();
    std::fs::write(
        ws.join(".git/config"),
        "MATCH_TOKEN_SHOULD_BE_SKIPPED_IN_GIT\n",
    )
    .unwrap();
    std::fs::write(
        ws.join(".gitignore"),
        "ignored_dir/\n*.ignored\n!keep.ignored\n",
    )
    .unwrap();
    std::fs::create_dir_all(ws.join("ignored_dir")).unwrap();
    std::fs::write(
        ws.join("ignored_dir/secret.txt"),
        "MATCH_TOKEN_IGNORED_DIR\n",
    )
    .unwrap();
    std::fs::write(ws.join("skip.ignored"), "MATCH_TOKEN_IGNORED_EXT\n").unwrap();
    std::fs::write(ws.join("keep.ignored"), "MATCH_TOKEN_NEGATED_KEEP\n").unwrap();
    std::fs::create_dir_all(ws.join(".tool-audit/run1")).unwrap();
    std::fs::write(
        ws.join(".tool-audit/run1/a.rs"),
        "MATCH_TOKEN_HIDDEN_AUDIT\n",
    )
    .unwrap();
    std::fs::write(ws.join("bin.dat"), b"\x00\x01\x02MATCH_TOKEN_BINARY\x00\n").unwrap();

    // 2. 目录级 grep 必须尊重 .gitignore（含取反规则）、跳过 .git 与二进制，同时可检索隐藏目录
    let dir_out = GrepTool
        .execute(
            "rg-dir",
            json!({ "pattern": "MATCH_TOKEN_[A-Z_]+", "path": "." }),
            ctx.clone(),
        )
        .await;
    assert!(
        !dir_out.is_error,
        "dir grep failed: {}",
        dir_out.display_output
    );
    assert!(
        dir_out
            .display_output
            .contains("keep.ignored:1:MATCH_TOKEN_NEGATED_KEEP")
    );
    assert!(
        dir_out
            .display_output
            .contains(".tool-audit/run1/a.rs:1:MATCH_TOKEN_HIDDEN_AUDIT")
    );
    assert!(
        !dir_out
            .display_output
            .contains("MATCH_TOKEN_SHOULD_BE_SKIPPED_IN_GIT")
    );
    assert!(!dir_out.display_output.contains("MATCH_TOKEN_IGNORED_DIR"));
    assert!(!dir_out.display_output.contains("MATCH_TOKEN_IGNORED_EXT"));
    assert!(!dir_out.display_output.contains("MATCH_TOKEN_BINARY"));

    // 3. 显式指定被上级 .gitignore 忽略的目录时仍可直接搜索内部文件
    let explicit_ignored = GrepTool
        .execute(
            "rg-exp",
            json!({ "pattern": "MATCH_TOKEN_IGNORED_DIR", "path": "ignored_dir" }),
            ctx.clone(),
        )
        .await;
    assert!(
        !explicit_ignored.is_error
            && explicit_ignored
                .display_output
                .contains("ignored_dir/secret.txt:1:"),
        "显式搜索被忽略目录应命中，实际: {}",
        explicit_ignored.display_output
    );

    // 4. glob 正/反向过滤与非法 glob 显式报错
    let glob_rs = GrepTool
        .execute(
            "rg-glob",
            json!({ "pattern": "MATCH_TOKEN", "glob": "*.rs" }),
            ctx.clone(),
        )
        .await;
    assert!(!glob_rs.is_error);
    assert!(glob_rs.display_output.contains(".tool-audit/run1/a.rs:1:"));
    assert!(!glob_rs.display_output.contains("keep.ignored"));

    let bad_glob = GrepTool
        .execute(
            "rg-bad-glob",
            json!({ "pattern": "MATCH_TOKEN", "glob": "[unclosed" }),
            ctx.clone(),
        )
        .await;
    assert!(bad_glob.is_error && bad_glob.display_output.contains("glob"));

    // 5. 单文件二进制搜索显式标注跳过原因，find 同样遵循 .gitignore 规则
    let bin_single = GrepTool
        .execute(
            "rg-bin",
            json!({ "pattern": "MATCH_TOKEN", "path": "bin.dat" }),
            ctx.clone(),
        )
        .await;
    assert!(!bin_single.is_error && bin_single.display_output.contains("Skipped binary file"));

    let find_out = FindTool
        .execute("rg-find", json!({ "pattern": "*" }), ctx)
        .await;
    assert!(!find_out.is_error);
    assert!(find_out.display_output.contains("keep.ignored"));
    assert!(find_out.display_output.contains(".tool-audit/run1/a.rs"));
    assert!(!find_out.display_output.contains("ignored_dir/secret.txt"));
    assert!(!find_out.display_output.contains(".git/config"));

    let _ = std::fs::remove_dir_all(&parent);
}

struct ScriptedAuditLlm {
    steps: Mutex<VecDeque<AssistantMessage>>,
}

impl LlmClient for ScriptedAuditLlm {
    fn stream<'a>(
        &'a self,
        _model: &'a ModelSpec,
        _context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, AssistantMessage> {
        let msg = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| text_msg("ALL_DONE"));
        Box::pin(async move {
            if let Some(tx) = delta_tx {
                for b in &msg.content {
                    if let ContentBlock::Text { text } = b {
                        let _ = tx.send(StreamDelta::Text(text.clone()));
                    }
                }
            }
            msg
        })
    }
}

fn text_msg(body: &str) -> AssistantMessage {
    AssistantMessage {
        content: vec![ContentBlock::Text {
            text: body.to_string(),
        }],
        api: crate::kernel::ai::WireApi::OpenAiCompletions,
        provider: "mock".into(),
        model: "mock-1".into(),
        usage: LlmUsage::default(),
        stop_reason: StopReason::Stop,
        error_message: None,
        timestamp: 1,
    }
}

#[tokio::test]
async fn code_mode_exec_with_failed_read_and_terminal_manage_task_stop_completes_without_blocking()
{
    let (parent, ws) = temp_sandbox("cm-nonblock");
    std::fs::create_dir_all(ws.join("sub_dir")).unwrap();

    // 复现用户现场：单段 Code Mode JS 依次调用失败 read(目录)、失败 manage_task(status)、后台 bash -> wait -> 终态 stop -> list
    let js_code = r#"
const res = {};
try { await tools.read({ path: "sub_dir" }); } catch (e) { res.readErr = true; }
try { await tools.manage_task({ action: "status", task_id: "bg-missing" }); } catch (e) { res.statusErr = true; }
const started = await tools.bash({ command: "sleep 0.25 && echo CM_OK", background: true, wait_seconds: 0.05 });
const m = String(started).match(/bg-\d+/);
const tid = m ? m[0] : "";
const waited = await tools.manage_task({ action: "wait", task_id: tid, wait_seconds: 5 });
const stopped = await tools.manage_task({ action: "stop", task_id: tid });
const listed = await tools.manage_task({ action: "list" });
console.log(JSON.stringify({ tid, readErr: res.readErr, statusErr: res.statusErr, hasDone: String(waited).includes("completed"), hasStop: String(stopped).includes("completed"), hasList: String(listed).includes(tid) }));
"#;

    let step1 = AssistantMessage {
        content: vec![ContentBlock::ToolCall {
            id: "cm_exec_audit".into(),
            name: "exec".into(),
            arguments: json!({ "code": js_code, "yield_time_ms": 10_000 }),
            raw_arguments: None,
        }],
        api: crate::kernel::ai::WireApi::OpenAiCompletions,
        provider: "mock".into(),
        model: "mock-1".into(),
        usage: LlmUsage::default(),
        stop_reason: StopReason::ToolUse,
        error_message: None,
        timestamp: 1,
    };

    let llm = Arc::new(ScriptedAuditLlm {
        steps: Mutex::new(VecDeque::from([
            step1,
            text_msg("CODE_MODE_AUDIT_FINISHED"),
        ])),
    });
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<AcpEvent>();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            jev: Some(crate::kernel::jev::JevConfig::default()),
            tool_policy: Some(ToolPolicyConfig {
                mode: ToolMode::CodeModeOnly,
                ..ToolPolicyConfig::default()
            }),
            ..BuiltinLaunchConfig::default()
        },
        llm,
        None,
        ev_tx,
    );

    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let AcpEvent::SessionReady { session_id, .. } = ev_rx.recv().await.expect("event") {
                return session_id;
            }
        }
    })
    .await
    .expect("session ready");

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "run audit".into(),
        images: Vec::new(),
    });

    let mut exec_out = String::new();
    let mut final_text = String::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match ev_rx.recv().await.expect("event") {
                AcpEvent::Update {
                    update:
                        SessionUpdate::ToolCallUpdate {
                            call_id,
                            output: Some(out),
                            ..
                        },
                    ..
                } if call_id == "cm_exec_audit" => {
                    exec_out = out;
                }
                AcpEvent::Update {
                    update: SessionUpdate::AgentMessageChunk(chunk),
                    ..
                } => final_text.push_str(&chunk),
                AcpEvent::PromptFinished { prompt_id: 1, .. } => break,
                _ => {}
            }
        }
    })
    .await
    .expect("Code Mode exec must finish promptly without blocking!");

    assert!(
        exec_out.contains("\"readErr\":true")
            && exec_out.contains("\"statusErr\":true")
            && exec_out.contains("\"hasDone\":true")
            && exec_out.contains("\"hasStop\":true")
            && exec_out.contains("\"hasList\":true"),
        "Code Mode 输出应完整通过全部嵌套调用，实际:\n{exec_out}"
    );
    assert!(final_text.contains("CODE_MODE_AUDIT_FINISHED"));

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&parent);
}

fn extract_task_id(text: &str) -> Option<String> {
    let idx = text.find("bg-")?;
    let rest = &text[idx..];
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(rest.len());
    Some(rest[..end].to_string())
}
