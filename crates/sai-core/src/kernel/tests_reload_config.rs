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
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamOptions, ThinkingLevel,
};
use crate::kernel::tools::BoxFuture;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

#[cfg(unix)]
#[path = "tests_reload_shell.rs"]
mod shell;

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
    seen: Mutex<Vec<(ModelSpec, LlmContext, ThinkingLevel)>>,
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

    fn seen_calls(&self) -> Vec<(ModelSpec, LlmContext, ThinkingLevel)> {
        self.seen.lock().unwrap().clone()
    }
}

impl LlmClient for RecordingMockLlm {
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
            .push((model.clone(), context.clone(), options.thinking_level));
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
    std::fs::write(
        &models_path,
        serde_json::to_string_pretty(&initial_models).unwrap(),
    )
    .unwrap();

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
    assert!(events.iter().any(|e| {
        match e {
            AcpEvent::ConfigUpdated(opts) => opts
                .iter()
                .any(|o| o.id == "model" && o.current_value == "custom/beta"),
            _ => false,
        }
    }));

    // 4. 验证第 3 次 LLM 调用（紧接 reload_config 之后）已实时应用全部新配置
    let seen = llm.seen_calls();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0].0.full_key(), "custom/alpha");
    assert_eq!(seen[0].0.base_url, "https://old.example.com/v1");
    assert!(!seen[0].1.tools.iter().any(|t| t.name == "exec"));

    let (after_model, after_ctx, _) = &seen[2];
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
    std::fs::write(
        &models_path,
        serde_json::to_string_pretty(&initial_models).unwrap(),
    )
    .unwrap();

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
    let (after_model, after_ctx, _) = seen.last().unwrap();
    assert_eq!(after_model.full_key(), "custom/alpha");
    assert_eq!(after_model.base_url, "https://stable.example.com/v1");
    let saw_parse_error = after_ctx.messages.iter().any(|m| match m {
        LlmMessage::ToolResult {
            is_error: true,
            content,
            ..
        } => content.iter().any(|b| match b {
            ContentBlock::Text { text } => {
                text.contains("解析配置文件") && text.contains("models.json")
            }
            _ => false,
        }),
        _ => false,
    });
    assert!(saw_parse_error, "坏 JSON 必须返回明确错误给模型以供修正");

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

/// 【模型请求】【热重载回归】验证已有会话和新会话分别保留自己的模型，下一次推理直接使用已保存的配置。
#[tokio::test]
async fn request_reload_preserves_current_model_and_disk_default() {
    let ws = temp_ws("request-reload");
    let path = ws.join("models.json");
    let mut file = json!({
        "defaultProvider":"relay", "defaultModel":"current",
        "providers":{"relay":{"baseUrl":"http://localhost/v1", "models":[{"id":"current"},{"id":"next"}]}}
    });
    std::fs::write(&path, file.to_string()).unwrap();
    let llm = Arc::new(RecordingMockLlm::new(vec![
        RecordingMockLlm::text("first"),
        RecordingMockLlm::text("second"),
    ]));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let cwd = ws.to_string_lossy().into_owned();
    let backend = BuiltinBackend::spawn_with_clients(
        cwd.clone(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            models_path: Some(path.clone()),
            ..Default::default()
        },
        llm.clone(),
        None,
        tx,
    );
    // 1. 【模型请求】【保存配置】在会话建立后更新默认模型和两级请求参数
    backend.send(AcpCommand::NewSession { cwd: cwd.clone() });
    let sid = wait_session_ready(&mut rx).await;
    file["defaultModel"] = json!("next");
    file["providers"]["relay"]["maxRetries"] = json!(2);
    file["providers"]["relay"]["models"][0]["maxRetries"] = json!(0);
    std::fs::write(&path, file.to_string()).unwrap();
    backend.send(AcpCommand::SetConfigOption {
        session_id: sid.clone(),
        config_id: "__reload_models__".into(),
        value: String::new(),
    });
    // 2. 【模型请求】【检查路由】当前会话沿用原模型，新会话使用磁盘默认值
    for prompt_id in [1, 2] {
        let session_id = if prompt_id == 1 {
            sid.clone()
        } else {
            backend.send(AcpCommand::NewSession { cwd: cwd.clone() });
            wait_session_ready(&mut rx).await
        };
        backend.send(AcpCommand::Prompt {
            prompt_id,
            session_id,
            text: "test".into(),
            images: vec![],
        });
        let (_, events) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            collect_prompt_events(&mut rx, prompt_id),
        )
        .await
        .unwrap();
        if prompt_id == 1 {
            assert!(events.iter().any(|ev| matches!(ev,
                AcpEvent::Update { session_id, update: SessionUpdate::ConfigOptions(options) }
                if session_id == &sid && options.iter().any(|o| o.id == "model" && o.current_value == "relay/current")
            )));
        }
    }
    let calls = llm.seen_calls();
    assert_eq!(calls[0].0.id, "current");
    assert_eq!(calls[0].0.request.max_retries, Some(0));
    assert_eq!(calls[1].0.id, "next");
    assert_eq!(calls[1].0.request.max_retries, Some(2));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), file.to_string());
    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(ws);
}

