// Jev 测试夹具。
#![allow(dead_code, unused_imports)]
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, AuditEscalationKind, SessionUpdate};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamOptions,
};
use crate::kernel::jev::client::{JevEvaluator, SystemOneReply};
use crate::kernel::jev::{JevAuditConfig, JevConfig};
use crate::kernel::tools::BoxFuture;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

pub(super) fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-jev-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub(super) type JevStepFn =
    Box<dyn Fn(&Value, &Map<String, Value>) -> Result<SystemOneReply> + Send + Sync>;

pub(super) struct MockJevEvaluator {
    steps: Mutex<VecDeque<JevStepFn>>,
    calls: Mutex<Vec<(Value, Map<String, Value>)>>,
}

impl MockJevEvaluator {
    pub(super) fn new(steps: Vec<JevStepFn>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
            calls: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn calls(&self) -> Vec<(Value, Map<String, Value>)> {
        self.calls.lock().unwrap().clone()
    }
}

impl JevEvaluator for MockJevEvaluator {
    fn evaluate<'a>(
        &'a self,
        state: &'a Value,
        questions: Map<String, Value>,
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<SystemOneReply>> {
        self.calls
            .lock()
            .unwrap()
            .push((state.clone(), questions.clone()));
        let step = self.steps.lock().unwrap().pop_front();
        let res = match step {
            Some(f) => f(state, &questions),
            None => Ok(SystemOneReply {
                answers: Map::new(),
                model: Some("mock-jev".into()),
            }),
        };
        Box::pin(async move { res })
    }
}

pub(super) type LlmStepFn = Box<dyn Fn(&ModelSpec, &LlmContext) -> AssistantMessage + Send + Sync>;

pub(super) struct MockLlm {
    steps: Mutex<VecDeque<LlmStepFn>>,
    seen: Mutex<Vec<LlmContext>>,
}

impl MockLlm {
    pub(super) fn new(steps: Vec<LlmStepFn>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
            seen: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn tool(id: &str, name: &str, args: Value) -> LlmStepFn {
        let id = id.to_string();
        let name = name.to_string();
        Box::new(move |model, _ctx| AssistantMessage {
            content: vec![ContentBlock::ToolCall {
                id: id.clone(),
                name: name.clone(),
                arguments: args.clone(),
                raw_arguments: None,
            }],
            api: model.api,
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: LlmUsage {
                input: 30,
                output: 10,
                total_tokens: 40,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 1,
        })
    }

    pub(super) fn text(body: &str) -> LlmStepFn {
        let b = body.to_string();
        Box::new(move |model, _ctx| AssistantMessage {
            content: vec![ContentBlock::Text { text: b.clone() }],
            api: model.api,
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: LlmUsage {
                input: 30,
                output: 10,
                total_tokens: 40,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        })
    }

    pub(super) fn seen_contexts(&self) -> Vec<LlmContext> {
        self.seen.lock().unwrap().clone()
    }
}

impl LlmClient for MockLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, AssistantMessage> {
        self.seen.lock().unwrap().push(context.clone());
        let step = self.steps.lock().unwrap().pop_front();
        let msg = match step {
            Some(f) => f(model, context),
            None => Self::text("ok")(model, context),
        };
        Box::pin(async move {
            if let Some(tx) = delta_tx {
                let t = msg.joined_text();
                if !t.is_empty() {
                    let _ = tx.send(StreamDelta::Text(t));
                }
            }
            msg
        })
    }
}

pub(super) async fn wait_session_ready(rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> String {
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

pub(super) async fn collect_prompt_events(
    rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
    target_pid: u64,
) -> (String, Vec<AcpEvent>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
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
