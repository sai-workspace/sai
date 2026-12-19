//! 【内置内核】【Goal 工具条件暴露与动态注入回归测试】验证：
//! 1. 默认未启用 Goal 且未开启 Jev 路由时，`get_goal` / `create_goal` / `update_goal`
//!    对顶层 `tools`、`tool_search`、Code Mode 沙箱与静态系统提示词完全隐藏；
//! 2. 用户使用 `/goal` 激活 Goal 后，三个 Goal 工具立即自动注入顶层直连工具，冻结系统提示词字节恒定，
//!    并通过 `<runtime-context>` 尾部补充 `GOAL_TOOLS_GUIDELINE`；`/goal clear` 后自动回收；
//! 3. 开启 Jev 语义路由且未启用 Goal 时，Goal 工具仅作为延迟工具交由 Jev `<jev-preselect>` 按需暴露；
//!    模型通过 `invoke_tool(create_goal)` 创建目标后立即自动晋升为顶层直连工具；
//! 4. `denyTools` / `forceDirect` / `forceDeferred` 显式策略覆盖保持最高优先级。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, GoalCommandOp, SessionUpdate, ThreadGoalStatus};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::prompt::{GOAL_TOOLS_GUIDELINE, build_static_system_prompt};
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamOptions,
};
use crate::kernel::jev::JevConfig;
use crate::kernel::jev::client::{JevEvaluator, SystemOneReply};
use crate::kernel::tools::exposure::{
    DynamicToolGates, GOAL_TOOLS, ToolExposure, ToolMode, ToolPolicyConfig,
};
use crate::kernel::tools::router::ToolRouter;
use crate::kernel::tools::{BoxFuture, ToolRegistry};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-goal-tools-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

type StepFn = Box<dyn Fn(&ModelSpec, &LlmContext) -> AssistantMessage + Send + Sync>;

struct ScriptedLlm {
    steps: Mutex<VecDeque<StepFn>>,
    seen: Mutex<Vec<LlmContext>>,
}

