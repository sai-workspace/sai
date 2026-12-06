// 端到端测试脚本化 LLM 夹具。
#![allow(dead_code, unused_imports)]
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate, resolve_acp_spec};
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmUsage, ModelSpec, StopReason,
    StreamDelta, StreamFuture, StreamOptions,
};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

pub(super) type MockStep = Box<
    dyn Fn(&ModelSpec, &LlmContext, Option<&mpsc::UnboundedSender<StreamDelta>>) -> AssistantMessage
        + Send
        + Sync,
>;

pub(super) struct ScriptedLlm {
    steps: Mutex<VecDeque<MockStep>>,
    pub(super) seen_contexts: Mutex<Vec<LlmContext>>,
    pub(super) seen_options: Mutex<Vec<StreamOptions>>,
}

impl ScriptedLlm {
    pub(super) fn new(steps: Vec<MockStep>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            seen_contexts: Mutex::new(Vec::new()),
            seen_options: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn text_reply(text: &str) -> MockStep {
        let t = text.to_string();
        Box::new(move |model, _ctx, delta_tx| {
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Text(t.clone()));
            }
            AssistantMessage {
                content: vec![ContentBlock::Text { text: t.clone() }],
                api: model.api,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: LlmUsage {
                    input: 120,
                    output: 30,
                    total_tokens: 150,
                    ..LlmUsage::default()
                },
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 1,
            }
        })
    }

    pub(super) fn tool_call_reply(call_id: &str, name: &str, args: serde_json::Value) -> MockStep {
        let cid = call_id.to_string();
        let nm = name.to_string();
        Box::new(move |model, _ctx, delta_tx| {
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Thinking("准备调用工具".into()));
            }
            AssistantMessage {
                content: vec![
                    ContentBlock::Thinking {
                        thinking: "准备调用工具".into(),
                        signature: None,
                    },
                    ContentBlock::ToolCall {
                        id: cid.clone(),
                        name: nm.clone(),
                        arguments: args.clone(),
                        raw_arguments: None,
                    },
                ],
                api: model.api,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: LlmUsage {
                    input: 100,
                    output: 25,
                    total_tokens: 125,
                    ..LlmUsage::default()
                },
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: 1,
            }
        })
    }
}

impl LlmClient for ScriptedLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        self.seen_contexts.lock().unwrap().push(context.clone());
        self.seen_options.lock().unwrap().push(options.clone());
        let step = self.steps.lock().unwrap().pop_front();
        Box::pin(async move {
            match step {
                Some(f) => f(model, context, delta_tx.as_ref()),
                None => AssistantMessage::failure(model, "mock script exhausted".into(), false),
            }
        })
    }
}

pub(super) fn temp_workspace(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-kernel-e2e-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub(super) async fn recv_event(rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> AcpEvent {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for AcpEvent")
        .expect("event channel closed")
}

