//! 【上下文自管理】【压力提醒】通过普通工具回合检验窗口、候选范围、重放与冷却。

use super::agent::{BuiltinSession, hooks::ExecutionMode, loop_runner::LoopRuntime};
use super::ai::{ContentBlock, LlmMessage, LlmUsage, StopReason, ThinkingLevel, WireApi};
use super::session::{
    SessionEntryKind as Kind, SessionTree,
    freehand::{
        ContextFreehandConfig, FREEHAND_TOOL_NAME, FreehandTurnCollector,
        turn_end::commit_freehand_turn_end,
    },
};
use super::tests_freehand::{asst_msg, tool_res, user_msg};
use super::tests_freehand_compaction::test_runtime;
use super::tests_freehand_ranges::apply;
use super::tests_prefix_wire::make_model;
use serde_json::json;
use std::path::Path;
use tokio::sync::watch;

const NOTE: &str = " | Long outputs ";

/// 【上下文自管理】【运行环境】按 auto 选择自动压缩回退，返回启用了工具的会话和临时运行时。
fn setup(auto: bool) -> (BuiltinSession, LoopRuntime) {
    let runtime = test_runtime(Path::new("/tmp"));
    let mut model = make_model(
        "anthropic",
        "test",
        WireApi::AnthropicMessages,
        "https://example.invalid",
    );
    model.context_limit = Some(100_000);
    let mut session = BuiltinSession::with_mode(
        SessionTree::new("/tmp".into(), None),
        None,
        "/tmp".into(),
        model,
        ThinkingLevel::Off,
        ExecutionMode::Default,
    );
    session.set_freehand(
        ContextFreehandConfig {
            enabled: true,
            auto_compact: auto,
        },
        &runtime.tools,
    );
    session.append_input(user_msg("keep working"), None);
    (session, runtime)
}

/// 【上下文自管理】【追加回执】向 session 写入工具 name 的正文 body，使用 runtime 和已用量 used 提交，返回新增的状态文本。
fn turn(
    session: &mut BuiltinSession,
    runtime: &LoopRuntime,
    name: &str,
    body: &str,
    used: u64,
) -> String {
    let sid = session.tree.header.id.clone();
    let call = format!("call_{}", session.tree.entries.len());
    let mut msg = asst_msg(
        vec![ContentBlock::ToolCall {
            id: call.clone(),
            name: name.into(),
            arguments: json!({}),
            raw_arguments: None,
        }],
        StopReason::ToolUse,
    );
    let LlmMessage::Assistant(asst) = &mut msg else {
        unreachable!()
    };
    asst.usage = LlmUsage {
        input: used,
        ..Default::default()
    };
    let owner = session.append_input(msg, None).id;
    let mut result = tool_res(&call, name, body);
    if let LlmMessage::ToolResult { is_error, .. } = &mut result {
        *is_error = name == "failed";
    }
    let receipt = session.append_input(result, Some(&owner)).id;
    let collector = FreehandTurnCollector::new(owner, 1);
    let (_tx, cancel) = watch::channel(false);
    assert!(
        commit_freehand_turn_end(runtime, session, &sid, &collector, &[receipt], 200, &cancel)
            .unwrap()
            .is_none()
    );
    match &session.tree.entries.last().unwrap().kind {
        Kind::ContextEdit {
            replacement: Some(blocks),
            ..
        } => match blocks.as_slice() {
            [ContentBlock::Text { text }] => text.clone(),
            _ => panic!("missing meter"),
        },
        _ => String::new(),
    }
}

/// 【上下文自管理】【生效区间】无参数，核对实际配置、未知窗口、触发线及自动压缩先行时的静默，无返回值。
#[tokio::test]
async fn reminders_follow_the_effective_window_and_real_compaction_settings() {
    for (auto, used, expected) in [
        (false, 55_000, false),
        (false, 61_000, true),
        (true, 49_000, false),
        (true, 55_000, true),
        (true, 61_000, false),
    ] {
        let (mut session, mut runtime) = setup(auto);
        runtime.compaction.trigger_ratio = 0.6;
        assert!(!turn(&mut session, &runtime, "read", &"x".repeat(20_000), 40_000).contains(NOTE));
        let meter = turn(&mut session, &runtime, "read", "ok", used);
        assert_eq!(
            meter.contains(NOTE),
            expected,
            "auto={auto} used={used} {meter}"
        );
    }
    let (mut session, runtime) = setup(false);
    turn(&mut session, &runtime, "read", &"x".repeat(20_000), 60_000);
    session.model.context_limit = None;
    session.model.context_window = 0;
    assert!(!turn(&mut session, &runtime, "read", "ok", 90_000).contains(NOTE));
    session.set_freehand(Default::default(), &runtime.tools);
    assert!(turn(&mut session, &runtime, "read", "ok", 90_000).is_empty());
}

