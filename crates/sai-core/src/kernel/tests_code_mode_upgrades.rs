//! 【内置内核】【Code Mode 增强能力端到端测试】验证从 OpenCode 借鉴落地的 7 项核心升级：
//! 1. `// @input: name <<'END'` Heredoc 零转义输入块与行号对齐；
//! 2. `tools.<namespace>.<name>` 树形命名空间别名与脚本级聚合 Diff；
//! 3. 多步脚本中途报错的失败归因诊断（`Failed call` + `Other calls completed`）；
//! 4. 静态恒定 `exec` 描述 + `<runtime-context>` 增量 `<code-mode-catalog>` / `<code-mode-catalog-delta>`；
//! 5. MCP 反套娃 `DirectModelOnly` 策略与 30s 默认 yield；
//! 6. 沙箱内 `tools.llm(...)` 无工具轻量结构化输出与 Schema 校验单次纠错重试。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::{
    AssistantMessage, CacheRetention, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage,
    ModelSpec, StopReason, StreamDelta, StreamOptions,
};
use crate::kernel::tools::exposure::{
    DEFAULT_CODE_MODE_YIELD_MS, ToolExposure, ToolMode, ToolPolicyConfig,
};
use crate::kernel::tools::router::ToolRouter;
use crate::kernel::tools::{
    BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRegistry, ToolRisk,
};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-cm-upgrade-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

type StepFn =
    Box<dyn Fn(&ModelSpec, &LlmContext, &StreamOptions) -> AssistantMessage + Send + Sync>;

struct UpgradeMockLlm {
    steps: Mutex<VecDeque<StepFn>>,
    seen: Mutex<Vec<(LlmContext, StreamOptions)>>,
}

impl UpgradeMockLlm {
    fn new(steps: Vec<StepFn>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn tool_calls(calls: Vec<(&str, &str, Value)>) -> StepFn {
        let owned: Vec<(String, String, Value)> = calls
            .into_iter()
            .map(|(id, name, args)| (id.to_string(), name.to_string(), args))
            .collect();
        Box::new(move |model, _ctx, _opts| AssistantMessage {
            content: owned
                .iter()
                .map(|(id, name, args)| ContentBlock::ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: args.clone(),
                    raw_arguments: None,
                })
                .collect(),
            api: model.api,
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: LlmUsage {
                input: 40,
                output: 10,
                total_tokens: 50,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 1,
        })
    }

    fn text(body: &str) -> StepFn {
        let b = body.to_string();
        Box::new(move |model, _ctx, _opts| AssistantMessage {
            content: vec![ContentBlock::Text { text: b.clone() }],
            api: model.api,
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: LlmUsage {
                input: 40,
                output: 10,
                total_tokens: 50,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        })
    }

    fn seen_calls(&self) -> Vec<(LlmContext, StreamOptions)> {
        self.seen.lock().unwrap().clone()
    }
}

impl LlmClient for UpgradeMockLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, AssistantMessage> {
        self.seen
            .lock()
            .unwrap()
            .push((context.clone(), options.clone()));
        let step = self.steps.lock().unwrap().pop_front();
        let msg = match step {
            Some(f) => f(model, context, options),
            None => Self::text("done")(model, context, options),
        };
        Box::pin(async move {
            if let Some(tx) = delta_tx {
                let text = msg.joined_text();
                if !text.is_empty() {
                    let _ = tx.send(StreamDelta::Text(text));
                }
            }
            msg
        })
    }
}

async fn wait_session_ready(rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let evt = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("SessionReady timeout")
            .expect("channel closed");
        if let AcpEvent::SessionReady { session_id, .. } = evt {
            return session_id;
        }
    }
}

async fn collect_until_prompt_finished(
    rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
    target_pid: u64,
) -> (String, Vec<AcpEvent>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut text = String::new();
    let mut events = Vec::new();
    loop {
        let evt = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("PromptFinished timeout")
            .expect("channel closed");
        if let AcpEvent::Update {
            update: SessionUpdate::AgentMessageChunk(chunk),
            ..
        } = &evt
        {
            text.push_str(chunk);
        }
        let done = matches!(
            &evt,
            AcpEvent::PromptFinished { prompt_id, .. } if *prompt_id == target_pid
        );
        events.push(evt);
        if done {
            return (text, events);
        }
    }
}

