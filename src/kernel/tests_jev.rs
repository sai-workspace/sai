//! 【内置内核】【Jev System One 路由、能力申请与权限自动审计回归测试】验证：
//! 1. 回合起点 `jev_preselect` 通过尾部 `<jev-preselect>` 注入工具/技能摘要/记忆摘录，
//!    同时关闭静态 `<available_skills>` 倾倒且保持冻结系统提示词与顶层 `tools` 字节恒定；
//! 2. `request_capability` 优先使用 Jev 语义路由并在 Jev 故障时自动降级本地 BM25；
//! 3. Jev 三态 Choice 权限审计（`allow` 免弹窗放行、`deny` 直接拦截、`abstain`/低置信/报错 fail-closed 转人工）；
//! 4. `/jev` 斜杠命令实时状态查询与开关切换。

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

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-jev-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

type JevStepFn = Box<dyn Fn(&Value, &Map<String, Value>) -> Result<SystemOneReply> + Send + Sync>;

struct MockJevEvaluator {
    steps: Mutex<VecDeque<JevStepFn>>,
    calls: Mutex<Vec<(Value, Map<String, Value>)>>,
}

impl MockJevEvaluator {
    fn new(steps: Vec<JevStepFn>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<(Value, Map<String, Value>)> {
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
        self.calls.lock().unwrap().push((state.clone(), questions.clone()));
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

type LlmStepFn = Box<dyn Fn(&ModelSpec, &LlmContext) -> AssistantMessage + Send + Sync>;

struct MockLlm {
    steps: Mutex<VecDeque<LlmStepFn>>,
    seen: Mutex<Vec<LlmContext>>,
}

impl MockLlm {
    fn new(steps: Vec<LlmStepFn>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn tool(id: &str, name: &str, args: Value) -> LlmStepFn {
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

    fn text(body: &str) -> LlmStepFn {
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

    fn seen_contexts(&self) -> Vec<LlmContext> {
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

async fn collect_prompt_events(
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

#[tokio::test]
async fn jev_preselect_injects_tail_block_without_mutating_frozen_prefix_or_title() {
    let ws = temp_ws("jev-preselect");
    let mem_dir = ws.join("memories");
    std::fs::create_dir_all(&mem_dir).unwrap();
    std::fs::write(
        mem_dir.join("release-notes.md"),
        "# Release Checklist\nAlways tag semver before publish.",
    )
    .unwrap();
    let skill_dir = ws.join(".claude/skills/deploy-check");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: deploy-check\ndescription: Verify production deployment checklist\n---\nFULL_SKILL_SECRET_BODY",
    )
    .unwrap();

    let jev = Arc::new(MockJevEvaluator::new(vec![
        // Turn 1：对 memory_read、deploy-check、release-notes 打高分（严格遵循 System One noul 响应格式）
        Box::new(|_state, questions| {
            let mut answers = Map::new();
            for (qid, qval) in questions {
                let kind = qval["instructions"]["capability"]["kind"]
                    .as_str()
                    .unwrap_or("");
                let name = qval["instructions"]["capability"]["name"]
                    .as_str()
                    .unwrap_or("");
                let p = if (kind == "tool" && name == "memory_read")
                    || (kind == "skill" && name == "deploy-check")
                    || (kind == "memory" && name == "release-notes")
                {
                    0.92
                } else {
                    0.05
                };
                answers.insert(qid.clone(), json!({ "noul": p }));
            }
            Ok(SystemOneReply {
                answers,
                model: Some("jev-mock".into()),
            })
        }),
        // Turn 2：确认已预选的 3 项不再出现在待评候选问题中
        Box::new(|_state, questions| {
            let mut answers = Map::new();
            for qid in questions.keys() {
                answers.insert(qid.clone(), json!({ "noul": 0.1 }));
            }
            Ok(SystemOneReply {
                answers,
                model: Some("jev-mock".into()),
            })
        }),
    ]));

    let llm = Arc::new(MockLlm::new(vec![
        MockLlm::text("turn-1-done"),
        MockLlm::text("turn-2-done"),
    ]));

    let mut jev_cfg = JevConfig::default();
    jev_cfg.routing.enabled = true;
    jev_cfg.routing.threshold = 0.7;

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            jev: Some(jev_cfg),
            skill_policy: Some(crate::kernel::tools::skill_policy::SkillPolicyConfig {
                builtin_default: Some(crate::kernel::tools::skill_policy::SkillExposure::JevRoute),
                external_default: Some(crate::kernel::tools::skill_policy::SkillExposure::JevRoute),
                ..Default::default()
            }),
            memories_dir: Some(mem_dir),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        Some(jev.clone()),
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    // 1. 回合 1：触发 Jev 预选
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "prepare production release deployment".into(),
        images: Vec::new(),
    });
    let (_, events1) = collect_prompt_events(&mut ev_rx, 1).await;

    // 验证会话标题取自真实用户消息，不被 <jev-preselect> 污染
    let title = events1.iter().find_map(|e| match e {
        AcpEvent::Update {
            update: SessionUpdate::SessionTitle(t),
            ..
        } => Some(t.as_str()),
        _ => None,
    });
    assert_eq!(title, Some("prepare production release deployment"));

    // 2. 回合 2：确认去重且冻结前缀与顶层工具数组字节恒定
    backend.send(AcpCommand::Prompt {
        prompt_id: 2,
        session_id: sid,
        text: "follow up question".into(),
        images: Vec::new(),
    });
    let _ = collect_prompt_events(&mut ev_rx, 2).await;

    let seen = llm.seen_contexts();
    assert_eq!(seen.len(), 2);
    assert!(
        !seen[0].system_prompt.contains("<available_skills>"),
        "开启 Jev 语义路由时静态 system_prompt 不得倾倒全量 <available_skills>"
    );
    assert!(
        seen[0].tools.iter().any(|t| t.name == "request_capability"),
        "开启 Jev 路由时应暴露 request_capability 网关"
    );
    assert_eq!(seen[0].system_prompt, seen[1].system_prompt);
    assert_eq!(
        serde_json::to_string(&seen[0].tools).unwrap(),
        serde_json::to_string(&seen[1].tools).unwrap()
    );

    // 验证 <jev-preselect> 尾部块仅包含技能摘要（未倾倒正文）、记忆摘录与工具 Schema
    let preselect_text = seen[0]
        .messages
        .iter()
        .filter_map(|m| match m {
            LlmMessage::User { content, .. } => content.iter().find_map(|b| match b {
                ContentBlock::Text { text } if text.contains("<jev-preselect>") => {
                    Some(text.clone())
                }
                _ => None,
            }),
            _ => None,
        })
        .next()
        .expect("should inject <jev-preselect> tail block");
    assert!(preselect_text.contains("memory_read"));
    assert!(preselect_text.contains("deploy-check"));
    assert!(preselect_text.contains("release-notes"));
    assert!(
        !preselect_text.contains("FULL_SKILL_SECRET_BODY"),
        "前导预选对技能应仅预告名称与描述，按需 skills_read 再读全文"
    );

    // 验证回合 2 的 Jev 评估问题中不再重复包含已曝光三项
    let jev_calls = jev.calls();
    assert_eq!(jev_calls.len(), 2);
    let turn2_caps: Vec<(String, String)> = jev_calls[1]
        .1
        .values()
        .map(|v| {
            (
                v["instructions"]["capability"]["kind"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
                v["instructions"]["capability"]["name"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
            )
        })
        .collect();
    assert!(!turn2_caps.contains(&("tool".into(), "memory_read".into())));
    assert!(!turn2_caps.contains(&("skill".into(), "deploy-check".into())));
    assert!(!turn2_caps.contains(&("memory".into(), "release-notes".into())));

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn request_capability_uses_jev_and_falls_back_to_bm25_on_error() {
    let ws = temp_ws("jev-req-cap");
    let mem_dir = ws.join("memories");
    std::fs::create_dir_all(&mem_dir).unwrap();
    std::fs::write(mem_dir.join("db-migration.md"), "# DB Migration Guide\nUse sqlx.").unwrap();

    let jev = Arc::new(MockJevEvaluator::new(vec![
        // 1. 回合前导预选返回低分，留给运行中 request_capability 测试
        Box::new(|_s, qs| {
            let answers = qs
                .keys()
                .map(|k| (k.clone(), json!({ "noul": 0.1 })))
                .collect();
            Ok(SystemOneReply {
                answers,
                model: None,
            })
        }),
        // 2. 第一次 request_capability：Jev 正常命中 clock_now
        Box::new(|_s, qs| {
            let answers = qs
                .iter()
                .map(|(k, v)| {
                    let kind = v["instructions"]["capability"]["kind"]
                        .as_str()
                        .unwrap_or("");
                    let name = v["instructions"]["capability"]["name"]
                        .as_str()
                        .unwrap_or("");
                    let p = if kind == "tool" && name == "clock_now" {
                        0.95
                    } else {
                        0.05
                    };
                    (k.clone(), json!({ "noul": p }))
                })
                .collect();
            Ok(SystemOneReply {
                answers,
                model: None,
            })
        }),
        // 3. 第二次 request_capability：模拟 Jev 网络报错，应无缝降级本地 BM25
        Box::new(|_s, _qs| Err(anyhow!("simulated 503 jev outage"))),
    ]));

    let llm = Arc::new(MockLlm::new(vec![
        MockLlm::tool(
            "rc1",
            "request_capability",
            json!({ "need": "current timestamp and timezone" }),
        ),
        MockLlm::tool(
            "rc2",
            "request_capability",
            json!({ "need": "database migration memory" }),
        ),
        MockLlm::text("capability done"),
    ]));

    let mut jev_cfg = JevConfig::default();
    jev_cfg.routing.enabled = true;

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            jev: Some(jev_cfg),
            skill_policy: Some(crate::kernel::tools::skill_policy::SkillPolicyConfig {
                builtin_default: Some(crate::kernel::tools::skill_policy::SkillExposure::JevRoute),
                external_default: Some(crate::kernel::tools::skill_policy::SkillExposure::JevRoute),
                ..Default::default()
            }),
            memories_dir: Some(mem_dir),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        Some(jev),
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "check capabilities".into(),
        images: Vec::new(),
    });
    let _ = collect_prompt_events(&mut ev_rx, 1).await;

    let seen = llm.seen_contexts();
    let cap_results: Vec<String> = seen
        .last()
        .unwrap()
        .messages
        .iter()
        .filter_map(|m| match m {
            LlmMessage::ToolResult {
                tool_name, content, ..
            } if tool_name == "request_capability" => Some(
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
        .collect();
    assert_eq!(cap_results.len(), 2);
    assert!(cap_results[0].contains("\"router\": \"jev\""));
    assert!(cap_results[0].contains("clock_now"));
    assert!(cap_results[1].contains("\"router\": \"bm25-fallback\""));
    assert!(cap_results[1].contains("db-migration"));

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn jev_audit_allow_deny_and_fail_closed_fallback_to_human_modal() {
    let ws = temp_ws("jev-audit");

    let jev = Arc::new(MockJevEvaluator::new(vec![
        // 1. 高置信 allow -> 免人工审批直接放行 write（严格遵循 System One choice 协议分布）
        Box::new(|_s, _q| {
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
            Ok(SystemOneReply {
                answers,
                model: None,
            })
        }),
        // 2. 高置信 deny -> 直接拦截，不弹人工审批卡
        Box::new(|_s, _q| {
            let mut answers = Map::new();
            answers.insert(
                "permission".into(),
                json!({
                    "type": "choice",
                    "choice": "deny",
                    "confidence": 0.90,
                    "probabilities": { "allow": 0.02, "deny": 0.95, "abstain": 0.03 }
                }),
            );
            Ok(SystemOneReply {
                answers,
                model: None,
            })
        }),
        // 3. 低置信 allow（低于 minimum_probability=0.90）-> fail-closed 转人工弹窗
        Box::new(|_s, _q| {
            let mut answers = Map::new();
            answers.insert(
                "permission".into(),
                json!({
                    "type": "choice",
                    "choice": "allow",
                    "confidence": 0.60,
                    "probabilities": { "allow": 0.65, "deny": 0.20, "abstain": 0.15 }
                }),
            );
            Ok(SystemOneReply {
                answers,
                model: None,
            })
        }),
    ]));

    let llm = Arc::new(MockLlm::new(vec![
        MockLlm::tool(
            "a1",
            "write",
            json!({ "path": "allowed.txt", "content": "ok-by-jev" }),
        ),
        MockLlm::tool(
            "a2",
            "write",
            json!({ "path": "denied.txt", "content": "should-not-write" }),
        ),
        MockLlm::tool(
            "a3",
            "write",
            json!({ "path": "human.txt", "content": "approved-by-human" }),
        ),
        MockLlm::text("audit verified"),
    ]));

    let jev_cfg = JevConfig {
        audit: JevAuditConfig {
            enabled: true,
            minimum_probability: 0.90,
            minimum_confidence: 0.80,
            ..JevAuditConfig::default()
        },
        ..JevConfig::default()
    };

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Default),
            jev: Some(jev_cfg),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        Some(jev),
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "run audited writes".into(),
        images: Vec::new(),
    });

    // 仅第 3 次（低置信）应弹出人工 PermissionRequested，且立即由测试人工放行
    let mut human_prompts: Vec<String> = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        let evt = tokio::time::timeout_at(deadline, ev_rx.recv())
            .await
            .expect("audit turn timeout")
            .expect("channel closed");
        match evt {
            AcpEvent::PermissionRequested(req) => {
                assert_eq!(
                    req.audit_escalation.as_ref().map(|e| e.kind),
                    Some(AuditEscalationKind::Abstain),
                    "低置信回退必须附带 AuditEscalationKind::Abstain 归因"
                );
                human_prompts.push(req.tool_call_id.clone());
                backend.send(AcpCommand::AnswerPermission {
                    rpc_id: req.rpc_id,
                    option_id: Some("allow_once".into()),
                });
            }
            AcpEvent::PromptFinished { prompt_id: 1, .. } => break,
            _ => {}
        }
    }

    assert_eq!(
        human_prompts,
        vec!["a3".to_string()],
        "allow 与 deny 必须免人工弹窗，仅低置信 a3 回退人工审批"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("allowed.txt")).unwrap(),
        "ok-by-jev"
    );
    assert!(!ws.join("denied.txt").exists());
    assert_eq!(
        std::fs::read_to_string(ws.join("human.txt")).unwrap(),
        "approved-by-human"
    );

    // 验证 /jev 状态查询与实时开关指令
    backend.send(AcpCommand::Prompt {
        prompt_id: 2,
        session_id: sid.clone(),
        text: "/jev status".into(),
        images: Vec::new(),
    });
    let (status_reply, _) = collect_prompt_events(&mut ev_rx, 2).await;
    assert!(status_reply.contains("Jev System One 状态"));
    assert!(status_reply.contains("已注入自定义评估器"));

    backend.send(AcpCommand::Prompt {
        prompt_id: 3,
        session_id: sid,
        text: "/jev routing on".into(),
        images: Vec::new(),
    });
    let (toggle_reply, _) = collect_prompt_events(&mut ev_rx, 3).await;
    assert!(toggle_reply.contains("`true`"));

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn jev_audit_hard_timeout_attaches_timeout_escalation_to_permission_request() {
    struct SlowAuditJev;
    impl JevEvaluator for SlowAuditJev {
        fn evaluate<'a>(
            &'a self,
            _: &'a Value,
            _: Map<String, Value>,
            _: Duration,
        ) -> BoxFuture<'a, Result<SystemOneReply>> {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(10)).await;
                Ok(SystemOneReply { answers: Map::new(), model: None })
            })
        }
    }

    let ws = temp_ws("jev-audit-timeout");
    let cwd = ws.to_string_lossy().into_owned();
    let llm = Arc::new(MockLlm::new(vec![
        MockLlm::tool("t1", "write", json!({ "path": "after_timeout.txt", "content": "human-approved" })),
        MockLlm::text("done"),
    ]));
    let jev_cfg = JevConfig {
        audit: JevAuditConfig { enabled: true, timeout_seconds: 1, ..JevAuditConfig::default() },
        ..JevConfig::default()
    };
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        cwd.clone(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Default),
            jev: Some(jev_cfg),
            ..BuiltinLaunchConfig::default()
        },
        llm,
        Some(Arc::new(SlowAuditJev)),
        ev_tx,
    );
    backend.send(AcpCommand::NewSession { cwd });
    let sid = wait_session_ready(&mut ev_rx).await;
    backend.send(AcpCommand::Prompt { prompt_id: 1, session_id: sid, text: "trigger audit timeout".into(), images: Vec::new() });

    let mut saw_timeout = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        match tokio::time::timeout_at(deadline, ev_rx.recv()).await.expect("timeout").expect("closed") {
            AcpEvent::PermissionRequested(req) => {
                let esc = req.audit_escalation.expect("硬超时必须附带 audit_escalation");
                assert_eq!(esc.kind, AuditEscalationKind::Timeout);
                assert!(esc.summary.contains("超时"));
                saw_timeout = true;
                backend.send(AcpCommand::AnswerPermission { rpc_id: req.rpc_id, option_id: Some("allow_once".into()) });
            }
            AcpEvent::PromptFinished { prompt_id: 1, .. } => break,
            _ => {}
        }
    }
    assert!(saw_timeout);
    assert_eq!(std::fs::read_to_string(ws.join("after_timeout.txt")).unwrap(), "human-approved");
    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}