/// 【上下文自管理】【分支冷却】无参数，验证编号来自历史元数据，重放不改前缀且同一批候选只提醒一次，无返回值。
#[tokio::test]
async fn reminders_only_append_once_per_recent_group_and_survive_restore() {
    let (mut session, runtime) = setup(false);
    let large = format!("[ctx:999] {}", "a".repeat(20_000));
    assert!(!turn(&mut session, &runtime, "read", &large, 80_000).contains(NOTE));
    let prefix = session.tree.model_messages();
    let before = session.tree.leaf_id.clone().unwrap();
    let meter = turn(&mut session, &runtime, "read", "ok", 86_000);
    assert!(
        meter.contains(" | Long outputs #3 ") && !meter.contains("999"),
        "{meter}"
    );
    let sent = session.tree.model_messages();
    assert!(sent.starts_with(&prefix));
    assert!(
        session
            .tree
            .build_context()
            .messages
            .iter()
            .all(|m| !format!("{m:?}").contains(NOTE))
    );
    let entries =
        serde_json::from_slice(&serde_json::to_vec(&session.tree.entries).unwrap()).unwrap();
    session.tree = SessionTree::from_parts(session.tree.header.clone(), entries);
    assert_eq!(sent, session.tree.model_messages());
    assert!(!turn(&mut session, &runtime, "read", &large, 86_000).contains(NOTE));
    assert!(session.tree.model_messages().starts_with(&sent));
    // 1. 【上下文自管理】【持续压力】长输出持续出现也要间隔八轮，过期候选不可重新出现
    for _ in 0..7 {
        assert!(!turn(&mut session, &runtime, "read", "ok", 90_000).contains(NOTE));
    }
    let next = turn(&mut session, &runtime, "read", "ok", 90_000);
    assert!(
        next.contains(" | Long outputs #7 ") && !next.contains("#3"),
        "{next}"
    );
    // 2. 【上下文自管理】【分叉隔离】提醒前的独立分支不继承后续冷却
    session.tree = session
        .tree
        .fork_from(Some(&before), "/fork".into())
        .unwrap();
    assert!(turn(&mut session, &runtime, "read", "ok", 86_000).contains(NOTE));
}

/// 【上下文自管理】【跳过条件】无参数，验证错误、微小输出、已处理内容以及管理回合都不触发额外提醒，无返回值。
#[tokio::test]
async fn reminders_skip_small_failed_and_managed_results() {
    let large = "x".repeat(20_000);
    let (mut session, runtime) = setup(false);
    for name in ["read", "failed", "read", FREEHAND_TOOL_NAME, "read"] {
        let body = if name == "read" { "tiny" } else { &large };
        assert!(!turn(&mut session, &runtime, name, body, 83_000).contains(NOTE));
    }
    let (mut session, runtime) = setup(false);
    turn(&mut session, &runtime, "read", &large, 40_000);
    assert!(
        !turn(
            &mut session,
            &runtime,
            FREEHAND_TOOL_NAME,
            "preview",
            86_000
        )
        .contains(NOTE)
    );
    assert!(!turn(&mut session, &runtime, "read", "ok", 86_000).contains(NOTE));
    let (mut session, runtime) = setup(false);
    turn(&mut session, &runtime, "read", &large, 40_000);
    apply(
        &mut session.tree,
        json!({"ops":[{"op":"shorten","ids":["3"],"text":"done"}]}),
    );
    assert!(!turn(&mut session, &runtime, "read", "ok", 86_000).contains(NOTE));
}

/// 【上下文自管理】【重算范围】无参数，核对当前回执只增加影响范围，多条可用结果合计达标才提示，无返回值。
#[tokio::test]
async fn reminders_weigh_reusable_suffix_and_cap_the_list() {
    // 1. 【上下文自管理】【低收益】当前结果很长，修改旧输出会导致后续大量内容失去复用机会
    let (mut session, runtime) = setup(false);
    turn(&mut session, &runtime, "read", &"a".repeat(20_000), 40_000);
    let meter = turn(&mut session, &runtime, "read", &"b".repeat(72_000), 65_000);
    assert!(!meter.contains(NOTE), "{meter}");
    // 2. 【上下文自管理】【多项候选】每条约 1,500，最近三条达到合计门槛，不提示本轮结果和更早记录
    let (mut session, runtime) = setup(false);
    for _ in 0..4 {
        turn(&mut session, &runtime, "read", &"a".repeat(6_000), 40_000);
    }
    let meter = turn(&mut session, &runtime, "read", "ok", 83_000);
    assert!(meter.contains(" | Long outputs #9,#7,#5 "), "{meter}");
    let estimate = session.tree.estimate_context_tokens_with_overhead(200);
    let reported: u64 = meter
        .split(" | context ")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .replace(',', "")
        .parse()
        .unwrap();
    assert!(estimate.abs_diff(reported) <= 1, "{estimate} vs {meter}");
    // 3. 【上下文自管理】【旧版消息】没有在首次发送时标记的旧输出不作为直接建议
    let (mut session, runtime) = setup(false);
    session.set_freehand(Default::default(), &runtime.tools);
    turn(&mut session, &runtime, "read", &"a".repeat(20_000), 40_000);
    session.set_freehand(
        ContextFreehandConfig {
            enabled: true,
            auto_compact: false,
        },
        &runtime.tools,
    );
    assert!(!turn(&mut session, &runtime, "read", "ok", 83_000).contains(NOTE));
}

/// 【上下文自管理】【回退边界】无参数，确认提醒本身不会令本应保持历史的请求提前触发自动压缩，无返回值。
#[tokio::test]
async fn reminder_cannot_push_the_request_over_the_auto_compact_threshold() {
    use super::session::compaction::auto_compact_threshold;
    let (mut session, runtime) = setup(true);
    let limit =
        auto_compact_threshold(session.model.effective_context_window(), runtime.compaction);
    turn(&mut session, &runtime, "read", &"x".repeat(20_000), 40_000);
    // 【上下文自管理】【边界对照】通过低压力样本测量基础状态与回执所占空间
    let original = session.tree.clone();
    turn(&mut session, &runtime, "read", "ok", 60_000);
    let base = session.tree.estimate_context_tokens_with_overhead(200) - 60_000;
    session.tree = original;
    let meter = turn(&mut session, &runtime, "read", "ok", limit - base - 10);
    assert!(!meter.contains(NOTE), "{meter}");
    assert!(session.tree.estimate_context_tokens_with_overhead(200) < limit);
}
