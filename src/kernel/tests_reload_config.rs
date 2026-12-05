//! 【内置内核】【配置校验与无重启热重载回归测试】验证：
//! 1. 模型通过 `write`/`edit` 修改 `models.json` 后调用 `reload_config`：同回合内立即生效新模型、
//!    `baseUrl`、`contextLimit`、`tools.mode = code_mode`（`exec`/`wait` 即时出现）与 `instructionFile` 增量注入，
//!    并广播 `ConfigUpdated` 与 `HostConfigReloaded`；
//! 2. 配置文件含坏 JSON 时 `reload_config` 返回精准报错且不破坏现有运行态，同时支持 `validate_only` 预检；
//! 3. 前端宿主 `App` 响应 `HostConfigReloaded` 与 `apply_reloaded_user_prefs` 实时更新主题、布局与偏好状态。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::app::{App, QueuedMode, UserPrefs};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamOptions,
};
use crate::kernel::tools::BoxFuture;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};
use crate::theme::{self, ThemePreset};
use crate::ui::rows::ToolLabelStyle;

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-reload-cfg-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

type StepFn = Box<dyn Fn(&ModelSpec, &LlmContext) -> AssistantMessage + Send + Sync>;

struct RecordingMockLlm {
    steps: Mutex<VecDeque<StepFn>>,
    seen: Mutex<Vec<(ModelSpec, LlmContext)>>,
}