impl ScriptedLlm {
    fn new(steps: Vec<StepFn>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn text(body: &str) -> StepFn {
        let body = body.to_string();
        Box::new(move |spec, _| AssistantMessage {
            content: vec![ContentBlock::Text { text: body.clone() }],
            api: spec.api,
            provider: spec.provider.clone(),
            model: spec.id.clone(),
            usage: LlmUsage {
                input: 80,
                output: 20,
                total_tokens: 100,
                ..Default::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        })
    }

    fn tool(id: &str, name: &str, args: Value) -> StepFn {
        let id = id.to_string();
        let name = name.to_string();
        Box::new(move |spec, _| AssistantMessage {
            content: vec![ContentBlock::ToolCall {
                id: id.clone(),
                name: name.clone(),
                arguments: args.clone(),
                raw_arguments: None,
            }],
            api: spec.api,
            provider: spec.provider.clone(),
            model: spec.id.clone(),
            usage: LlmUsage {
                input: 90,
                output: 30,
                total_tokens: 120,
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
        tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, AssistantMessage> {
        self.seen.lock().unwrap().push(context.clone());
        let step = self.steps.lock().unwrap().pop_front();
        Box::pin(async move {
            let msg = match step {
                Some(f) => f(model, context),
                None => AssistantMessage {
                    content: vec![ContentBlock::Text {
                        text: "fallback".into(),
                    }],
                    api: model.api,
                    provider: model.provider.clone(),
                    model: model.id.clone(),
                    usage: LlmUsage::default(),
                    stop_reason: StopReason::Stop,
                    error_message: None,
                    timestamp: 1,
                },
            };
            if let Some(tx) = tx {
                let t = msg.joined_text();
                if !t.is_empty() {
                    let _ = tx.send(StreamDelta::Text(t));
                }
            }
            msg
        })
    }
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

async fn wait_prompt_finished(
    rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
    target_pid: u64,
) -> Vec<AcpEvent> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let mut events = Vec::new();
    loop {
        let evt = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("PromptFinished timeout")
            .expect("channel closed");
        let done = matches!(
            &evt,
            AcpEvent::PromptFinished { prompt_id, .. } if *prompt_id == target_pid
        );
        events.push(evt);
        if done {
            return events;
        }
    }
}

async fn wait_goal_status(
    rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
    expected: Option<ThreadGoalStatus>,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        let evt = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("GoalUpdated timeout")
            .expect("channel closed");
        if let AcpEvent::Update {
            update: SessionUpdate::GoalUpdated(goal),
            ..
        } = evt
            && goal.map(|g| g.status) == expected
        {
            return;
        }
    }
}

fn has_tool_schema(ctx: &LlmContext, name: &str) -> bool {
    ctx.tools.iter().any(|t| t.name == name)
}

fn joined_user_texts(ctx: &LlmContext) -> Vec<String> {
    ctx.messages
        .iter()
        .filter_map(|m| match m {
            LlmMessage::User { content, .. } => {
                let text = content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (!text.is_empty()).then_some(text)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn goal_tools_hidden_by_default_exposed_by_jev_or_goal_and_policy_overrides_honored() {
    let reg = ToolRegistry::default_coding_tools();
    let policy = ToolPolicyConfig {
        mode: ToolMode::CodeMode,
        ..Default::default()
    };

    // 1. 默认态（未使用 Goal 且未开启 Jev）：全部 Goal 工具在顶层、延迟检索、Code Mode 与静态提示词中均完全隐藏
    let hidden_router = ToolRouter::build_with_gates(
        &reg,
        &policy,
        false,
        DynamicToolGates {
            has_compacted: false,
            has_goal: false,
            freehand_enabled: false,
        },
    );
    for name in GOAL_TOOLS {
        assert!(
            hidden_router.get(name).is_none(),
            "默认未启用 Goal 且关闭 Jev 时 `{name}` 应完全隐藏"
        );
        assert!(
            !hidden_router
                .code_mode_catalog()
                .iter()
                .any(|c| c.tool_name == *name),
            "默认未启用 Goal 时 `{name}` 不应进入 Code Mode 目录"
        );
    }
    assert!(
        hidden_router
            .search_deferred_tools("goal objective budget 目标", 10)
            .iter()
            .all(|h| !GOAL_TOOLS.contains(&h.name.as_str())),
        "未开启 Jev 且未启用 Goal 时 `tool_search` 不应检索出 Goal 工具"
    );
    let direct_names = hidden_router.direct_names();
    let static_prompt = build_static_system_prompt("/tmp/ws", &direct_names, None, "");
    assert!(
        !static_prompt.contains(GOAL_TOOLS_GUIDELINE),
        "未暴露 Goal 工具时静态系统提示词不应输出 Goal 使用指引"
    );

    // 2. 开启 Jev 语义路由但尚未使用 Goal：不占顶层工具槽位，仅作为 goal 命名空间延迟工具供 Jev 路由
    let jev_router = ToolRouter::build_with_gates(
        &reg,
        &policy,
        true,
        DynamicToolGates {
            has_compacted: false,
            has_goal: false,
            freehand_enabled: false,
        },
    );
    for name in GOAL_TOOLS {
        let entry = jev_router
            .get(name)
            .unwrap_or_else(|| panic!("开启 Jev 后 `{name}` 应注册为延迟工具"));
        assert_eq!(entry.exposure, ToolExposure::Deferred);
        assert_eq!(entry.namespace, "goal");
        assert!(
            !jev_router.direct_names().contains(name),
            "开启 Jev 但尚未使用 Goal 时 `{name}` 不应占用顶层直连槽位"
        );
    }

    // 3. 用户启用 Goal 后（无论 Jev 开或关）：三个 Goal 工具自动注入为顶层直连
    for jev_on in [false, true] {
        let active_router = ToolRouter::build_with_gates(
            &reg,
            &policy,
            jev_on,
            DynamicToolGates {
                has_compacted: false,
                has_goal: true,
                freehand_enabled: false,
            },
        );
        for name in GOAL_TOOLS {
            let entry = active_router
                .get(name)
                .unwrap_or_else(|| panic!("启用 Goal 后 `{name}` 应自动注入"));
            assert_eq!(entry.exposure, ToolExposure::Direct);
            assert!(active_router.direct_names().contains(name));
        }
        let active_names = active_router.direct_names();
        let active_prompt = build_static_system_prompt("/tmp/ws", &active_names, None, "");
        assert!(
            active_prompt.contains(GOAL_TOOLS_GUIDELINE),
            "启用 Goal 后静态系统提示词应包含 Goal 使用指引"
        );
    }

    // 4. 策略覆盖优先级：denyTools > forceDirect > 动态门控 > forceDeferred
    let mut custom = ToolPolicyConfig::default();
    custom.force_direct.push("create_goal".into());
    custom.deny_tools.push("update_goal".into());
    assert_eq!(
        custom.resolve_exposure_with_gates(
            "create_goal",
            ToolExposure::Direct,
            false,
            DynamicToolGates::default(),
        ),
        ToolExposure::Direct,
        "forceDirect 应覆盖默认隐藏"
    );
    assert_eq!(
        custom.resolve_exposure_with_gates(
            "update_goal",
            ToolExposure::Direct,
            true,
            DynamicToolGates {
                has_compacted: false,
                has_goal: true,
                freehand_enabled: false,
            },
        ),
        ToolExposure::Hidden,
        "denyTools 应高于 Goal 激活态与 Jev 开关"
    );

    let mut deferred_policy = ToolPolicyConfig::default();
    deferred_policy.force_deferred.push("get_goal".into());
    assert_eq!(
        deferred_policy.resolve_exposure_with_gates(
            "get_goal",
            ToolExposure::Direct,
            false,
            DynamicToolGates {
                has_compacted: false,
                has_goal: true,
                freehand_enabled: false,
            },
        ),
        ToolExposure::Deferred,
        "Goal 激活后仍应尊重用户显式 forceDeferred"
    );
}

#[tokio::test]
async fn goal_tools_auto_injected_on_user_goal_and_reclaimed_on_clear() {
    let ws = temp_ws("user-goal-inject");
    let llm = Arc::new(ScriptedLlm::new(vec![
        // Turn 1（普通对话）：此时未启用 Goal
        ScriptedLlm::text("ordinary-reply"),
        // Turn 2（用户触发 /goal 自动续跑）：调用 get_goal 与 update_goal(complete)
        ScriptedLlm::tool("call_get_goal", "get_goal", json!({})),
        ScriptedLlm::tool(
            "call_complete_goal",
            "update_goal",
            json!({ "status": "complete" }),
        ),
        ScriptedLlm::text("goal-completed"),
        // Turn 3（用户 /goal clear 后的普通对话）：Goal 工具应已回收隐藏
        ScriptedLlm::text("after-clear-reply"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_client(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            ..Default::default()
        },
        llm.clone(),
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    // 1. 首轮普通对话：无 Goal 工具、无 Goal 提示词指引
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "你好，帮我看下当前目录".into(),
        images: Vec::new(),
    });
    wait_prompt_finished(&mut ev_rx, 1).await;

    // 2. 用户启用 Goal：自动注入三个 Goal 工具并启动自动续跑完成目标（内部续跑回合不发 PromptFinished(0)）
    backend.send(AcpCommand::GoalOp {
        session_id: sid.clone(),
        op: GoalCommandOp::Set {
            objective: "验证 Goal 工具自动注入与完结".into(),
            token_budget: Some(10_000),
        },
    });
    let mut saw_complete = false;
    let mut saw_goal_reply = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline && !(saw_complete && saw_goal_reply) {
        if let Ok(Some(evt)) = tokio::time::timeout(Duration::from_millis(250), ev_rx.recv()).await
        {
            match evt {
                AcpEvent::Update {
                    update: SessionUpdate::GoalUpdated(Some(g)),
                    ..
                } if g.status == ThreadGoalStatus::Complete => {
                    saw_complete = true;
                }
                AcpEvent::Update {
                    update: SessionUpdate::AgentMessageChunk(chunk),
                    ..
                } if chunk.contains("goal-completed") => {
                    saw_goal_reply = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_complete && saw_goal_reply,
        "应完成 Goal 自动续跑并收到最终回复 (complete={saw_complete}, reply={saw_goal_reply})"
    );
    tokio::time::sleep(Duration::from_millis(120)).await;

    // 3. 用户执行 /goal clear：清空 Goal 并回收 Goal 工具
    backend.send(AcpCommand::GoalOp {
        session_id: sid.clone(),
        op: GoalCommandOp::Clear,
    });
    wait_goal_status(&mut ev_rx, None).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 2,
        session_id: sid.clone(),
        text: "清空目标后的普通问题".into(),
        images: Vec::new(),
    });
    wait_prompt_finished(&mut ev_rx, 2).await;

    let seen = llm.seen_contexts();
    assert_eq!(seen.len(), 5, "应记录 5 次模型调用，实际 {}", seen.len());

    // 校验 Turn 1：完全隐藏 Goal 工具与指引
    for name in GOAL_TOOLS {
        assert!(
            !has_tool_schema(&seen[0], name),
            "Turn 1 未使用 Goal 时顶层不应暴露 `{name}`"
        );
    }
    assert!(
        !seen[0].system_prompt.contains(GOAL_TOOLS_GUIDELINE),
        "Turn 1 冻结系统提示词不应包含 Goal 指引"
    );
    assert!(
        joined_user_texts(&seen[0])
            .iter()
            .all(|t| !t.contains(GOAL_TOOLS_GUIDELINE)),
        "Turn 1 `<runtime-context>` 不应提前泄露 Goal 指引"
    );

    // 校验 Turn 2（Goal 续跑）：三个 Goal 工具自动注入，冻结前缀零改写，`<runtime-context>` 尾部补充指引
    for name in GOAL_TOOLS {
        assert!(
            has_tool_schema(&seen[1], name),
            "用户启用 Goal 后顶层应自动注入 `{name}`"
        );
    }
    assert_eq!(
        seen[0].system_prompt, seen[1].system_prompt,
        "动态注入 Goal 工具时严禁改写冻结静态系统提示词"
    );
    assert!(
        joined_user_texts(&seen[1])
            .iter()
            .any(|t| t.contains("<runtime-context") && t.contains(GOAL_TOOLS_GUIDELINE)),
        "Goal 激活后应经 `<runtime-context>` 尾部补充 Goal 使用指引"
    );

    // 校验 Turn 3（/goal clear 后）：Goal 工具全部回收为隐藏
    for name in GOAL_TOOLS {
        assert!(
            !has_tool_schema(&seen[4], name),
            "`/goal clear` 后顶层应自动回收 `{name}`"
        );
    }

    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn goal_tools_exposed_via_jev_preselect_and_promoted_after_create_goal() {
    let ws = temp_ws("jev-goal-expose");

    let jev = Arc::new(MockJevEvaluator::new(vec![Box::new(
        |_state, questions| {
            let mut answers = Map::new();
            for (qid, qval) in questions {
                let kind = qval["instructions"]["capability"]["kind"]
                    .as_str()
                    .unwrap_or("");
                let name = qval["instructions"]["capability"]["name"]
                    .as_str()
                    .unwrap_or("");
                let p = if kind == "tool" && name == "create_goal" {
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
        },
    )]));

    let llm = Arc::new(ScriptedLlm::new(vec![
        // Step 1：通过 Jev 暴露的 `create_goal` 经 `invoke_tool` 创建长程目标
        ScriptedLlm::tool(
            "call_invoke_create_goal",
            "invoke_tool",
            json!({
                "tool_name": "create_goal",
                "arguments": {
                    "objective": "通过 Jev 暴露创建的长程目标",
                    "token_budget": 20000
                }
            }),
        ),
        // Step 2：创建成功后 Goal 工具应已晋升直连，直接回复完成本回合
        ScriptedLlm::text("created-via-jev"),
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
            ..Default::default()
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
        session_id: sid.clone(),
        text: "请帮我创建一个长程目标，预算 20000 tokens".into(),
        images: Vec::new(),
    });
    wait_prompt_finished(&mut ev_rx, 1).await;

    // 1. 确认 Jev 路由收到了 `create_goal` 等 Goal 工具候选
    let jev_calls = jev.calls();
    assert!(!jev_calls.is_empty(), "开启 Jev 路由后应触发回合前导预选");
    let saw_goal_candidate = jev_calls[0].1.values().any(|q| {
        q["instructions"]["capability"]["kind"] == "tool"
            && q["instructions"]["capability"]["name"] == "create_goal"
    });
    assert!(
        saw_goal_candidate,
        "Jev 候选集中应包含延迟态的 `create_goal` 工具"
    );

    // 2. 校验 Step 1：顶层仍不含 Goal 工具（零前缀开销），仅通过 `<jev-preselect>` 暴露并附带 `<runtime-context>` 指引
    let seen = llm.seen_contexts();
    assert!(
        seen.len() >= 2,
        "应至少有 2 步模型调用，实际 {}",
        seen.len()
    );
    for name in GOAL_TOOLS {
        assert!(
            !has_tool_schema(&seen[0], name),
            "仅经 Jev 预选前导暴露时，顶层 `tools` 不应提前放入 `{name}`"
        );
    }
    let step1_users = joined_user_texts(&seen[0]);
    assert!(
        step1_users
            .iter()
            .any(|t| t.contains("<jev-preselect") && t.contains("create_goal")),
        "Step 1 应包含 Jev 预选下发的 `create_goal` Schema"
    );
    assert!(
        step1_users
            .iter()
            .any(|t| t.contains("<runtime-context") && t.contains(GOAL_TOOLS_GUIDELINE)),
        "Jev 解锁 `create_goal` 后应经 `<runtime-context>` 补充 Goal 使用指引"
    );

    // 3. 校验 Step 2：调用 `create_goal` 生效后，三个 Goal 工具立即自动晋升为顶层直连工具
    for name in GOAL_TOOLS {
        assert!(
            has_tool_schema(&seen[1], name),
            "调用 `create_goal` 创建目标后，下一步应自动注入直连工具 `{name}`"
        );
    }

    let _ = std::fs::remove_dir_all(&ws);
}
