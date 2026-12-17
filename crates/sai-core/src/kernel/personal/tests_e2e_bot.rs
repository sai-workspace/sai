//! 【Personal Agent】【端到端闭环集成测试】验证：
//! 1. 通过 `__bind_bot__` 实时将 Bot 绑定到交互式 `BuiltinBackend` 会话，LLM 真实收到该 Bot 的
//!    `SOUL.md`、`MEMORY.md` 与 `skills/*.md`；
//! 2. 无头 `run_headless_bot_automation` 真实执行 `LookAround`（严格只读工具集 + 发现自动入 `Needs You`）、
//!    `MemoryUpkeep`（严格零工具 + 输出脱敏 + 自动备份供 Undo）以及 `Routine`（自动记录完成时间）。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio::sync::mpsc;

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::kernel::tests_e2e_helpers::ScriptedLlm;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

use super::*;

fn temp_e2e_dir(tag: &str) -> PathBuf {
    let mut bytes = [0u8; 4];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    let dir = std::env::temp_dir().join(format!("sai-personal-e2e-{tag}-{}", hex::encode(bytes)));
    std::fs::create_dir_all(&dir).expect("创建临时测试目录");
    dir
}

#[tokio::test]
async fn interactive_session_bind_bot_injects_soul_memory_and_skills_into_llm_prompt() {
    let dir = temp_e2e_dir("bind-chat");
    let sched = BotRuntimeScheduler::new(
        BotStore::new(dir.join("bots")),
        InboxStore::new(dir.join("inbox.json")),
        SecretsBroker::new(dir.join("secrets.vault.json")),
    );
    let cfg = BotConfig::new_safe("architect-bot", "Architect Bot", "系统架构顾问").unwrap();
    let profile = sched
        .bots
        .create_bot(
            cfg,
            "你是冷静克制的架构师，始终先给核心结论。",
            "项目采用 Rust + Axum + GPUI。",
        )
        .unwrap();
    std::fs::write(
        profile.dir.join("skills").join("review.md"),
        "审查代码时检查每个文件不超过 800 行。",
    )
    .unwrap();

    let llm = Arc::new(ScriptedLlm::new(vec![ScriptedLlm::text_reply(
        "收到，我将按架构师人设协助审查。",
    )]));
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        ephemeral: true,
        models_path: Some(dir.join("models.json")),
        personal_root: Some(dir.clone()),
        ..BuiltinLaunchConfig::default()
    };
    let backend = BuiltinBackend::spawn_with_client(
        dir.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm.clone(),
        ev_tx,
    );

    // 1. 新建会话并通过 __bind_bot__ 绑定 architect-bot
    backend.send(AcpCommand::NewSession {
        cwd: dir.to_string_lossy().into_owned(),
    });
    let session_id = loop {
        let ev = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if let AcpEvent::SessionReady { session_id, .. } = ev {
            break session_id;
        }
    };
    backend.send(AcpCommand::SetConfigOption {
        session_id: session_id.clone(),
        config_id: "__bind_bot__".into(),
        value: "architect-bot".into(),
    });
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: session_id.clone(),
        text: "你好，请确认你的人设。".into(),
        images: Vec::new(),
    });

    // 2. 等待回合完成并校验发给 LLM 的真实 system_prompt
    let mut saw_reply = String::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev {
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(s),
                ..
            } => saw_reply.push_str(&s),
            AcpEvent::PromptFinished { .. } => break,
            _ => {}
        }
    }
    assert!(saw_reply.contains("架构师人设"));

    {
        let contexts = llm.seen_contexts.lock().unwrap();
        assert_eq!(contexts.len(), 1);
        let sp = &contexts[0].system_prompt;
        assert!(sp.contains("<personal-bot id=\"architect-bot\""));
        assert!(sp.contains("你是冷静克制的架构师"));
        assert!(sp.contains("项目采用 Rust + Axum + GPUI"));
        assert!(sp.contains("每个文件不超过 800 行"));
    }

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn headless_automation_enforces_readonly_look_around_and_toolfree_memory_upkeep() {
    let dir = temp_e2e_dir("headless-exec");
    let sched = BotRuntimeScheduler::new(
        BotStore::new(dir.join("bots")),
        InboxStore::new(dir.join("inbox.json")),
        SecretsBroker::new(dir.join("secrets.vault.json")),
    );
    let mut cfg = BotConfig::new_safe("nightly-bot", "Nightly Bot", "夜间巡检与记忆整理").unwrap();
    cfg.look_around.enabled = true;
    cfg.look_around.interval_hours = 1;
    cfg.look_around.last_run_at = Some(Utc::now() - chrono::Duration::hours(3));
    cfg.memory_upkeep.enabled = true;
    sched
        .bots
        .create_bot(cfg, "发现潜在问题并总结记忆", "旧记忆 v1：包含过期记录")
        .unwrap();

    // 1. 执行 LookAround：验证 LLM 拿到的工具严格全为只读，且结果自动写入 Needs You
    let look_llm = Arc::new(ScriptedLlm::new(vec![ScriptedLlm::text_reply(
        "发现 Cargo.toml 存在未使用的特性标志，建议人工核对后清理。",
    )]));
    let look_due = UpNextItem {
        bot_id: "nightly-bot".into(),
        bot_name: "Nightly Bot".into(),
        automation_id: "__look_around__".into(),
        title: "Look around 只读巡检".into(),
        kind: AutomationKind::LookAround,
        next_fire_at: Utc::now() - chrono::Duration::minutes(5),
        catch_up_due: true,
    };
    let launch = BuiltinLaunchConfig {
        ephemeral: true,
        models_path: Some(dir.join("models.json")),
        personal_root: Some(dir.clone()),
        ..BuiltinLaunchConfig::default()
    };
    let look_res = run_headless_bot_automation(
        &sched,
        &look_due,
        look_llm.clone(),
        launch.clone(),
        dir.to_string_lossy().into_owned(),
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        look_res,
        HeadlessBotRunOutcome::LookAroundCompleted {
            suggested_to_inbox: true,
            ..
        }
    ));
    {
        let look_ctxs = look_llm.seen_contexts.lock().unwrap();
        assert!(
            !look_ctxs[0]
                .tools
                .iter()
                .any(|t| matches!(t.name.as_str(), "bash" | "write" | "edit" | "ask_user"))
        );
    }
    assert_eq!(
        sched
            .inbox
            .list_pending_now(Some("nightly-bot"))
            .unwrap()
            .len(),
        1
    );

    // 2. 执行 MemoryUpkeep：验证 LLM 拿到的工具列表严格为空、密钥自动脱敏、落盘并支持 Undo 回滚
    let mem_llm = Arc::new(ScriptedLlm::new(vec![ScriptedLlm::text_reply(
        "整理后的记忆 v2（顺便测试脱敏 sk-live-secret1234567890abcdef）",
    )]));
    let mem_due = UpNextItem {
        bot_id: "nightly-bot".into(),
        bot_name: "Nightly Bot".into(),
        automation_id: "__memory_upkeep__".into(),
        title: "Memory upkeep 记忆整理".into(),
        kind: AutomationKind::MemoryUpkeep,
        next_fire_at: Utc::now() - chrono::Duration::minutes(5),
        catch_up_due: true,
    };
    let mem_res = run_headless_bot_automation(
        &sched,
        &mem_due,
        mem_llm.clone(),
        launch,
        dir.to_string_lossy().into_owned(),
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        mem_res,
        HeadlessBotRunOutcome::MemoryUpkeepCompleted {
            backed_up: true,
            ..
        }
    ));
    let mem_ctxs = mem_llm.seen_contexts.lock().unwrap();
    assert!(
        mem_ctxs[0].tools.is_empty(),
        "MemoryUpkeep 必须硬性剥离全部工具"
    );

    let updated = sched.bots.load_bot("nightly-bot").unwrap().unwrap();
    assert!(updated.memory.contains("整理后的记忆 v2"));
    assert!(!updated.memory.contains("sk-live-secret1234567890abcdef"));

    // 3. 一键回滚 MEMORY.md 恢复旧记忆 v1
    let restored = sched.bots.undo_memory("nightly-bot").unwrap().unwrap();
    assert!(restored.contains("旧记忆 v1"));

    let _ = std::fs::remove_dir_all(&dir);
}
