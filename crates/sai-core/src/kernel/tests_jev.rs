#![allow(unused_imports)]
use super::tests_jev_helpers::*;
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
    std::fs::write(
        mem_dir.join("db-migration.md"),
        "# DB Migration Guide\nUse sqlx.",
    )
    .unwrap();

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
