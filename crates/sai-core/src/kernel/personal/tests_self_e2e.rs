//! 【个人助手】【档案对话回归】使用真实会话循环验证专属工具的注册、持久化与即时刷新。

use super::*;
use crate::acp::{AcpCommand, AcpEvent};
use crate::kernel::tests_e2e_helpers::{ScriptedLlm, recv_event, temp_workspace};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::mpsc;

/// 【个人助手】【连续修改】无参数，验证同一轮中下一次模型请求看到刚保存的档案，解绑后恢复普通会话。
#[tokio::test]
async fn self_edits_refresh_next_model_step_and_unbind_cleanly() {
    let root = temp_workspace("bot-self-chat");
    let store = BotStore::new(root.join("bots"));
    let cfg = BotConfig::new_workspace("helper", "Helper", "整理资料").unwrap();
    store.create_bot(cfg, "", "").unwrap();
    let llm = Arc::new(ScriptedLlm::new(vec![
        ScriptedLlm::tool_call_reply(
            "self1",
            "bot_self",
            json!({"action":"profile","name":"松鼠","description":"项目助理"}),
        ),
        ScriptedLlm::tool_call_reply(
            "self2",
            "bot_self",
            json!({"action":"append","section":"soul","text":"先给结论再列依据"}),
        ),
        ScriptedLlm::tool_call_reply(
            "self3",
            "bot_self",
            json!({"action":"append","section":"memory","text":"周报在星期四提交"}),
        ),
        ScriptedLlm::tool_call_reply(
            "self4",
            "bot_self",
            json!({"action":"append","section":"skill","skill":"周报","text":"列出本周交付内容"}),
        ),
        ScriptedLlm::text_reply("已保存"),
        ScriptedLlm::text_reply("普通会话"),
    ]));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let cwd = root.to_string_lossy().to_string();
    let backend = BuiltinBackend::spawn_with_client(
        cwd.clone(),
        vec![],
        BuiltinLaunchConfig {
            ephemeral: true,
            models_path: Some(root.join("models.json")),
            personal_root: Some(root.clone()),
            ..Default::default()
        },
        llm.clone(),
        tx,
    );
    backend.send(AcpCommand::NewSession { cwd });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut rx).await {
            break session_id;
        }
    };
    for (prompt_id, id) in [(1, "helper"), (2, "")] {
        backend.send(AcpCommand::SetConfigOption {
            session_id: sid.clone(),
            config_id: "__bind_bot__".into(),
            value: id.into(),
        });
        backend.send(AcpCommand::Prompt {
            session_id: sid.clone(),
            prompt_id,
            text: "更新自己的档案".into(),
            images: vec![],
        });
        loop {
            match recv_event(&mut rx).await {
                AcpEvent::PromptFinished { .. } => break,
                AcpEvent::Error(msg) => panic!("{msg}"),
                _ => {}
            }
        }
    }
    backend.shutdown().await;
    let contexts = llm.seen_contexts.lock().unwrap();
    assert_eq!(contexts.len(), 6);
    assert!(contexts[0].tools.iter().any(|t| t.name == "bot_self"));
    assert!(
        contexts[1].system_prompt.contains("松鼠"),
        "{:?}",
        contexts[1].messages.last()
    );
    assert!(contexts[1].system_prompt.contains("项目助理"));
    assert!(contexts[2].system_prompt.contains("先给结论再列依据"));
    assert!(contexts[3].system_prompt.contains("> 周报在星期四提交"));
    assert!(contexts[4].system_prompt.contains("列出本周交付内容"));
    assert!(!contexts[5].tools.iter().any(|t| t.name == "bot_self"));
    assert!(!contexts[5].system_prompt.contains("<personal-bot "));
    let profile = store.load_bot("helper").unwrap().unwrap();
    assert_eq!(profile.config.name, "松鼠");
    assert!(profile.soul.contains("## 边界"));
    assert!(profile.memory.contains("周报在星期四提交"));
    std::fs::remove_dir_all(root).unwrap();
}
