//! 【内置内核】【双作用域记忆与压缩后异步提炼端到端测试】验证：
//! 1. 项目记忆按 Git 仓库根哈希隔离、跨子目录一致，全局记忆跨工作区共享且与旧文件完全兼容；
//! 2. `memory_list`/`memory_search`/`memory_read`/`memory_write` 支持 `project`/`global` 双作用域；
//! 3. 常规 L2 压缩（`/compact`）落盘后以空工具面、`CacheRetention::None`、`ThinkingLevel::Off`
//!    异步旁路调用提炼模型，分别落盘项目记忆与全局记忆并向前端推送可展开回执卡片；
//! 4. `/memory distill off` 持久化写回 `models.json` 后压缩不再触发提炼，`/memory` 斜杠命令支持全套双作用域增删改查。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::acp::{
    AcpCommand, AcpEvent, ElicitationRequest, PermissionRequest, PlanItem, SessionUpdate,
};
use crate::kernel::agent::memory_distill_driver::MEMORY_DISTILL_TOOL_KIND;
use crate::kernel::ai::{
    AssistantMessage, CacheRetention, ContentBlock, LlmClient, LlmContext, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamFuture, StreamOptions, ThinkingLevel, WireApi,
};
use crate::kernel::config_store::load_memory_distill_config;
use crate::kernel::session::memory_distill_config::MemoryDistillConfig;
use crate::kernel::session::title_config::SessionTitleConfig;
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::tools::memory::{
    MemoryListTool, MemoryReadTool, MemorySearchTool, MemoryWriteTool, delete_scoped_memory,
    list_scoped_memory_summaries, read_scoped_memory, search_scoped_memories_bm25,
    write_scoped_memory,
};
use crate::kernel::tools::memory_scope::{MemoryScope, resolve_project_memory_dir};
use crate::kernel::tools::{BoxFuture, InteractiveHost, KernelTool, ToolContext};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

use super::tests_e2e_helpers::{recv_event, temp_workspace};

struct NoopHost;

impl InteractiveHost for NoopHost {
    fn request_permission<'a>(&'a self, _req: PermissionRequest) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }
    fn request_elicitation<'a>(
        &'a self,
        _req: ElicitationRequest,
    ) -> BoxFuture<'a, Option<crate::kernel::tools::ElicitationAnswer>> {
        Box::pin(async { None })
    }
    fn update_plan(&self, _session_id: &str, _items: Vec<PlanItem>) {}
}

#[derive(Debug, Clone)]
struct RecordedDistillCall {
    model_key: String,
    tools_len: usize,
    session_id: Option<String>,
    cache_retention: CacheRetention,
    thinking_level: ThinkingLevel,
    system_prompt: String,
}

struct DistillRecordingLlm {
    replies: Mutex<VecDeque<String>>,
    calls: Mutex<Vec<RecordedDistillCall>>,
}

impl DistillRecordingLlm {
    fn new(replies: Vec<&str>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().map(String::from).collect()),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<RecordedDistillCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl LlmClient for DistillRecordingLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        self.calls.lock().unwrap().push(RecordedDistillCall {
            model_key: model.full_key(),
            tools_len: context.tools.len(),
            session_id: options.session_id.clone(),
            cache_retention: options.cache_retention,
            thinking_level: options.thinking_level,
            system_prompt: context.system_prompt.clone(),
        });
        let text = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "默认测试回复".into());
        let provider = model.provider.clone();
        let model_id = model.id.clone();
        Box::pin(async move {
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Text(text.clone()));
            }
            AssistantMessage {
                content: vec![ContentBlock::Text { text }],
                api: WireApi::OpenAiCompletions,
                provider,
                model: model_id,
                usage: LlmUsage {
                    input: 120,
                    output: 64,
                    total_tokens: 184,
                    ..LlmUsage::default()
                },
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 1,
            }
        })
    }
}

