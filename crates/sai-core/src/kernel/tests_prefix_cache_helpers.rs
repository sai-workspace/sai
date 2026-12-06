// 前缀缓存测试夹具。
#![allow(dead_code, unused_imports)]
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, GoalCommandOp, SessionUpdate};
use crate::kernel::adapter::AdapterHost;
use crate::kernel::agent::compaction_driver::{idle_microcompact_threshold, maybe_auto_compact};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::loop_runner::LoopRuntime;
use crate::kernel::agent::{ActiveTurnHandle, BuiltinSession, TurnQueues};
use crate::kernel::ai::{
    AssistantMessage, CacheRetention, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage,
    ModelCost, ModelSpec, StopReason, StreamDelta, StreamOptions, ThinkingLevel, ToolSchema,
    WireApi,
};
use crate::kernel::config::ModelRegistry;
use crate::kernel::goal::runtime::GoalRuntimeHandle;
use crate::kernel::session::compaction::{
    CompactionRunContext, CompactionSettings, run_compaction_with_context,
};
use crate::kernel::session::microcompact::plan_image_only_offload;
use crate::kernel::session::{SessionEntryKind, SessionTree, estimate_fixed_prefix_tokens};
use crate::kernel::tools::ToolRegistry;
use crate::kernel::tools::background::BackgroundTaskManager;
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

pub(super) fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-prefix-cache-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub(super) fn make_model(provider: &str, id: &str, api: WireApi, base_url: &str) -> ModelSpec {
    ModelSpec {
        id: id.into(),
        name: id.into(),
        provider: provider.into(),
        api,
        base_url: base_url.into(),
        api_key_env: None,
        api_key_literal: Some("test-key".into()),
        headers: HashMap::new(),
        reasoning: true,
        thinking_levels: Vec::new(),
        supports_images: true,
        context_window: 200_000,
        context_limit: None,
        max_tokens: 8_192,
        cache_retention: CacheRetention::Short,
        cost: ModelCost::default(),
    }
}

pub(super) fn sample_tools() -> Vec<ToolSchema> {
    vec![
        ToolSchema {
            name: "read".into(),
            description: "Read file".into(),
            parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        },
        ToolSchema {
            name: "edit".into(),
            description: "Edit file".into(),
            parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        },
    ]
}

type CapturedCall = (LlmContext, StreamOptions);

pub(super) struct RecordingMockLlm {
    pub(super) replies: Mutex<VecDeque<AssistantMessage>>,
    pub(super) calls: Mutex<Vec<CapturedCall>>,
}

impl RecordingMockLlm {
    pub(super) fn new(replies: Vec<AssistantMessage>) -> Self {
        Self {
            replies: Mutex::new(VecDeque::from(replies)),
            calls: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn text_reply(text: &str) -> AssistantMessage {
        AssistantMessage {
            content: vec![ContentBlock::Text { text: text.into() }],
            api: WireApi::AnthropicMessages,
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            usage: LlmUsage {
                input: 100,
                output: 20,
                total_tokens: 120,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        }
    }

    pub(super) fn err_reply(msg: &str) -> AssistantMessage {
        AssistantMessage {
            content: Vec::new(),
            api: WireApi::AnthropicMessages,
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            usage: LlmUsage::default(),
            stop_reason: StopReason::Error,
            error_message: Some(msg.into()),
            timestamp: 1,
        }
    }
}

impl LlmClient for RecordingMockLlm {
    fn stream<'a>(
        &'a self,
        _model: &'a ModelSpec,
        context: &'a LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> crate::kernel::tools::BoxFuture<'a, AssistantMessage> {
        self.calls
            .lock()
            .unwrap()
            .push((context.clone(), options.clone()));
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Self::text_reply("ok"));
        Box::pin(async move {
            if let Some(tx) = delta_tx {
                let text = reply.joined_text();
                if !text.is_empty() {
                    let _ = tx.send(StreamDelta::Text(text));
                }
            }
            reply
        })
    }
}

pub(super) async fn recv_next(rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> AcpEvent {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("等待内核事件超时")
        .expect("内核事件通道提前关闭")
}

pub(super) async fn wait_prompt_done(rx: &mut mpsc::UnboundedReceiver<AcpEvent>, pid: u64) {
    loop {
        if let AcpEvent::PromptFinished { prompt_id, .. } = recv_next(rx).await
            && prompt_id == pid
        {
            return;
        }
    }
}

