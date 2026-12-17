//! 【内置内核】【技能 4 态暴露策略与 Jev 路由/热重载回归测试】验证：
//! 1. `SkillPolicyConfig` JSON 反序列化（含别名）与完整优先级链；
//! 2. `format_skills_xml_with_policy` 精准渲染 `index`（名称+描述+路径，不泄露正文）与 `name_only`（仅名称），
//!    并把 `jev_route` 与 `hidden` 移出静态系统提示词；
//! 3. 开启 Jev 路由时，混合策略同时生效：`index` 静态可见且不重复进 Jev，
//!    `name_only`/`jev_route` 交给 Jev 路由，`hidden` 全链路屏蔽（含 `skills_list`/`skills_read`/`read(builtin://)`）；
//! 4. 通过 `reload_config` 修改 `models.json -> skills` 后同回合实时生效新暴露策略。

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::completion::{SkillEntry, SkillSource, builtin_skill_entries};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::prompt::format_skills_xml_with_policy;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamOptions,
};
use crate::kernel::jev::JevConfig;
use crate::kernel::jev::client::{JevEvaluator, SystemOneReply};
use crate::kernel::jev::config::JevRoutingConfig;
use crate::kernel::tools::BoxFuture;
use crate::kernel::tools::skill_policy::{SkillExposure, SkillPolicyConfig};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-skill-policy-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn write_ext_skill(ws: &std::path::Path, name: &str, desc: &str, body: &str) {
    let dir = ws.join(".claude/skills").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: \"{desc}\"\n---\n{body}\n"),
    )
    .unwrap();
}

type StepFn = Box<dyn Fn(&ModelSpec, &LlmContext) -> AssistantMessage + Send + Sync>;

struct ScriptedLlm {
    steps: Mutex<VecDeque<StepFn>>,
    seen: Mutex<Vec<LlmContext>>,
}

impl ScriptedLlm {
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
            timestamp: 1,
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
            timestamp: 1,
        })
    }

    fn seen_contexts(&self) -> Vec<LlmContext> {
        self.seen.lock().unwrap().clone()
    }
}