fn make_tool_ctx(cwd: PathBuf, memories_dir: PathBuf) -> ToolContext {
    let (_tx, cancel) = watch::channel(false);
    ToolContext {
        session_id: "test-mem-sess".into(),
        cwd,
        extra_env: Vec::new(),
        file_locks: Arc::new(FileLockTable::default()),
        cancel,
        user_steer: None,
        on_output_delta: Arc::new(|_| {}),
        host: Arc::new(NoopHost),
        background_tasks: None,
        goal_runtime: None,
        session_history: None,
        memories_dir: Some(memories_dir),
        runtime_bridge: None,
        worker_bridge: None,
        web_runtime: None,
        im_runtime: None,
        write_scope: Default::default(),
        worker_depth: 0,
    }
}

#[test]
fn dual_scope_memory_store_isolates_projects_and_shares_global() {
    let ws = temp_workspace("dual-scope-store");
    let repo_a = ws.join("repo-a");
    let repo_a_sub = repo_a.join("crates").join("core");
    let repo_b = ws.join("repo-b");
    let mem_root = ws.join("memories");
    std::fs::create_dir_all(repo_a.join(".git")).unwrap();
    std::fs::create_dir_all(&repo_a_sub).unwrap();
    std::fs::create_dir_all(repo_b.join(".git")).unwrap();

    let cwd_a = repo_a.to_string_lossy().into_owned();
    let cwd_a_sub = repo_a_sub.to_string_lossy().into_owned();
    let cwd_b = repo_b.to_string_lossy().into_owned();

    // 1. 分别写入 repo-a 项目记忆与全局记忆（含同名覆盖优先级场景）
    write_scoped_memory(
        &mem_root,
        Some(&cwd_a),
        MemoryScope::Project,
        "build-guide",
        "# Repo A\n- Run cargo test -p core",
        false,
    )
    .unwrap();
    write_scoped_memory(
        &mem_root,
        Some(&cwd_a),
        MemoryScope::Global,
        "build-guide",
        "# Global Build\n- Default generic note",
        false,
    )
    .unwrap();
    write_scoped_memory(
        &mem_root,
        Some(&cwd_a),
        MemoryScope::Global,
        "user-style",
        "# Style\n- Concise Chinese output",
        false,
    )
    .unwrap();

    // 2. 子目录共享同一项目隔离目录，且 .project.json 已持久化
    let (_, proj_dir) = resolve_project_memory_dir(&mem_root, &cwd_a_sub).unwrap();
    assert!(proj_dir.join(".project.json").is_file());
    let sub_list = list_scoped_memory_summaries(&mem_root, Some(&cwd_a_sub), None);
    assert_eq!(sub_list.len(), 3);
    assert_eq!(sub_list[0].scope, MemoryScope::Project);
    assert_eq!(sub_list[0].name, "build-guide");

    // 3. repo-b 看不到 repo-a 的项目记忆，但共享全部全局记忆
    let b_proj = list_scoped_memory_summaries(&mem_root, Some(&cwd_b), Some(MemoryScope::Project));
    assert!(b_proj.is_empty());
    let b_all = list_scoped_memory_summaries(&mem_root, Some(&cwd_b), None);
    assert_eq!(b_all.len(), 2);
    assert!(b_all.iter().all(|m| m.scope == MemoryScope::Global));

    // 4. 未指定作用域读取同名记忆时，项目优先于全局；带 `global:` 前缀精准命中全局
    let (hit_scope, _, hit_body) =
        read_scoped_memory(&mem_root, Some(&cwd_a_sub), "build-guide", None).unwrap();
    assert_eq!(hit_scope, MemoryScope::Project);
    assert!(hit_body.contains("Repo A"));

    let (glob_scope, _, glob_body) =
        read_scoped_memory(&mem_root, Some(&cwd_a_sub), "global:build-guide", None).unwrap();
    assert_eq!(glob_scope, MemoryScope::Global);
    assert!(glob_body.contains("Global Build"));

    // 5. BM25 按作用域检索与隔离删除
    let proj_hits = search_scoped_memories_bm25(
        &mem_root,
        Some(&cwd_a),
        Some(MemoryScope::Project),
        "cargo core",
        5,
    );
    assert_eq!(proj_hits.len(), 1);
    assert_eq!(proj_hits[0].0.scope, MemoryScope::Project);

    let (del_scope, del_name) = delete_scoped_memory(
        &mem_root,
        Some(&cwd_a),
        Some(MemoryScope::Project),
        "build-guide",
    )
    .unwrap();
    assert_eq!(del_scope, MemoryScope::Project);
    assert_eq!(del_name, "build-guide");
    assert!(
        read_scoped_memory(
            &mem_root,
            Some(&cwd_a),
            "build-guide",
            Some(MemoryScope::Global)
        )
        .is_ok()
    );

    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn memory_tools_support_project_and_global_scopes() {
    let ws = temp_workspace("memory-tools-scope");
    let repo = ws.join("app-repo");
    let mem_root = ws.join("memories");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let ctx = make_tool_ctx(repo.clone(), mem_root.clone());

    let write_tool = MemoryWriteTool;
    let list_tool = MemoryListTool;
    let search_tool = MemorySearchTool;
    let read_tool = MemoryReadTool;

    let out_p = write_tool
        .execute(
            "c1",
            json!({
                "name": "arch",
                "scope": "project",
                "content": "# Architecture\n- Uses cpui_render and sai-core"
            }),
            ctx.clone(),
        )
        .await;
    assert!(
        !out_p.is_error,
        "project write failed: {}",
        out_p.display_output
    );

    let out_g = write_tool
        .execute(
            "c2",
            json!({
                "name": "toolchain",
                "scope": "global",
                "content": "# Toolchain\n- Prefer pnpm and uv"
            }),
            ctx.clone(),
        )
        .await;
    assert!(
        !out_g.is_error,
        "global write failed: {}",
        out_g.display_output
    );

    let list_proj = list_tool
        .execute("c3", json!({ "scope": "project" }), ctx.clone())
        .await;
    assert!(list_proj.display_output.contains("\"arch\""));
    assert!(!list_proj.display_output.contains("\"toolchain\""));

    let search_all = search_tool
        .execute(
            "c4",
            json!({ "query": "cpui_render pnpm", "scope": "all" }),
            ctx.clone(),
        )
        .await;
    assert!(search_all.display_output.contains("\"arch\""));
    assert!(search_all.display_output.contains("\"toolchain\""));

    let read_glob = read_tool
        .execute(
            "c5",
            json!({ "name": "toolchain", "scope": "global" }),
            ctx.clone(),
        )
        .await;
    assert!(!read_glob.is_error);
    assert!(read_glob.display_output.contains("pnpm"));

    let del_proj = write_tool
        .execute(
            "c6",
            json!({ "name": "arch", "scope": "project", "action": "delete" }),
            ctx,
        )
        .await;
    assert!(!del_proj.is_error);

    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn compaction_triggers_async_sidecar_distillation_for_project_and_global() {
    let ws = temp_workspace("compaction-distill-e2e");
    let repo = ws.join("sample-proj");
    let mem_dir = ws.join("memories");
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    // 准备 4 步模拟模型响应：两轮对话 + `/compact` 压缩摘要 + 压缩后旁路记忆提炼 JSON
    let distill_json = r##"```json
{
  "project": [
    {
      "name": "build-conventions",
      "content": "# Build Conventions\n- Run `cargo test -p sai-core` before committing.",
      "append": false
    }
  ],
  "global": [
    {
      "name": "reply-style",
      "content": "# Reply Style\n- Keep technical replies concise in Chinese without emojis.",
      "append": false
    }
  ]
}
```"##;
    let compaction_summary = "## Goal\nImplement dual-scope persistent memory distillation after L2 compaction.\n\n## Decisions\n- Store project notes under isolated git-root hash directories and keep global notes at memories root.\n- User prefers concise Chinese replies and running `cargo test -p sai-core`.";

    let llm = Arc::new(DistillRecordingLlm::new(vec![
        "第一轮回复：已确认仓库构建测试命令与代码结构。",
        "第二轮回复：已记录你对中文简洁回复及禁用 Emoji 的偏好。",
        compaction_summary,
        distill_json,
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        provider: Some("anthropic".into()),
        model: Some("claude-sonnet-4-6".into()),
        ephemeral: true,
        memories_dir: Some(mem_dir.clone()),
        session_title: Some(SessionTitleConfig {
            auto_enabled: false,
            model: None,
        }),
        memory_distill: Some(MemoryDistillConfig {
            auto_distill_on_compaction: true,
            model: Some("openai/gpt-4o-mini".into()),
        }),
        ..BuiltinLaunchConfig::default()
    };

    let backend = BuiltinBackend::spawn_with_client(
        repo.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm.clone(),
        ev_tx,
    );

    backend.send(AcpCommand::NewSession {
        cwd: repo.to_string_lossy().into_owned(),
    });
    let session_id = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut ev_rx).await {
            break session_id;
        }
    };

    // 发送两轮普通消息以构成可压缩历史
    for (pid, text) in [
        (1, "请记住本仓库提交前必须运行 cargo test -p sai-core"),
        (2, "我平时跨项目都偏好简洁中文回复，且禁用 Emoji"),
    ] {
        backend.send(AcpCommand::Prompt {
            prompt_id: pid,
            session_id: session_id.clone(),
            text: text.into(),
            images: Vec::new(),
        });
        loop {
            if let AcpEvent::PromptFinished { prompt_id, .. } = recv_event(&mut ev_rx).await
                && prompt_id == pid
            {
                break;
            }
        }
    }

    // 触发 `/compact` 并等待后台异步旁路提炼回执卡片
    backend.send(AcpCommand::Prompt {
        prompt_id: 3,
        session_id: session_id.clone(),
        text: "/compact".into(),
        images: Vec::new(),
    });
    let mut saw_compact_done = false;
    let mut saw_distill_card = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline && (!saw_compact_done || !saw_distill_card) {
        let ev = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
            .await
            .expect("等待压缩或提炼事件超时")
            .expect("事件通道提前关闭");
        match ev {
            AcpEvent::PromptFinished { prompt_id: 3, .. } => saw_compact_done = true,
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCall {
                        name,
                        title,
                        status,
                        output,
                        ..
                    },
                ..
            } if name == MEMORY_DISTILL_TOOL_KIND => {
                assert_eq!(status, "completed");
                assert!(
                    title.contains("项目 +1") && title.contains("全局 +1"),
                    "unexpected title: {title}"
                );
                let out = output.unwrap_or_default();
                assert!(out.contains("build-conventions") && out.contains("reply-style"));
                saw_distill_card = true;
            }
            _ => {}
        }
    }
    assert!(saw_compact_done, "未收到 /compact 结束事件");
    assert!(saw_distill_card, "未收到压缩后异步记忆提炼回执卡片");

    // 验证旁路提炼请求完全独立（空工具面、无会话缓存键、关闭推理思考、使用指定轻量模型）
    let calls = llm.calls();
    assert_eq!(
        calls.len(),
        4,
        "应产生 2 轮主对话 + 1 次压缩 + 1 次旁路提炼"
    );
    let distill_call = &calls[3];
    assert_eq!(distill_call.model_key, "openai/gpt-4o-mini");
    assert_eq!(distill_call.tools_len, 0);
    assert!(distill_call.session_id.is_none());
    assert_eq!(distill_call.cache_retention, CacheRetention::None);
    assert_eq!(distill_call.thinking_level, ThinkingLevel::Off);
    assert!(
        distill_call
            .system_prompt
            .contains("cross-session memory distiller")
    );

    // 验证项目记忆与全局记忆均已按正确目录与溯源标记落盘
    let cwd_str = repo.to_string_lossy().into_owned();
    let (p_scope, _, p_body) = read_scoped_memory(
        &mem_dir,
        Some(&cwd_str),
        "build-conventions",
        Some(MemoryScope::Project),
    )
    .unwrap();
    assert_eq!(p_scope, MemoryScope::Project);
    assert!(p_body.contains("cargo test -p sai-core"));
    assert!(p_body.contains("<!-- distilled: session="));

    let (g_scope, _, g_body) = read_scoped_memory(
        &mem_dir,
        Some(&cwd_str),
        "reply-style",
        Some(MemoryScope::Global),
    )
    .unwrap();
    assert_eq!(g_scope, MemoryScope::Global);
    assert!(g_body.contains("concise in Chinese"));
    assert!(g_body.contains("<!-- distilled: session="));

    backend.send(AcpCommand::Shutdown);
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn memory_slash_commands_manage_scopes_and_disable_distillation() {
    let ws = temp_workspace("memory-slash-distill-off");
    let repo = ws.join("cli-proj");
    let mem_dir = ws.join("memories");
    let models_path = ws.join("models.json");
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    let llm = Arc::new(DistillRecordingLlm::new(vec![
        "主回复一",
        "主回复二",
        "## Goal\nA sufficiently long compaction summary with over forty characters for testing skip.",
    ]));
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        provider: Some("anthropic".into()),
        model: Some("claude-sonnet-4-6".into()),
        models_path: Some(models_path.clone()),
        ephemeral: true,
        memories_dir: Some(mem_dir.clone()),
        session_title: Some(SessionTitleConfig {
            auto_enabled: false,
            model: None,
        }),
        memory_distill: Some(MemoryDistillConfig::default()),
        ..BuiltinLaunchConfig::default()
    };

    let backend = BuiltinBackend::spawn_with_client(
        repo.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm.clone(),
        ev_tx,
    );

    backend.send(AcpCommand::NewSession {
        cwd: repo.to_string_lossy().into_owned(),
    });
    let session_id = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut ev_rx).await {
            break session_id;
        }
    };

    let run_slash = |pid: u64, cmd: &str| {
        backend.send(AcpCommand::Prompt {
            prompt_id: pid,
            session_id: session_id.clone(),
            text: cmd.into(),
            images: Vec::new(),
        });
    };

    // 1. 通过 `/memory distill off` 关闭自动提炼并校验持久化写盘
    run_slash(10, "/memory distill off");
    let mut chunks = String::new();
    loop {
        match recv_event(&mut ev_rx).await {
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(s),
                ..
            } => chunks.push_str(&s),
            AcpEvent::PromptFinished { prompt_id: 10, .. } => break,
            _ => {}
        }
    }
    assert!(chunks.contains("已关闭压缩后自动记忆提炼"), "got: {chunks}");
    assert!(!load_memory_distill_config(Some(&models_path)).auto_distill_on_compaction);

    // 2. 通过 `/memory add` 写入项目与全局记忆，并用 `/memory list` 与 `/memory delete` 校验
    for (pid, cmd, expect) in [
        (
            11,
            "/memory add --project test-cmd Run cargo check",
            "项目记忆 `test-cmd`",
        ),
        (
            12,
            "/memory add --global editor Prefer neovim",
            "全局记忆 `editor`",
        ),
        (13, "/memory list", "test-cmd"),
        (
            14,
            "/memory delete global:editor",
            "已删除全局记忆 `editor`",
        ),
    ] {
        run_slash(pid, cmd);
        let mut out = String::new();
        loop {
            match recv_event(&mut ev_rx).await {
                AcpEvent::Update {
                    update: SessionUpdate::AgentMessageChunk(s),
                    ..
                } => out.push_str(&s),
                AcpEvent::PromptFinished { prompt_id, .. } if prompt_id == pid => break,
                _ => {}
            }
        }
        assert!(
            out.contains(expect),
            "cmd `{cmd}` expected `{expect}`, got `{out}`"
        );
    }

    // 3. 发送两轮对话并执行 `/compact`，确认关闭自动提炼后压缩成功但不再发起第 4 次旁路提炼调用
    for (pid, text) in [(15, "开始第一轮常规对话"), (16, "开始第二轮常规对话")] {
        run_slash(pid, text);
        loop {
            if let AcpEvent::PromptFinished { prompt_id, .. } = recv_event(&mut ev_rx).await
                && prompt_id == pid
            {
                break;
            }
        }
    }
    run_slash(17, "/compact");
    let mut compact_out = String::new();
    loop {
        match recv_event(&mut ev_rx).await {
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(s),
                ..
            } => compact_out.push_str(&s),
            AcpEvent::PromptFinished { prompt_id: 17, .. } => break,
            _ => {}
        }
    }
    assert!(compact_out.contains("上下文压缩完成"), "got: {compact_out}");
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        llm.calls().len(),
        3,
        "关闭自动提炼后压缩不应再发起旁路提炼调用"
    );

    backend.send(AcpCommand::Shutdown);
    let _ = std::fs::remove_dir_all(&ws);
}