impl RecordingMockLlm {
    fn new(steps: Vec<StepFn>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn text(body: impl Into<String>) -> StepFn {
        let body = body.into();
        Box::new(move |spec, _| AssistantMessage {
            content: vec![ContentBlock::Text { text: body.clone() }],
            api: spec.api,
            provider: spec.provider.clone(),
            model: spec.id.clone(),
            usage: LlmUsage {
                input: 100,
                output: 20,
                total_tokens: 120,
                ..Default::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: chrono::Utc::now().timestamp_millis(),
        })
    }

    fn tool_calls(calls: Vec<(&'static str, &'static str, Value)>) -> StepFn {
        Box::new(move |spec, _| AssistantMessage {
            content: calls
                .iter()
                .map(|(id, name, args)| ContentBlock::ToolCall {
                    id: (*id).to_string(),
                    name: (*name).to_string(),
                    arguments: args.clone(),
                    raw_arguments: None,
                })
                .collect(),
            api: spec.api,
            provider: spec.provider.clone(),
            model: spec.id.clone(),
            usage: LlmUsage {
                input: 120,
                output: 30,
                total_tokens: 150,
                ..Default::default()
            },
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: chrono::Utc::now().timestamp_millis(),
        })
    }

    fn seen_calls(&self) -> Vec<(ModelSpec, LlmContext)> {
        self.seen.lock().unwrap().clone()
    }
}

impl LlmClient for RecordingMockLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, AssistantMessage> {
        self.seen
            .lock()
            .unwrap()
            .push((model.clone(), context.clone()));
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("RecordingMockLlm ran out of steps");
        let msg = step(model, context);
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

async fn wait_session_ready(ev_rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> String {
    while let Some(ev) = ev_rx.recv().await {
        if let AcpEvent::SessionReady { session_id, .. } = ev {
            return session_id;
        }
    }
    panic!("event channel closed before SessionReady");
}

async fn collect_prompt_events(
    ev_rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
    target_id: u64,
) -> (String, Vec<AcpEvent>) {
    let mut text = String::new();
    let mut events = Vec::new();
    while let Some(ev) = ev_rx.recv().await {
        match &ev {
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            } => text.push_str(chunk),
            AcpEvent::PromptFinished { prompt_id, .. } if *prompt_id == target_id => {
                events.push(ev);
                break;
            }
            _ => {}
        }
        events.push(ev);
    }
    (text, events)
}

#[tokio::test]
async fn model_edits_models_json_and_hot_reloads_all_runtime_settings_e2e() {
    let ws = temp_ws("e2e-apply");
    let models_path = ws.join("models.json");
    let rules_path = ws.join("hot-rules.md");

    // 1. 写入初始 models.json（仅含 custom/alpha，direct 模式，无指令文件）
    let initial_models = json!({
        "defaultProvider": "custom",
        "defaultModel": "alpha",
        "providers": {
            "custom": {
                "api": "openai-completions",
                "baseUrl": "https://old.example.com/v1",
                "apiKey": "sk-old",
                "models": [
                    { "id": "alpha", "name": "Alpha V1", "contextWindow": 128000 }
                ]
            }
        }
    });
    std::fs::write(&models_path, serde_json::to_string_pretty(&initial_models).unwrap()).unwrap();

    // 2. 准备模型要写入的新 models.json（新增 custom/beta、256k 上下文、开启 code_mode 与新 instructionFile）
    let updated_models = json!({
        "defaultProvider": "custom",
        "defaultModel": "beta",
        "instructionFile": rules_path.to_string_lossy(),
        "tools": {
            "mode": "code_mode"
        },
        "providers": {
            "custom": {
                "api": "openai-completions",
                "baseUrl": "https://new.example.com/v1",
                "apiKey": "sk-new",
                "models": [
                    { "id": "alpha", "name": "Alpha V1", "contextWindow": 128000 },
                    { "id": "beta", "name": "Beta V2", "contextWindow": 256000 }
                ]
            }
        }
    });

    let llm = Arc::new(RecordingMockLlm::new(vec![
        // Step 1: 检索并解锁 reload_config
        RecordingMockLlm::tool_calls(vec![(
            "s1",
            "tool_search",
            json!({ "query": "reload config models.json" }),
        )]),
        // Step 2: 同批先写新指令文件与新 models.json，再 validate_only 与正式热重载切到 custom/beta
        RecordingMockLlm::tool_calls(vec![
            (
                "w1",
                "write",
                json!({
                    "path": rules_path.to_string_lossy(),
                    "content": "HOT_RELOADED_RULE_MARKER: always run tests"
                }),
            ),
            (
                "w2",
                "write",
                json!({
                    "path": models_path.to_string_lossy(),
                    "content": serde_json::to_string_pretty(&updated_models).unwrap()
                }),
            ),
            (
                "v1",
                "invoke_tool",
                json!({
                    "tool_name": "reload_config",
                    "arguments": { "validate_only": true }
                }),
            ),
            (
                "r1",
                "invoke_tool",
                json!({
                    "tool_name": "reload_config",
                    "arguments": { "target_model": "custom/beta" }
                }),
            ),
        ]),
        // Step 3: 验证同回合内下一步已切至新模型、新工具集与新指令文件增量
        RecordingMockLlm::text("configuration hot-reloaded"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            models_path: Some(models_path.clone()),
            default_mode: Some(ExecutionMode::Yolo),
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
        text: "update models.json and reload config".into(),
        images: Vec::new(),
    });
    let (reply, events) = collect_prompt_events(&mut ev_rx, 1).await;
    assert!(reply.contains("configuration hot-reloaded"));

    // 3. 验证事件流广播了更新后的 ConfigUpdated 与 HostConfigReloaded
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AcpEvent::HostConfigReloaded)),
        "热重载成功后必须广播 AcpEvent::HostConfigReloaded"
    );
    assert!(events.iter().any(|e| match e {
        AcpEvent::ConfigUpdated(opts) => opts
            .iter()
            .any(|o| o.id == "model" && o.current_value == "custom/beta"),
        _ => false,
    }));

    // 4. 验证第 3 次 LLM 调用（紧接 reload_config 之后）已实时应用全部新配置
    let seen = llm.seen_calls();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0].0.full_key(), "custom/alpha");
    assert_eq!(seen[0].0.base_url, "https://old.example.com/v1");
    assert!(!seen[0].1.tools.iter().any(|t| t.name == "exec"));