impl LlmClient for ScriptedLlm {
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
            .expect("ScriptedLlm ran out of steps");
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

struct MockJev {
    steps: Mutex<VecDeque<JevStepFn>>,
    calls: Mutex<Vec<(Value, Map<String, Value>)>>,
}

impl MockJev {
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

impl JevEvaluator for MockJev {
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

async fn wait_session_ready(ev_rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> String {
    while let Some(ev) = ev_rx.recv().await {
        if let AcpEvent::SessionReady { session_id, .. } = ev {
            return session_id;
        }
    }
    panic!("event channel closed before SessionReady");
}

async fn collect_until_done(ev_rx: &mut mpsc::UnboundedReceiver<AcpEvent>, pid: u64) -> String {
    let mut out = String::new();
    while let Some(ev) = ev_rx.recv().await {
        match ev {
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(c),
                ..
            } => out.push_str(&c),
            AcpEvent::PromptFinished { prompt_id, .. } if prompt_id == pid => break,
            _ => {}
        }
    }
    out
}

#[test]
fn policy_precedence_and_json_deserialization_cover_all_four_modes() {
    let raw = json!({
        "builtinDefault": "direct",
        "externalDefault": "name-only",
        "denySkills": ["blocked-one"],
        "forceIndex": ["idx-skill"],
        "forceJevRoute": ["jev-skill"],
        "overrides": {
            "override-index": "summary",
            "override-hidden": "disabled"
        }
    });
    let policy: SkillPolicyConfig = serde_json::from_value(raw).unwrap();

    assert_eq!(
        policy.resolve_exposure("sai-help", true, true),
        SkillExposure::Index
    );
    assert_eq!(
        policy.resolve_exposure("random-ext", false, false),
        SkillExposure::NameOnly
    );
    assert_eq!(
        policy.resolve_exposure("blocked-one", false, false),
        SkillExposure::Hidden
    );
    assert_eq!(
        policy.resolve_exposure("idx-skill", false, true),
        SkillExposure::Index
    );
    assert_eq!(
        policy.resolve_exposure("jev-skill", false, false),
        SkillExposure::JevRoute
    );
    assert_eq!(
        policy.resolve_exposure("override-index", false, true),
        SkillExposure::Index
    );
    assert_eq!(
        policy.resolve_exposure("override-hidden", false, false),
        SkillExposure::Hidden
    );

    // 扫描发现但未配置的技能无论是否开启 Jev 路由，默认一律走 Index（名称 + 描述）
    let default_policy = SkillPolicyConfig::default();
    assert_eq!(
        default_policy.resolve_exposure("sai-help", true, false),
        SkillExposure::Index
    );
    assert_eq!(
        default_policy.resolve_exposure("sai-help", true, true),
        SkillExposure::Index
    );
    assert_eq!(
        default_policy.resolve_exposure("unconfigured-ext", false, true),
        SkillExposure::Index
    );
}

#[test]
fn format_skills_xml_with_policy_renders_index_and_name_only_and_omits_jev_and_hidden() {
    let ws = temp_ws("xml-modes");
    write_ext_skill(&ws, "s-index", "Index desc text", "INDEX_HIDDEN_BODY");
    write_ext_skill(&ws, "s-name", "NameOnly secret desc", "NAME_HIDDEN_BODY");
    write_ext_skill(&ws, "s-jev", "Jev desc", "JEV_BODY");
    write_ext_skill(&ws, "s-hidden", "Hidden desc", "HIDDEN_BODY");

    let mut skills = builtin_skill_entries();
    for (name, desc) in [
        ("s-index", "Index desc text"),
        ("s-name", "NameOnly secret desc"),
        ("s-jev", "Jev desc"),
        ("s-hidden", "Hidden desc"),
    ] {
        skills.push(SkillEntry {
            name: name.into(),
            description: desc.into(),
            path: ws.join(".claude/skills").join(name).join("SKILL.md"),
            source: SkillSource::Workspace,
            inline_content: None,
        });
    }

    let mut overrides = BTreeMap::new();
    overrides.insert("sai-help".into(), SkillExposure::NameOnly);
    overrides.insert("s-index".into(), SkillExposure::Index);
    overrides.insert("s-name".into(), SkillExposure::NameOnly);
    overrides.insert("s-jev".into(), SkillExposure::JevRoute);
    overrides.insert("s-hidden".into(), SkillExposure::Hidden);
    let policy = SkillPolicyConfig {
        overrides,
        ..Default::default()
    };

    let xml = format_skills_xml_with_policy(&skills, &policy, false);
    assert!(xml.contains("<sai_builtin_skills>"));
    assert!(xml.contains("source=\"sai-builtin\" exposure=\"name_only\""));
    assert!(xml.contains("<name>sai-help</name>"));
    assert!(!xml.contains("sai 内置 Agent 帮助手册"));

    assert!(xml.contains("source=\"workspace\" exposure=\"index\""));
    assert!(xml.contains("Index desc text"));
    assert!(!xml.contains("INDEX_HIDDEN_BODY"));

    assert!(xml.contains("source=\"workspace\" exposure=\"name_only\""));
    assert!(xml.contains("<name>s-name</name>"));
    assert!(!xml.contains("NameOnly secret desc"));
    assert!(!xml.contains("NAME_HIDDEN_BODY"));

    assert!(!xml.contains("s-jev"));
    assert!(!xml.contains("s-hidden"));

    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn e2e_skill_policy_controls_prompt_jev_routing_tools_and_hot_reload() {
    let ws = temp_ws("e2e-full");
    write_ext_skill(
        &ws,
        "ext-index",
        "Always indexed workflow",
        "EXT_INDEX_BODY",
    );
    write_ext_skill(&ws, "ext-name", "Name-only workflow desc", "EXT_NAME_BODY");
    write_ext_skill(&ws, "ext-jev", "Jev routed workflow desc", "EXT_JEV_BODY");
    write_ext_skill(
        &ws,
        "ext-hidden",
        "Secret hidden workflow",
        "EXT_HIDDEN_BODY",
    );

    let models_path = ws.join("models.json");
    let initial_cfg = json!({
        "jev": {
            "routing": { "enabled": true, "threshold": 0.7, "maxSkills": 4 }
        },
        "skills": {
            "builtinDefault": "index",
            "externalDefault": "jev_route",
            "forceIndex": ["ext-index"],
            "forceNameOnly": ["ext-name"],
            "denySkills": ["ext-hidden"]
        }
    });
    std::fs::write(
        &models_path,
        serde_json::to_string_pretty(&initial_cfg).unwrap(),
    )
    .unwrap();

    // 热重载后把 sai-help 改为 hidden（验证 builtin://sai/ 也被拦截），不配置 externalDefault 让 ext-jev 回归默认 index
    let reloaded_cfg = json!({
        "jev": {
            "routing": { "enabled": true, "threshold": 0.7, "maxSkills": 4 }
        },
        "skills": {
            "denySkills": ["sai-help", "ext-hidden"]
        }
    });

    let jev = Arc::new(MockJev::new(vec![Box::new(|_state, questions| {
        let mut answers = Map::new();
        for (qid, qval) in questions {
            let kind = qval["instructions"]["capability"]["kind"]
                .as_str()
                .unwrap_or("");
            let name = qval["instructions"]["capability"]["name"]
                .as_str()
                .unwrap_or("");
            let p = if kind == "skill" && (name == "ext-jev" || name == "ext-name") {
                0.93
            } else {
                0.05
            };
            answers.insert(qid.clone(), json!({ "noul": p }));
        }
        Ok(SystemOneReply {
            answers,
            model: Some("jev-mock".into()),
        })
    })]));

    let llm = Arc::new(ScriptedLlm::new(vec![
        // Step 1: 解锁 skills_list、skills_read、reload_config
        ScriptedLlm::tool_calls(vec![
            (
                "s1",
                "tool_search",
                json!({ "query": "skills_list skills_read" }),
            ),
            ("s2", "tool_search", json!({ "query": "reload_config" })),
        ]),
        // Step 2: 验证 skills_list 过滤 hidden，skills_read 拦截 ext-hidden；再写入新配置并热重载
        ScriptedLlm::tool_calls(vec![
            (
                "l1",
                "invoke_tool",
                json!({ "tool_name": "skills_list", "arguments": {} }),
            ),
            (
                "h1",
                "invoke_tool",
                json!({ "tool_name": "skills_read", "arguments": { "name": "ext-hidden" } }),
            ),
            (
                "w1",
                "write",
                json!({
                    "path": models_path.to_string_lossy(),
                    "content": serde_json::to_string_pretty(&reloaded_cfg).unwrap()
                }),
            ),
            (
                "r1",
                "invoke_tool",
                json!({ "tool_name": "reload_config", "arguments": {} }),
            ),
        ]),
        // Step 3: 热重载后尝试通过 read("builtin://sai/sai-help/SKILL.md") 绕过 hidden，应被拒绝
        ScriptedLlm::tool_calls(vec![(
            "b1",
            "read",
            json!({ "path": "builtin://sai/sai-help/SKILL.md" }),
        )]),
        ScriptedLlm::text("skill policy verified"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            models_path: Some(models_path.clone()),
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
        text: "check skill exposure policy and reload".into(),
        images: Vec::new(),
    });
    let reply = collect_until_done(&mut ev_rx, 1).await;
    assert!(reply.contains("skill policy verified"));

    let seen = llm.seen_contexts();
    // 1. 静态系统提示词：sai-help 为索引（含描述但不灌入正文），ext-index 为索引，ext-name 仅名字，ext-jev 与 ext-hidden 不出现
    let sp = &seen[0].system_prompt;
    assert!(sp.contains("source=\"sai-builtin\" exposure=\"index\""));
    assert!(sp.contains("<name>sai-help</name>"));
    assert!(sp.contains("Built-in sai Agent guide"));
    assert!(!sp.contains("sai 内置 Agent 帮助手册"));
    assert!(sp.contains("<name>ext-index</name>"));
    assert!(sp.contains("Always indexed workflow"));
    assert!(!sp.contains("EXT_INDEX_BODY"));
    assert!(sp.contains("<name>ext-name</name>"));
    assert!(!sp.contains("Name-only workflow desc"));
    assert!(!sp.contains("ext-jev"));
    assert!(!sp.contains("ext-hidden"));

    // 2. Jev 候选集合：仅包含 JevRoute(ext-jev) 与 NameOnly(ext-name)，不包含 Index(sai-help / ext-index) 与 Hidden(ext-hidden)
    let jev_calls = jev.calls();
    let jev_skill_names: Vec<String> = jev_calls[0]
        .1
        .values()
        .filter(|v| v["instructions"]["capability"]["kind"] == "skill")
        .filter_map(|v| {
            v["instructions"]["capability"]["name"]
                .as_str()
                .map(String::from)
        })
        .collect();
    assert!(jev_skill_names.contains(&"ext-jev".to_string()));
    assert!(jev_skill_names.contains(&"ext-name".to_string()));
    assert!(!jev_skill_names.contains(&"sai-help".to_string()));
    assert!(!jev_skill_names.contains(&"ext-index".to_string()));
    assert!(!jev_skill_names.contains(&"ext-hidden".to_string()));

    // 3. 验证 skills_list 附带 exposure 且不含 ext-hidden，skills_read 拒绝 ext-hidden
    let final_ctx = seen.last().unwrap();
    let all_results: Vec<(String, bool, String)> = final_ctx
        .messages
        .iter()
        .filter_map(|m| match m {
            LlmMessage::ToolResult {
                tool_name,
                is_error,
                content,
                ..
            } => {
                let text = content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                Some((tool_name.clone(), *is_error, text))
            }
            _ => None,
        })
        .collect();

    let list_res = all_results
        .iter()
        .find(|(n, err, body)| {
            n == "invoke_tool"
                && !err
                && body.contains("\"sai_builtin_skills\"")
                && !body.contains("\"router\"")
        })
        .map(|(_, _, b)| b)
        .expect("should have skills_list output");
    assert!(list_res.contains("\"exposure\": \"index\""));
    assert!(list_res.contains("\"exposure\": \"name_only\""));
    assert!(!list_res.contains("ext-hidden"));

    assert!(
        all_results
            .iter()
            .any(|(_, err, b)| *err && b.contains("ext-hidden") && b.contains("hidden")),
        "skills_read 应拒绝读取被策略隐藏的技能"
    );

    // 4. 验证热重载后下一次步收到 ext-jev 索引增量（含描述但无正文），且 read("builtin://sai/sai-help/SKILL.md") 被 hidden 策略拦截
    let saw_reloaded_index_delta = seen[2].messages.iter().any(|m| match m {
        LlmMessage::User { content, .. } => content.iter().any(|b| match b {
            ContentBlock::Text { text } => {
                text.contains("<runtime-context kind=\"delta\">")
                    && text.contains("<name>ext-jev</name>")
                    && text.contains("Jev routed workflow desc")
                    && !text.contains("EXT_JEV_BODY")
            }
            _ => false,
        }),
        _ => false,
    });
    assert!(
        saw_reloaded_index_delta,
        "reload_config 修改 skills.forceIndex 后下一次 LLM 步应增量注入名称与描述索引"
    );

    assert!(
        all_results.iter().any(|(n, err, b)| n == "read"
            && *err
            && b.contains("sai-help")
            && b.contains("hidden")),
        "热重载将 sai-help 设为 hidden 后，read(builtin://sai/sai-help/SKILL.md) 必须被拦截"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}
