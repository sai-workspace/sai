//! 【内置内核】【sai 内置技能隔离与端到端回归测试】验证：
//! 1. `format_skills_xml` 将 `sai` 内置技能与外部技能拆分为 `<sai_builtin_skills>` 与 `<available_skills>`；
//! 2. `skills_list`、`skills_read`、`read(builtin://sai/...)`、`tool_search` 严格区分内置与外部技能；
//! 3. Jev 语义路由前导预选与 `request_capability` 将 `sai-help` 归入 `sai_builtin_skills` 独立分区。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::completion::{SkillEntry, SkillSource, builtin_skill_entries};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::prompt::format_skills_xml;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamOptions,
};
use crate::kernel::jev::client::{JevEvaluator, SystemOneReply};
use crate::kernel::jev::config::JevRoutingConfig;
use crate::kernel::jev::JevConfig;
use crate::kernel::tools::BoxFuture;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-builtin-skill-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

type StepFn = Box<dyn Fn(&ModelSpec, &LlmContext) -> AssistantMessage + Send + Sync>;

struct ScriptedMockLlm {
    steps: Mutex<VecDeque<StepFn>>,
    seen: Mutex<Vec<LlmContext>>,
}

impl ScriptedMockLlm {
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

    fn seen_contexts(&self) -> Vec<LlmContext> {
        self.seen.lock().unwrap().clone()
    }
}