/// 【命令行】【恢复覆盖】用实际推理参数核对启动选择、历史隔离与首次发送时的持久化。
#[tokio::test]
async fn launch_selection_applies_only_to_the_requested_history_and_persists_on_send() {
    use crate::kernel::session::{SessionEntryKind, SessionTree, jsonl_store::JsonlSessionStore};

    let ws = temp_ws("launch-selection");
    let cwd = ws.to_string_lossy().into_owned();
    let sessions = ws.join("sessions");
    let store = JsonlSessionStore::new(sessions.clone());
    let models = ws.join("models.json");
    let data = json!({"defaultProvider":"relay", "defaultModel":"old", "providers":{
        "relay": {"baseUrl":"http://localhost/v1", "models":[
            {"id":"old", "thinkingLevels":["off","low"]},
            {"id":"org/new:low", "thinkingLevels":["off","high"]}
        ]}
    }})
    .to_string();
    std::fs::write(&models, &data).unwrap();
    // 1. 【命令行】【准备历史】两个会话原本使用同一模型和等级
    for id in ["chosen", "other"] {
        let mut history = SessionTree::new(cwd.clone(), None);
        history.header.id = id.into();
        history.append(SessionEntryKind::ModelChange {
            provider: "relay".into(),
            model_id: "old".into(),
        });
        history.append(SessionEntryKind::ThinkingLevelChange {
            level: ThinkingLevel::Low,
        });
        history.append(SessionEntryKind::Message {
            message: super::build_user_llm_message("previous".into(), vec![]),
        });
        store.create(&history).unwrap();
    }
    let llm = Arc::new(RecordingMockLlm::new(vec![
        RecordingMockLlm::text("first"),
        RecordingMockLlm::text("second"),
        RecordingMockLlm::text("third"),
    ]));
    let launch = BuiltinLaunchConfig {
        models_path: Some(models.clone()),
        sessions_dir: Some(sessions),
        personal_root: Some(ws.clone()),
        model: Some("relay/org/new:low".into()),
        thinking: Some(ThinkingLevel::High),
        resume_override: Some("chosen".into()),
        ..Default::default()
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_client(cwd.clone(), vec![], launch, llm.clone(), tx);
    // 2. 【命令行】【发送请求】首次恢复时不改动文件，真实发送后才更新当前分支
    for (i, id) in ["chosen", "other", ""].into_iter().enumerate() {
        let prompt_id = i as u64 + 1;
        let expected = if id == "other" {
            ("old", ThinkingLevel::Low)
        } else {
            ("org/new:low", ThinkingLevel::High)
        };
        if id.is_empty() {
            backend.send(AcpCommand::NewSession { cwd: cwd.clone() });
        } else {
            backend.send(AcpCommand::LoadSession {
                session_id: id.into(),
                cwd: cwd.clone(),
            });
        }
        let timeout = std::time::Duration::from_secs(5);
        let sid = tokio::time::timeout(timeout, wait_session_ready(&mut rx))
            .await
            .unwrap();
        if !id.is_empty() {
            assert_eq!(
                store.load(&sid, None).unwrap().1.build_context().thinking,
                Some(ThinkingLevel::Low)
            );
        }
        backend.send(AcpCommand::Prompt {
            prompt_id,
            session_id: sid.clone(),
            text: "next".into(),
            images: vec![],
        });
        tokio::time::timeout(timeout, collect_prompt_events(&mut rx, prompt_id))
            .await
            .unwrap();
        let calls = llm.seen_calls();
        assert_eq!(calls[i].0.id, expected.0);
        assert_eq!(calls[i].2, expected.1);
        let saved = store.load(&sid, Some(&cwd)).unwrap().1.build_context();
        assert_eq!(saved.model.unwrap().1, expected.0);
        assert_eq!(saved.thinking, Some(expected.1));
    }
    assert_eq!(std::fs::read_to_string(models).unwrap(), data);
    backend.shutdown().await;
    std::fs::remove_dir_all(ws).unwrap();
}
