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
                Ok(SystemOneReply {
                    answers: Map::new(),
                    model: None,
                })
            })
        }
    }

    let ws = temp_ws("jev-audit-timeout");
    let cwd = ws.to_string_lossy().into_owned();
    let llm = Arc::new(MockLlm::new(vec![
        MockLlm::tool(
            "t1",
            "write",
            json!({ "path": "after_timeout.txt", "content": "human-approved" }),
        ),
        MockLlm::text("done"),
    ]));
    let jev_cfg = JevConfig {
        audit: JevAuditConfig {
            enabled: true,
            timeout_seconds: 1,
            ..JevAuditConfig::default()
        },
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
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "trigger audit timeout".into(),
        images: Vec::new(),
    });

    let mut saw_timeout = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        match tokio::time::timeout_at(deadline, ev_rx.recv())
            .await
            .expect("timeout")
            .expect("closed")
        {
            AcpEvent::PermissionRequested(req) => {
                let esc = req
                    .audit_escalation
                    .expect("硬超时必须附带 audit_escalation");
                assert_eq!(esc.kind, AuditEscalationKind::Timeout);
                assert!(esc.summary.contains("超时"));
                saw_timeout = true;
                backend.send(AcpCommand::AnswerPermission {
                    rpc_id: req.rpc_id,
                    option_id: Some("allow_once".into()),
                });
            }
            AcpEvent::PromptFinished { prompt_id: 1, .. } => break,
            _ => {}
        }
    }
    assert!(saw_timeout);
    assert_eq!(
        std::fs::read_to_string(ws.join("after_timeout.txt")).unwrap(),
        "human-approved"
    );
    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}