impl LlmClient for ScriptedMockLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, AssistantMessage> {
        self.seen.lock().unwrap().push(context.clone());
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("ScriptedMockLlm ran out of steps");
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

type JevStepFn =
    Box<dyn Fn(&Value, &Map<String, Value>) -> anyhow::Result<SystemOneReply> + Send + Sync>;

struct MockJevEvaluator {
    steps: Mutex<VecDeque<JevStepFn>>,
    calls: Mutex<Vec<(Value, Map<String, Value>)>>,
}

impl MockJevEvaluator {
    fn new(steps: Vec<JevStepFn>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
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
    ) -> BoxFuture<'a, anyhow::Result<SystemOneReply>> {
        self.calls
            .lock()
            .unwrap()
            .push((state.clone(), questions.clone()));
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("MockJevEvaluator ran out of steps");
        let res = step(state, &questions);
        Box::pin(async move { res })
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

async fn collect_until_prompt_finished(
    ev_rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
    target_id: u64,
) -> String {
    let mut text = String::new();
    while let Some(ev) = ev_rx.recv().await {
        match ev {
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            } => text.push_str(&chunk),
            AcpEvent::PromptFinished { prompt_id, .. } if prompt_id == target_id => break,
            _ => {}
        }
    }
    text
}

fn collect_tool_outputs(ctx: &LlmContext) -> Vec<(String, String)> {
    ctx.messages
        .iter()
        .filter_map(|m| match m {
            LlmMessage::ToolResult {
                tool_name,
                is_error: false,
                content,
                ..
            } => {
                let body = content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                Some((tool_name.clone(), body))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn format_skills_xml_separates_sai_builtin_and_external_blocks() {
    let mut skills = builtin_skill_entries();
    skills.push(SkillEntry {
        name: "ext-lint".into(),
        description: "Run project linter".into(),
        path: PathBuf::from("/ws/.claude/skills/ext-lint/SKILL.md"),
        source: SkillSource::Workspace,
        inline_content: None,
    });

    let xml = format_skills_xml(&skills);
    let builtin_start = xml
        .find("<sai_builtin_skills>")
        .expect("should emit <sai_builtin_skills>");
    let builtin_end = xml
        .find("</sai_builtin_skills>")
        .expect("should close <sai_builtin_skills>");
    let ext_start = xml
        .find("<available_skills>")
        .expect("should emit <available_skills>");
    let ext_end = xml
        .find("</available_skills>")
        .expect("should close <available_skills>");

    let builtin_block = &xml[builtin_start..builtin_end];
    let ext_block = &xml[ext_start..ext_end];

    assert!(builtin_block.contains("source=\"sai-builtin\""));
    assert!(builtin_block.contains("<name>sai-help</name>"));
    assert!(builtin_block.contains("builtin://sai/sai-help/SKILL.md"));
    assert!(!builtin_block.contains("ext-lint"));

    assert!(ext_block.contains("source=\"workspace\""));
    assert!(ext_block.contains("<name>ext-lint</name>"));
    assert!(!ext_block.contains("sai-help"));
}

#[tokio::test]
async fn skills_list_skills_read_read_uri_and_tool_search_separate_sai_builtin_skills_e2e() {
    let ws = temp_ws("e2e-sep");
    let ext_dir = ws.join(".claude/skills/ext-lint");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(
        ext_dir.join("SKILL.md"),
        "---\nname: ext-lint\ndescription: External lint check workflow\n---\nEXT_LINT_DOC",
    )
    .unwrap();

    let llm = Arc::new(ScriptedMockLlm::new(vec![
        ScriptedMockLlm::tool_calls(vec![
            ("t1", "tool_search", json!({ "query": "sai-help skill" })),
            (
                "t2",
                "read",
                json!({ "path": "builtin://sai/sai-help/SKILL.md", "offset": 1, "limit": 8 }),
            ),
        ]),
        ScriptedMockLlm::tool_calls(vec![
            (
                "i1",
                "invoke_tool",
                json!({ "tool_name": "skills_list", "arguments": {} }),
            ),
            (
                "i2",
                "invoke_tool",
                json!({ "tool_name": "skills_read", "arguments": { "name": "sai-help" } }),
            ),
        ]),
        ScriptedMockLlm::text("builtin skills verified"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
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
        text: "how do I configure sai".into(),
        images: Vec::new(),
    });
    let reply = collect_until_prompt_finished(&mut ev_rx, 1).await;
    assert!(reply.contains("builtin skills verified"));

    let last_ctx = llm.seen_contexts().pop().unwrap();
    // 1. 静态系统提示词应明确包含独立的 <sai_builtin_skills> 与 <available_skills>
    assert!(last_ctx.system_prompt.contains("<sai_builtin_skills>"));
    assert!(last_ctx.system_prompt.contains("<available_skills>"));

    let outputs = collect_tool_outputs(&last_ctx);

    // 2. tool_search 按 sai_builtin_skills / external_skills 分区返回
    let search_out = outputs
        .iter()
        .find(|(n, _)| n == "tool_search")
        .map(|(_, b)| b)
        .expect("should have tool_search result");
    let search_json: Value = serde_json::from_str(search_out).unwrap();
    let search_builtin = search_json["sai_builtin_skills"].as_array().unwrap();
    assert!(
        search_builtin
            .iter()
            .any(|v| v["name"] == "sai-help" && v["source"] == "sai-builtin" && v["builtin"] == true)
    );

    // 3. read 工具原生支持 builtin://sai/sai-help/SKILL.md 且支持分页参数
    let read_out = outputs
        .iter()
        .find(|(n, _)| n == "read")
        .map(|(_, b)| b)
        .expect("should have read result");
    assert!(read_out.contains("name: sai-help"));
    assert!(read_out.contains("more lines in file"));

    // 4. skills_list 与 skills_read 明确区分 sai_builtin_skills 与 external_skills
    let list_out = outputs
        .iter()
        .find(|(n, b)| {
            n == "invoke_tool"
                && b.contains("\"sai_builtin_skills\"")
                && b.contains("\"external_skills\"")
        })
        .map(|(_, b)| b)
        .expect("should have skills_list result");
    let list_json: Value = serde_json::from_str(list_out).unwrap();
    let list_builtin = list_json["sai_builtin_skills"].as_array().unwrap();
    let list_ext = list_json["external_skills"].as_array().unwrap();
    assert!(list_builtin.iter().any(|v| v["name"] == "sai-help"));
    assert!(!list_ext.iter().any(|v| v["name"] == "sai-help"));
    assert!(list_ext.iter().any(|v| v["name"] == "ext-lint"));

    let skill_read_out = outputs
        .iter()
        .find(|(_, b)| b.contains("# Skill: sai-help"))
        .map(|(_, b)| b)
        .expect("should have skills_read result");
    assert!(skill_read_out.contains("Source: sai-builtin"));
    assert!(skill_read_out.contains("Location: builtin://sai/sai-help/SKILL.md"));
    assert!(skill_read_out.contains("sai wechat send-file"));

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn jev_preselect_and_request_capability_distinguish_sai_builtin_skills() {
    let ws = temp_ws("jev-sep");
    let ext_dir = ws.join(".claude/skills/ext-deploy");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(
        ext_dir.join("SKILL.md"),
        "---\nname: ext-deploy\ndescription: Deploy external service\n---\nEXT_DEPLOY_BODY",
    )
    .unwrap();

    let jev = Arc::new(MockJevEvaluator::new(vec![
        // Turn 1 前导预选命中 sai-help 与 ext-deploy
        Box::new(|_state, questions| {
            let mut answers = Map::new();
            for (qid, qval) in questions {
                let kind = qval["instructions"]["capability"]["kind"]
                    .as_str()
                    .unwrap_or("");
                let name = qval["instructions"]["capability"]["name"]
                    .as_str()
                    .unwrap_or("");
                let p = if kind == "skill" && (name == "sai-help" || name == "ext-deploy") {
                    0.95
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
    ]));

    let llm = Arc::new(ScriptedMockLlm::new(vec![ScriptedMockLlm::text(
        "jev preselect ok",
    )]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            jev: Some(JevConfig {
                routing: JevRoutingConfig {
                    enabled: true,
                    threshold: 0.7,
                    max_skills: 4,
                    ..Default::default()
                },
                ..Default::default()
            }),
            skill_policy: Some(crate::kernel::tools::skill_policy::SkillPolicyConfig {
                builtin_default: Some(crate::kernel::tools::skill_policy::SkillExposure::JevRoute),
                external_default: Some(crate::kernel::tools::skill_policy::SkillExposure::JevRoute),
                ..Default::default()
            }),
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

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "help me configure sai worker and deploy".into(),
        images: Vec::new(),
    });
    let _ = collect_until_prompt_finished(&mut ev_rx, 1).await;

    let seen = llm.seen_contexts();
    assert!(!seen[0].system_prompt.contains("<sai_builtin_skills>"));
    assert!(!seen[0].system_prompt.contains("<available_skills>"));

    // 确认 Jev 候选描述携带 [sai-builtin] 标识
    let jev_calls = jev.calls();
    let sai_help_cand = jev_calls[0]
        .1
        .values()
        .find(|v| v["instructions"]["capability"]["name"] == "sai-help")
        .expect("Jev should receive sai-help candidate");
    assert!(
        sai_help_cand["instructions"]["capability"]["description"]
            .as_str()
            .unwrap_or("")
            .starts_with("[sai-builtin]")
    );

    // 确认 <jev-preselect> 块中 sai-help 与外部 ext-deploy 分属两个独立字段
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
        .expect("should inject <jev-preselect>");
    let json_body = preselect_text
        .trim_start_matches("<jev-preselect>")
        .trim_end_matches("</jev-preselect>")
        .trim();
    let parsed: Value = serde_json::from_str(json_body).unwrap();
    assert!(
        parsed["sai_builtin_skills"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "sai-help" && v["source"] == "sai-builtin")
    );
    assert!(
        parsed["skills"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "ext-deploy" && v["source"] == "workspace")
    );
    assert!(
        !parsed["skills"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "sai-help")
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}