fn collect_exec_tool_results(ctx: &LlmContext) -> Vec<(bool, String)> {
    ctx.messages
        .iter()
        .filter_map(|m| match m {
            LlmMessage::ToolResult {
                tool_name,
                is_error,
                content,
                ..
            } if tool_name == "exec" => Some((
                *is_error,
                content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            )),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn heredoc_inputs_namespace_aliases_and_aggregated_exec_diffs() {
    let ws = temp_ws("heredoc-diff");
    std::fs::write(ws.join("target.txt"), "stage-0").unwrap();

    let script = "\
// @input: note <<'RAW_DOC'
Run `npm run ${task}` from C:\\work\\app
\"double\" and 'single'
RAW_DOC
await tools.core.write({ path: 'raw.md', content: inputs.note });
await tools.core.edit({ path: 'target.txt', old_text: 'stage-0', new_text: 'stage-1' });
await tools.edit({ path: 'target.txt', old_text: 'stage-1', new_text: 'stage-2' });
const hasNs = ALL_TOOLS.some(t => t.name === 'read' && t.namespace === 'core');
const hasShortAlias = typeof tools.memory?.search === 'function' && typeof tools.utility?.clock_now === 'function';
text('hasNs=' + hasNs + ',short=' + hasShortAlias);
";

    let llm = Arc::new(UpgradeMockLlm::new(vec![
        UpgradeMockLlm::tool_calls(vec![("e1", "exec", json!({ "code": script }))]),
        UpgradeMockLlm::text("heredoc and diffs ok"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            tool_policy: Some(ToolPolicyConfig {
                mode: ToolMode::CodeMode,
                ..ToolPolicyConfig::default()
            }),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        None,
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "write via heredoc and edit twice".into(),
        images: Vec::new(),
    });
    let (reply, events) = collect_until_prompt_finished(&mut ev_rx, 1).await;
    assert!(reply.contains("heredoc and diffs ok"));

    // 1. 验证 Heredoc 原文零转义落盘以及两次连续 edit 生效
    let raw_md = std::fs::read_to_string(ws.join("raw.md")).unwrap();
    assert_eq!(
        raw_md,
        "Run `npm run ${task}` from C:\\work\\app\n\"double\" and 'single'"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("target.txt")).unwrap(),
        "stage-2"
    );

    // 2. 验证外层 `exec` 的 ACP ToolCallUpdate 携带按文件聚合后的净 Diff（target.txt: stage-0 -> stage-2）
    let exec_diffs: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCallUpdate {
                        call_id,
                        status: Some(st),
                        diffs,
                        ..
                    },
                ..
            } if call_id == "e1" && st == "completed" => Some(diffs.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    let target_diff = exec_diffs
        .iter()
        .find(|d| d.path.ends_with("target.txt"))
        .expect("exec 终态事件应携带 target.txt 的脚本级聚合 Diff");
    assert_eq!(target_diff.old_text, "stage-0");
    assert_eq!(target_diff.new_text, "stage-2");

    let seen = llm.seen_calls();
    let results = collect_exec_tool_results(&seen[1].0);
    assert!(
        results
            .iter()
            .any(|(err, txt)| !err && txt.contains("hasNs=true,short=true")),
        "期望命名空间元数据与短别名均生效: {results:?}"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn partial_failure_attribution_reports_failed_and_completed_calls() {
    let ws = temp_ws("partial-fail");
    let script = "\
await tools.write({ path: 'a.txt', content: 'ok1' });
await tools.write({ path: 'b.txt', content: 'ok2' });
await tools.read({ path: 'does_not_exist_999.txt' });
";
    let llm = Arc::new(UpgradeMockLlm::new(vec![
        UpgradeMockLlm::tool_calls(vec![("e1", "exec", json!({ "code": script }))]),
        UpgradeMockLlm::text("handled error"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            tool_policy: Some(ToolPolicyConfig {
                mode: ToolMode::CodeMode,
                ..ToolPolicyConfig::default()
            }),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        None,
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "trigger partial failure".into(),
        images: Vec::new(),
    });
    let _ = collect_until_prompt_finished(&mut ev_rx, 1).await;

    let seen = llm.seen_calls();
    let results = collect_exec_tool_results(&seen[1].0);
    assert_eq!(results.len(), 1);
    assert!(results[0].0, "脚本报错时 is_error 必须为 true");
    assert!(
        results[0].1.contains("Failed call: read("),
        "多步脚本失败应输出具体失败调用: {}",
        results[0].1
    );
    assert!(
        results[0]
            .1
            .contains("Other calls completed: 2. A failed script doesn't undo them."),
        "多步脚本失败应明确告知已完成调用不会被撤销: {}",
        results[0].1
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn static_exec_description_and_delta_catalog_preserve_kv_cache() {
    let ws = temp_ws("static-desc-delta");
    let llm = Arc::new(UpgradeMockLlm::new(vec![
        UpgradeMockLlm::text("turn 1 ok"),
        UpgradeMockLlm::text("turn 2 ok"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            tool_policy: Some(ToolPolicyConfig {
                mode: ToolMode::CodeMode,
                ..ToolPolicyConfig::default()
            }),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        None,
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "first turn".into(),
        images: Vec::new(),
    });
    let _ = collect_until_prompt_finished(&mut ev_rx, 1).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 2,
        session_id: sid,
        text: "second turn".into(),
        images: Vec::new(),
    });
    let _ = collect_until_prompt_finished(&mut ev_rx, 2).await;

    let seen = llm.seen_calls();
    assert_eq!(seen.len(), 2);

    // 1. `exec` 工具描述完全静态（不再内联动态 `Enabled tools.* declarations:` 列表）且两轮字节恒定
    let exec0 = seen[0].0.tools.iter().find(|t| t.name == "exec").unwrap();
    let exec1 = seen[1].0.tools.iter().find(|t| t.name == "exec").unwrap();
    assert_eq!(exec0.description, exec1.description);
    assert!(
        !exec0
            .description
            .contains("Enabled `tools.*` declarations:")
    );
    assert!(exec0.description.contains("<code-mode-catalog>"));

    // 2. 首轮 `<runtime-context>` 包含 `<code-mode-catalog>`，第二轮未变化时不重复注入
    let catalog_occurrences = |ctx: &LlmContext| -> usize {
        ctx.messages
            .iter()
            .filter_map(|m| match m {
                LlmMessage::User { content, .. } => Some(
                    content
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                _ => None,
            })
            .filter(|txt| txt.contains("<code-mode-catalog>"))
            .count()
    };
    assert_eq!(catalog_occurrences(&seen[0].0), 1);
    assert_eq!(
        catalog_occurrences(&seen[1].0),
        1,
        "工具目录未变化时第二轮不得重复注入 <code-mode-catalog>"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn sandbox_tools_llm_validates_schema_and_retries_once() {
    let ws = temp_ws("sandbox-llm");
    let script = "\
const res = await tools.llm({
  prompt: 'classify bug',
  schema: {
    type: 'object',
    required: ['category', 'priority'],
    properties: {
      category: { type: 'string' },
      priority: { type: 'integer' }
    }
  }
});
text(res.category + ':' + res.priority);
";
    // 队列顺序：
    // 0: 主模型调用 exec
    // 1: 沙箱内 tools.llm 首次返回缺少 priority 字段的 JSON（触发 Schema 纠错重试）
    // 2: 沙箱内 tools.llm 第二次返回带围栏的合法 JSON
    // 3: 主模型收尾回复
    let llm = Arc::new(UpgradeMockLlm::new(vec![
        UpgradeMockLlm::tool_calls(vec![("e1", "exec", json!({ "code": script }))]),
        UpgradeMockLlm::text(r#"{"category": "bug"}"#),
        UpgradeMockLlm::text("```json\n{\"category\": \"bug\", \"priority\": 1}\n```"),
        UpgradeMockLlm::text("classified"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            tool_policy: Some(ToolPolicyConfig {
                mode: ToolMode::CodeMode,
                ..ToolPolicyConfig::default()
            }),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        None,
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "run tools.llm".into(),
        images: Vec::new(),
    });
    let (reply, _) = collect_until_prompt_finished(&mut ev_rx, 1).await;
    assert!(reply.contains("classified"));

    let seen = llm.seen_calls();
    assert_eq!(seen.len(), 4);
    // 验证沙箱 tools.llm 请求均为空工具面且关闭缓存键，不污染主对话前缀缓存
    assert!(seen[1].0.tools.is_empty());
    assert_eq!(seen[1].1.cache_retention, CacheRetention::None);
    assert!(seen[2].0.tools.is_empty());
    assert_eq!(seen[2].1.cache_retention, CacheRetention::None);

    let results = collect_exec_tool_results(&seen[3].0);
    assert!(
        results
            .iter()
            .any(|(err, txt)| !err && txt.contains("bug:1")),
        "tools.llm 经纠错重试后应返回校验通过的结构化 JSON 对象: {results:?}"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

struct DummyExternalMcpTool(&'static str);

impl KernelTool for DummyExternalMcpTool {
    fn name(&self) -> &'static str {
        self.0
    }
    fn description(&self) -> &'static str {
        "External MCP tool"
    }
    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }
    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        _args: Value,
        _ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async { ToolOutput::ok_text("ok") })
    }
}

#[test]
fn mcp_anti_nesting_policy_keeps_self_codemode_servers_direct_only_and_yield_is_30s() {
    assert_eq!(DEFAULT_CODE_MODE_YIELD_MS, 30_000);

    let mut reg = ToolRegistry::default_coding_tools();
    reg.register(Arc::new(DummyExternalMcpTool("mcp__posthog__execute")));
    reg.register(Arc::new(DummyExternalMcpTool("custom_sandbox_runner")));

    let policy = ToolPolicyConfig {
        mode: ToolMode::CodeModeOnly,
        direct_only_tools: vec!["custom_sandbox_runner".into()],
        ..ToolPolicyConfig::default()
    };
    assert_eq!(
        policy.resolve_exposure("mcp__posthog__execute", ToolExposure::Direct, false),
        ToolExposure::DirectModelOnly
    );
    assert_eq!(
        policy.resolve_exposure("custom_sandbox_runner", ToolExposure::Direct, false),
        ToolExposure::DirectModelOnly
    );

    let router = ToolRouter::build(&reg, &policy, false);
    let top_names = router.direct_names();
    assert!(top_names.contains(&"mcp__posthog__execute"));
    assert!(top_names.contains(&"custom_sandbox_runner"));
    assert!(
        router
            .resolve_code_mode_nested("mcp__posthog__execute")
            .is_err(),
        "反套娃 MCP 工具严禁再包进 Code Mode tools.*"
    );
    assert!(
        router
            .resolve_code_mode_nested("custom_sandbox_runner")
            .is_err(),
        "显式 direct_only_tools 严禁再包进 Code Mode tools.*"
    );
}
