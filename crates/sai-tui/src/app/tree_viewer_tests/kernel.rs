//! 【会话分支树】【内核回放】用内置后端和模拟模型验证分支切换与历史回放。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionTreeNodeKind, SessionUpdate};
use crate::app::App;
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmUsage, ModelSpec, StopReason,
    StreamDelta, StreamOptions,
};
use crate::kernel::jev::client::{JevEvaluator, SystemOneReply};
use crate::kernel::jev::{JevAuditConfig, JevConfig};
use crate::kernel::tools::BoxFuture;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

struct MockLlm {
    steps: Mutex<VecDeque<AssistantMessage>>,
}

impl MockLlm {
    fn text_msg(body: &str) -> AssistantMessage {
        AssistantMessage {
            content: vec![ContentBlock::Text { text: body.into() }],
            api: crate::kernel::ai::WireApi::AnthropicMessages,
            provider: "mock".into(),
            model: "mock-model".into(),
            usage: LlmUsage {
                input: 20,
                output: 10,
                total_tokens: 30,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        }
    }

    fn tool_msg(id: &str, name: &str, args: Value) -> AssistantMessage {
        AssistantMessage {
            content: vec![ContentBlock::ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: args,
                raw_arguments: None,
            }],
            api: crate::kernel::ai::WireApi::AnthropicMessages,
            provider: "mock".into(),
            model: "mock-model".into(),
            usage: LlmUsage {
                input: 20,
                output: 10,
                total_tokens: 30,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 1,
        }
    }
}

impl LlmClient for MockLlm {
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
            .unwrap_or_else(|| Self::text_msg("ok"));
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

#[tokio::test]
async fn builtin_kernel_emits_jev_tui_events_and_navigates_tree_with_branch_replay() {
    let ws = std::env::temp_dir().join(format!(
        "sai-tree-jev-e2e-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&ws);
    let models = json!({
        "defaultProvider": "mock", "defaultModel": "mock-model",
        "providers": {"mock": {"api": "openai-completions", "baseUrl": "http://127.0.0.1/v1",
            "models": [{"id":"mock-model"}, {"id":"next", "name":"Next", "contextWindow":256000}]
        }}
    });
    std::fs::write(ws.join("models.json"), models.to_string()).unwrap();

    let llm = Arc::new(MockLlm {
        steps: Mutex::new(VecDeque::from([
            MockLlm::tool_msg(
                "w1",
                "write",
                json!({ "path": "audit_ok.txt", "content": "ok" }),
            ),
            MockLlm::text_msg("分支一回答"),
            MockLlm::text_msg("分支二回答"),
        ])),
    });

    // 为 Jev 注入：第 1 次路由命中 clock_now，第 2 次审计自动放行 write
    let jev_scripted = Arc::new(ScriptedJev {
        call_idx: Mutex::new(0),
    });

    let mut jev_cfg = JevConfig::default();
    jev_cfg.routing.enabled = true;
    jev_cfg.routing.threshold = 0.7;
    jev_cfg.audit = JevAuditConfig {
        enabled: true,
        minimum_probability: 0.90,
        minimum_confidence: 0.80,
        ..JevAuditConfig::default()
    };

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            models_path: Some(ws.join("models.json")),
            default_mode: Some(ExecutionMode::Default),
            jev: Some(jev_cfg),
            ..BuiltinLaunchConfig::default()
        },
        llm,
        Some(jev_scripted),
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } =
            tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
                .await
                .unwrap()
                .unwrap()
        {
            break session_id;
        }
    };