    let (after_model, after_ctx) = &seen[2];
    assert_eq!(after_model.full_key(), "custom/beta");
    assert_eq!(after_model.base_url, "https://new.example.com/v1");
    assert_eq!(after_model.effective_context_window(), 256_000);
    assert!(
        after_ctx.tools.iter().any(|t| t.name == "exec")
            && after_ctx.tools.iter().any(|t| t.name == "wait"),
        "tools.mode=code_mode 热重载后下一次模型步应立即可见 exec/wait"
    );
    let saw_instruction_delta = after_ctx.messages.iter().any(|m| match m {
        LlmMessage::User { content, .. } => content.iter().any(|b| match b {
            ContentBlock::Text { text } => {
                text.contains("<runtime-context kind=\"delta\">")
                    && text.contains("HOT_RELOADED_RULE_MARKER")
            }
            _ => false,
        }),
        _ => false,
    });
    assert!(
        saw_instruction_delta,
        "热重载新 instructionFile 后下一次模型步应收到 <runtime-context kind=\"delta\"> 增量"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn reload_config_rejects_invalid_json_without_corrupting_live_state() {
    let ws = temp_ws("bad-json");
    let models_path = ws.join("models.json");
    let initial_models = json!({
        "defaultProvider": "custom",
        "defaultModel": "alpha",
        "providers": {
            "custom": {
                "api": "openai-completions",
                "baseUrl": "https://stable.example.com/v1",
                "apiKey": "sk-stable",
                "models": [
                    { "id": "alpha", "name": "Alpha", "contextWindow": 128000 }
                ]
            }
        }
    });
    std::fs::write(&models_path, serde_json::to_string_pretty(&initial_models).unwrap()).unwrap();

    let llm = Arc::new(RecordingMockLlm::new(vec![
        RecordingMockLlm::tool_calls(vec![(
            "s1",
            "tool_search",
            json!({ "query": "reload_config" }),
        )]),
        RecordingMockLlm::tool_calls(vec![
            (
                "w1",
                "write",
                json!({
                    "path": models_path.to_string_lossy(),
                    "content": "{ invalid json ,,"
                }),
            ),
            (
                "r1",
                "invoke_tool",
                json!({
                    "tool_name": "reload_config",
                    "arguments": {}
                }),
            ),
        ]),
        RecordingMockLlm::text("detected invalid json"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            models_path: Some(models_path.clone()),
            default_mode: Some(ExecutionMode::Yolo),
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
        text: "break models.json and try reload".into(),
        images: Vec::new(),
    });
    let (_, events) = collect_prompt_events(&mut ev_rx, 1).await;

    // 1. 坏配置不得触发 HostConfigReloaded
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AcpEvent::HostConfigReloaded))
    );

    // 2. 工具结果必须报错且指明解析失败，同时当前在线模型保持稳定未被覆盖
    let seen = llm.seen_calls();
    let (after_model, after_ctx) = seen.last().unwrap();
    assert_eq!(after_model.full_key(), "custom/alpha");
    assert_eq!(after_model.base_url, "https://stable.example.com/v1");
    let saw_parse_error = after_ctx.messages.iter().any(|m| match m {
        LlmMessage::ToolResult {
            is_error: true,
            content,
            ..
        } => content.iter().any(|b| match b {
            ContentBlock::Text { text } => text.contains("解析配置文件") && text.contains("models.json"),
            _ => false,
        }),
        _ => false,
    });
    assert!(saw_parse_error, "坏 JSON 必须返回明确错误给模型以供修正");

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn app_host_config_reloaded_applies_prefs_and_notifies_toast() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/repo/sai-agent".into(), None, true, false);
    app.connecting = false;

    let new_prefs = UserPrefs {
        theme: ThemePreset::Nord.id().to_string(),
        paint_bg: false,
        show_sidebar: false,
        queued_mode: QueuedMode::SendImmediately,
        tool_labels: ToolLabelStyle::Semantic,
        thought_compact: true,
        todos_compact: false,
        thought_level: Some("high".into()),
        execution_mode: Some("plan".into()),
        wechat_enabled: false,
        instruction_file: Some("~/custom-rules.md".into()),
    };
    app.apply_reloaded_user_prefs(new_prefs);
    assert_eq!(theme::current_theme_id(), ThemePreset::Nord.id());
    assert!(!theme::paint_bg());
    assert!(!app.show_sidebar);
    assert_eq!(app.queued_mode, QueuedMode::SendImmediately);
    assert_eq!(app.tool_labels, ToolLabelStyle::Semantic);
    assert!(app.thought_compact);
    assert!(!app.todos_compact);
    assert_eq!(app.preferred_thought_level.as_deref(), Some("high"));
    assert_eq!(app.instruction_file.as_deref(), Some("~/custom-rules.md"));

    app.handle_acp_event(AcpEvent::HostConfigReloaded);
    let toast_msg = app.toast.as_ref().map(|(m, err, _)| (m.as_str(), *err));
    assert_eq!(
        toast_msg,
        Some(("已重载配置（models / prefs / themes）", false))
    );
}