    // 1. 回合 1：验证内核实时广播 jev_route 与 jev_audit 卡片事件
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "请写入文件并查看时间".into(),
        images: Vec::new(),
    });
    let mut saw_jev_route_done = false;
    let mut saw_jev_audit_allow = false;
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(8), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        match &ev {
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCallUpdate {
                        call_id,
                        status: Some(st),
                        title: Some(t),
                        ..
                    },
                ..
            } => {
                if call_id.starts_with("jev-route-") && st == "completed" && t.contains("clock_now")
                {
                    saw_jev_route_done = true;
                }
                if call_id.starts_with("jev-audit-") && st == "completed" && t.contains("自动放行")
                {
                    saw_jev_audit_allow = true;
                }
            }
            AcpEvent::PromptFinished { prompt_id: 1, .. } => break,
            _ => {}
        }
    }
    assert!(
        saw_jev_route_done,
        "回合前导预选必须向 TUI 广播 jev_route 完成卡片"
    );
    assert!(
        saw_jev_audit_allow,
        "Jev 权限自动放行必须向 TUI 广播 jev_audit 完成卡片"
    );

    // 2. 导出会话树并跳转回首条用户节点，再发送第二轮产生分叉，然后切回分支一并验证时间线回放
    backend.send(AcpCommand::InspectSessionTree {
        session_id: sid.clone(),
    });
    let snap1 = loop {
        if let AcpEvent::SessionTreeSnapshot(s) =
            tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
                .await
                .unwrap()
                .unwrap()
        {
            break s;
        }
    };
    assert!(
        snap1
            .nodes
            .iter()
            .any(|n| n.kind == SessionTreeNodeKind::Assistant && n.has_tool_calls),
        "kernel tree snapshot should mark assistant tool-call nodes"
    );
    let first_user_id = snap1
        .nodes
        .iter()
        .find(|n| n.kind == SessionTreeNodeKind::User)
        .expect("should have first user node")
        .id
        .clone();
    assert_eq!(
        snap1
            .nodes
            .iter()
            .find(|n| n.id == first_user_id)
            .and_then(|n| n.user_text.as_deref()),
        Some("请写入文件并查看时间")
    );
    let branch1_leaf_id = snap1
        .active_leaf_id
        .clone()
        .expect("should have branch 1 leaf");

    // 跳回第一条用户节点
    backend.send(AcpCommand::NavigateSessionTree {
        session_id: sid.clone(),
        target_id: first_user_id.clone(),
    });
    let nav1 = loop {
        if let AcpEvent::SessionTreeNavigated(n) =
            tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
                .await
                .unwrap()
                .unwrap()
        {
            break n;
        }
    };
    assert_eq!(nav1.target_leaf_id.as_deref(), Some(first_user_id.as_str()));

    // 在第一条用户节点下发新消息创建分叉分支二
    backend.send(AcpCommand::Prompt {
        prompt_id: 2,
        session_id: sid.clone(),
        text: "第二分支追问".into(),
        images: Vec::new(),
    });
    loop {
        if matches!(
            tokio::time::timeout(Duration::from_secs(8), ev_rx.recv())
                .await
                .unwrap()
                .unwrap(),
            AcpEvent::PromptFinished { prompt_id: 2, .. }
        ) {
            break;
        }
    }

    // 再次导出树应出现 2 条分支，跳回分支一叶节点后回放正文必须包含「分支一回答」且不含「分支二回答」
    backend.send(AcpCommand::InspectSessionTree {
        session_id: sid.clone(),
    });
    let snap2 = loop {
        if let AcpEvent::SessionTreeSnapshot(s) =
            tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
                .await
                .unwrap()
                .unwrap()
        {
            break s;
        }
    };
    assert!(snap2.branch_count >= 2, "expected >=2 branches: {snap2:?}");

    // 【会话树】【分支标签】在真实快照上核对列表、搜索和仅用户视图
    let mut app = App::new(None, ws.to_string_lossy().into_owned(), None, false, false);
    app.connecting = false;
    app.transcript.session_id = Some(sid.clone());
    app.open_session_tree_viewer(snap2);
    let screen = super::render_text(&mut app, 128, 36);
    assert_eq!(screen.matches("[起点]").count(), 1, "{screen}");
    assert_eq!(screen.matches("[终点]").count(), 2, "{screen}");
    let tree = app.tree_viewer.as_mut().unwrap();
    tree.search_query = "终点".into();
    tree.rebuild_visible_rows(None);
    assert_eq!(tree.visible_rows.len(), 2);
    tree.set_filter(super::TreeFilterMode::UsersOnly);
    assert!(tree.visible_rows.is_empty());

    // 3. 【会话树】【模型显示】选择新模型后切回第一条分支，历史回复仍由原模型生成
    backend.send(AcpCommand::SetConfigOption {
        session_id: sid.clone(),
        config_id: "model".into(),
        value: "mock/next".into(),
    });
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if matches!(&event, AcpEvent::ConfigUpdated(options) if options.iter().any(|o| o.id == "model" && o.current_value == "mock/next"))
        {
            app.handle_acp_event(event);
            break;
        }
    }
    assert_eq!(app.model_label(), "Next");
    backend.send(AcpCommand::NavigateSessionTree {
        session_id: sid,
        target_id: branch1_leaf_id,
    });
    let nav2 = loop {
        if let AcpEvent::SessionTreeNavigated(n) =
            tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
                .await
                .unwrap()
                .unwrap()
        {
            break n;
        }
    };

    app.handle_acp_event(AcpEvent::SessionTreeNavigated(nav2));
    assert_eq!(app.model_label(), "Next");
    assert_eq!(app.fallback_model_name, "Next");
    assert_eq!(app.transcript.context_window, 256_000);
    let joined: String = app
        .transcript
        .entries
        .iter()
        .map(|e| e.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("分支一回答"),
        "branch 1 replay missing:\n{joined}"
    );
    assert!(
        !joined.contains("分支二回答"),
        "branch 2 leaked into branch 1:\n{joined}"
    );
    // 历史回放中同样应保留 Jev 预选折叠卡片
    assert!(
        app.transcript.entries.iter().any(|e| matches!(
            &e.kind,
            crate::transcript::EntryKind::Tool { kind, .. } if kind == "jev_route"
        )),
        "expected replayed jev_route card after branch navigation"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

struct ScriptedJev {
    call_idx: Mutex<usize>,
}

impl JevEvaluator for ScriptedJev {
    fn evaluate<'a>(
        &'a self,
        _state: &'a Value,
        questions: Map<String, Value>,
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<SystemOneReply>> {
        let idx = {
            let mut g = self.call_idx.lock().unwrap();
            let cur = *g;
            *g += 1;
            cur
        };
        let reply = if questions.contains_key("permission") {
            let mut answers = Map::new();
            answers.insert(
                "permission".into(),
                json!({
                    "type": "choice",
                    "choice": "allow",
                    "confidence": 0.92,
                    "probabilities": { "allow": 0.96, "deny": 0.02, "abstain": 0.02 }
                }),
            );
            SystemOneReply {
                answers,
                model: Some("mock-jev".into()),
            }
        } else {
            let answers = questions
                .iter()
                .map(|(k, v)| {
                    let name = v["instructions"]["capability"]["name"]
                        .as_str()
                        .unwrap_or("");
                    let p = if idx == 0 && name == "clock_now" {
                        0.93
                    } else {
                        0.05
                    };
                    (k.clone(), json!({ "noul": p }))
                })
                .collect();
            SystemOneReply {
                answers,
                model: Some("mock-jev".into()),
            }
        };
        Box::pin(async move { Ok(reply) })
    }
}
