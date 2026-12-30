//! 【Personal Agent】【单元测试】覆盖 Bot-as-a-Folder 存储与记忆 Undo、OpenClaw/Hermes
//! 安全导入与密钥脱敏、策略引擎与不可逆硬门禁、Egress 出站域名白名单、`Needs You` 收件箱
//! 以及 `Up Next` 调度与唤醒补跑计算。

use std::path::PathBuf;

use chrono::{Duration, TimeZone, Utc};

use crate::kernel::tools::ToolRisk;

use super::*;

fn temp_test_dir(tag: &str) -> PathBuf {
    let mut bytes = [0u8; 4];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    let dir = std::env::temp_dir().join(format!("sai-personal-{tag}-{}", hex::encode(bytes)));
    std::fs::create_dir_all(&dir).expect("创建临时测试目录");
    dir
}

#[test]
fn bot_store_defaults_to_ask_and_supports_memory_backup_undo() {
    let root = temp_test_dir("bot-store");
    let store = BotStore::new(root.clone());

    // 1. 新建 Bot 默认必须为 Ask 权限，绝不默认 FullAccess
    let cfg = BotConfig::new_safe("Scout_1", "Scout", "排查回归与夜间巡检").unwrap();
    assert_eq!(cfg.id, "scout_1");
    assert_eq!(cfg.permission_mode, BotPermissionMode::Ask);
    assert!(cfg.egress.enabled);
    assert!(cfg.allows_requester("anyone", true));
    assert!(!cfg.allows_requester("stranger", false));

    let created = store.create_bot(cfg, "", "# Initial memory\n- v1").unwrap();
    assert!(created.dir.join("bot.json").is_file());
    assert!(created.dir.join("SOUL.md").is_file());
    assert!(created.dir.join("MEMORY.md").is_file());
    assert!(created.dir.join("skills").is_dir());

    // 2. 更新 MEMORY.md 生成时间戳备份，并可通过 undo_memory 一键恢复
    let backup = store
        .update_memory_with_backup("scout_1", "# Updated memory\n- v2", 5)
        .unwrap();
    assert!(backup.is_some());
    assert_eq!(store.list_memory_backups("scout_1").unwrap().len(), 1);
    assert_eq!(
        store.load_bot("scout_1").unwrap().unwrap().memory,
        "# Updated memory\n- v2"
    );

    let restored = store.undo_memory("scout_1").unwrap().expect("应存在备份");
    assert_eq!(restored, "# Initial memory\n- v1");
    assert_eq!(
        store.load_bot("scout_1").unwrap().unwrap().memory,
        "# Initial memory\n- v1"
    );
    assert!(store.list_memory_backups("scout_1").unwrap().is_empty());

    // 3. 路径穿越 ID 必须被拦截
    assert!(sanitize_bot_id("../escape").is_err());
    assert!(sanitize_bot_id("bad/name").is_err());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn bot_import_skips_sensitive_files_and_redacts_inline_secrets() {
    let root = temp_test_dir("bot-import");
    let src = root.join("openclaw-src");
    std::fs::create_dir_all(src.join("skills")).unwrap();

    std::fs::write(
        src.join("SOUL.md"),
        "I am Scout. Never leak sk-ant-1234567890abcdef123456.",
    )
    .unwrap();
    std::fs::write(
        src.join("MEMORY.md"),
        "GitHub PAT was ghp_abcdefghijklmnopqrstuvwxyz123456 in old log.",
    )
    .unwrap();
    std::fs::write(src.join(".env"), "OPENAI_API_KEY=sk-proj-secret1234567890").unwrap();
    std::fs::write(
        src.join("credentials.json"),
        "{\"token\":\"xoxb-1234567890123456\"}",
    )
    .unwrap();
    std::fs::write(src.join("id_ed25519"), "PRIVATE KEY").unwrap();
    std::fs::write(
        src.join("skills").join("triage.md"),
        "# Triage\nCheck CI logs without token gho_1234567890abcdefghij.",
    )
    .unwrap();

    let plan = plan_bot_import(&src, "imported-scout", Some("Imported Scout")).unwrap();
    assert_eq!(plan.source_kind, ImportSourceKind::OpenClaw);
    assert_eq!(plan.skipped_sensitive_files.len(), 3);
    assert_eq!(plan.skill_files.len(), 1);
    assert!(plan.redacted_secret_count >= 2);
    assert!(!plan.soul_preview.contains("sk-ant-123456"));
    assert!(!plan.memory_preview.contains("ghp_abcdef"));

    let store = BotStore::new(root.join("bots"));
    let imported = execute_bot_import(&store, &plan).unwrap();
    assert_eq!(imported.config.permission_mode, BotPermissionMode::Ask);
    let copied_skill = std::fs::read_to_string(imported.dir.join("skills/triage.md")).unwrap();
    assert!(copied_skill.contains(secrets::REDACTED_MARKER));
    assert!(!copied_skill.contains("gho_123456"));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn policy_engine_enforces_run_profiles_irreversible_gates_and_egress() {
    let now = Utc::now();
    let engine = PolicyEngine {
        mode: BotPermissionMode::FullAccess,
        rules: vec![PolicyRule {
            id: "deny-prod-db".into(),
            tool_pattern: "bash".into(),
            target_contains: Some("drop table".into()),
            action: PolicyAction::Deny,
            reason: "禁止删表".into(),
        }],
        grants: Vec::new(),
        egress: EgressPolicy::default(),
    };

    // 1. LookAroundReadOnly 强制拒绝写工具，即便 Bot 模式为 FullAccess
    let look_write = engine.evaluate(&ToolCheckRequest {
        tool_name: "write",
        risk: ToolRisk::Write,
        target_summary: "src/lib.rs",
        outbound_url: None,
        run_profile: BotRunProfile::LookAroundReadOnly,
        session_id: Some("s1"),
        routine_id: None,
        now,
    });
    assert!(matches!(look_write, PolicyDecision::Deny { .. }));

    // 2. LookAroundReadOnly 允许只读搜索工具
    let look_read = engine.evaluate(&ToolCheckRequest {
        tool_name: "read",
        risk: ToolRisk::Read,
        target_summary: "Cargo.toml",
        outbound_url: None,
        run_profile: BotRunProfile::LookAroundReadOnly,
        session_id: Some("s1"),
        routine_id: None,
        now,
    });
    assert_eq!(look_read, PolicyDecision::Allow);

    // 3. MemoryUpkeepToolFree 强制拒绝所有工具（含 Read）
    let upkeep_read = engine.evaluate(&ToolCheckRequest {
        tool_name: "read",
        risk: ToolRisk::Read,
        target_summary: "MEMORY.md",
        outbound_url: None,
        run_profile: BotRunProfile::MemoryUpkeepToolFree,
        session_id: Some("s1"),
        routine_id: None,
        now,
    });
    assert!(matches!(upkeep_read, PolicyDecision::Deny { .. }));

    // 4. FullAccess 下执行 `git push` 或 `rm -rf` 仍受不可逆动作硬门禁拦截
    let push_res = engine.evaluate(&ToolCheckRequest {
        tool_name: "bash",
        risk: ToolRisk::Execute,
        target_summary: "git push origin main",
        outbound_url: None,
        run_profile: BotRunProfile::Interactive,
        session_id: Some("s1"),
        routine_id: None,
        now,
    });
    assert!(matches!(
        push_res,
        PolicyDecision::RequireApproval {
            irreversible: Some(IrreversibleAction::GitPush),
            ..
        }
    ));

    let rm_res = engine.evaluate(&ToolCheckRequest {
        tool_name: "bash",
        risk: ToolRisk::Execute,
        target_summary: "rm -rf /tmp/demo",
        outbound_url: None,
        run_profile: BotRunProfile::Interactive,
        session_id: Some("s1"),
        routine_id: None,
        now,
    });
    assert!(matches!(
        rm_res,
        PolicyDecision::RequireApproval {
            irreversible: Some(IrreversibleAction::Delete),
            ..
        }
    ));

    // 5. Egress 防火墙放行白名单域名，拦截未知外部域名进审批
    let ok_egress = engine.evaluate(&ToolCheckRequest {
        tool_name: "web_fetch",
        risk: ToolRisk::Read,
        target_summary: "https://api.github.com/repos/a/b",
        outbound_url: Some("https://api.github.com/repos/a/b"),
        run_profile: BotRunProfile::Interactive,
        session_id: Some("s1"),
        routine_id: None,
        now,
    });
    assert_eq!(ok_egress, PolicyDecision::Allow);

    let unknown_egress = engine.evaluate(&ToolCheckRequest {
        tool_name: "web_fetch",
        risk: ToolRisk::Read,
        target_summary: "https://evil-exfil.example.net/steal",
        outbound_url: Some("https://evil-exfil.example.net/steal"),
        run_profile: BotRunProfile::Interactive,
        session_id: Some("s1"),
        routine_id: None,
        now,
    });
    assert!(matches!(
        unknown_egress,
        PolicyDecision::RequireApproval { .. }
    ));

    // 6. 高风险动作不复用限时授权，授权有效期内也需要逐次确认
    let mut granted_engine = engine;
    granted_engine.grants.push(ScopedGrant {
        id: "g1".into(),
        tool_pattern: "bash".into(),
        target_contains: Some("git push".into()),
        scope: GrantScope::TimeBounded {
            expires_at: now + Duration::minutes(10),
        },
        granted_at: now,
    });
    let allowed = granted_engine.evaluate(&ToolCheckRequest {
        tool_name: "bash",
        risk: ToolRisk::Execute,
        target_summary: "git push origin feat",
        outbound_url: None,
        run_profile: BotRunProfile::Interactive,
        session_id: Some("s1"),
        routine_id: None,
        now: now + Duration::minutes(5),
    });
    assert!(matches!(allowed, PolicyDecision::RequireApproval { .. }));

    let expired = granted_engine.evaluate(&ToolCheckRequest {
        tool_name: "bash",
        risk: ToolRisk::Execute,
        target_summary: "git push origin feat",
        outbound_url: None,
        run_profile: BotRunProfile::Interactive,
        session_id: Some("s1"),
        routine_id: None,
        now: now + Duration::minutes(15),
    });
    assert!(matches!(expired, PolicyDecision::RequireApproval { .. }));
}

#[test]
fn secrets_broker_isolates_scopes_and_redacts_registered_values() {
    let root = temp_test_dir("secrets");
    let broker = SecretsBroker::new(root.join("secrets.vault.json"));

    broker
        .set_secret("global", "SHARED_KEY", "super-secret-value-9988")
        .unwrap();
    broker
        .set_secret("bot:scout", "BOT_KEY", "scout-only-token-7766")
        .unwrap();

    let resolved = broker.resolve_for_bot("scout").unwrap();
    assert_eq!(
        resolved.get("SHARED_KEY").map(String::as_str),
        Some("super-secret-value-9988")
    );
    assert_eq!(
        resolved.get("BOT_KEY").map(String::as_str),
        Some("scout-only-token-7766")
    );
    assert_eq!(broker.list_keys("bot:scout").unwrap(), vec!["BOT_KEY"]);

    let clean = broker
        .redact_output("curl -H 'Auth: scout-only-token-7766' && key=sk-proj-1234567890abcdef");
    assert!(!clean.contains("scout-only-token-7766"));
    assert!(!clean.contains("sk-proj-123456"));
    assert_eq!(clean.matches(secrets::REDACTED_MARKER).count(), 2);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn inbox_store_enqueues_expires_and_resolves_needs_you_items() {
    let root = temp_test_dir("inbox");
    let store = InboxStore::new(root.join("inbox.json"));
    let now = Utc::now();

    let item = store
        .enqueue(NeedsYouItem {
            id: String::new(),
            bot_id: "scout".into(),
            bot_name: "Scout".into(),
            session_id: Some("sess-1".into()),
            routine_id: Some("ci-watch".into()),
            title: "e2e/cart.spec 连续失败两次，是否启动修复 Worker？".into(),
            detail: "已定位到 Safari pointerdown 事件丢失".into(),
            payload: NeedsYouKind::Question {
                options: vec![
                    InboxOption {
                        id: "start".into(),
                        label: "启动修复 Worker".into(),
                        primary: true,
                    },
                    InboxOption {
                        id: "later".into(),
                        label: "暂不处理".into(),
                        primary: false,
                    },
                ],
            },
            status: NeedsYouStatus::Pending,
            created_at: now,
            expires_at: Some(now + Duration::hours(12)),
            resolution: None,
        })
        .unwrap();

    assert!(item.id.starts_with("ny-"));
    assert_eq!(store.list_pending(Some("scout"), now).unwrap().len(), 1);

    let resolved = store
        .resolve(
            &item.id,
            InboxResolutionKind::Answer {
                option_id: Some("start".into()),
                text: "启动修复 Worker".into(),
            },
            "winc",
        )
        .unwrap();
    assert_eq!(resolved.status, NeedsYouStatus::Resolved);
    assert!(store.list_pending(Some("scout"), now).unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn automations_compute_up_next_and_wake_catch_up_cleanly() {
    // 2026-12-12 是周六，用于验证 weekdays_only 跳过周末
    let sat_morning = Utc.with_ymd_and_hms(2026, 12, 12, 8, 0, 0).unwrap();
    let weekday_spec = ScheduleSpec::DailyAt {
        hour: 9,
        minute: 0,
        weekdays_only: true,
    };
    let next_weekday = compute_next_fire(&weekday_spec, None, sat_morning).unwrap();
    assert_eq!(
        next_weekday,
        Utc.with_ymd_and_hms(2026, 12, 14, 9, 0, 0).unwrap()
    );

    // 模拟电脑睡眠错过凌晨 3:00 的 Memory upkeep，在 08:00 唤醒时应标记 catch_up_due
    let mon_morning = Utc.with_ymd_and_hms(2026, 12, 14, 8, 0, 0).unwrap();
    let upkeep = MemoryUpkeepConfig {
        enabled: true,
        hour_utc: 3,
        catch_up_on_wake: true,
        last_run_at: Some(Utc.with_ymd_and_hms(2026, 12, 13, 3, 5, 0).unwrap()),
    };
    let look = LookAroundConfig {
        enabled: true,
        interval_hours: 4,
        enabled_at: None,
        weekdays_only: true,
        last_run_at: None,
    };
    let up_next = list_up_next(
        &[BotScheduleInput {
            bot_id: "scout",
            bot_name: "Scout",
            enabled: true,
            automations: &[],
            look_around: &look,
            memory_upkeep: &upkeep,
        }],
        mon_morning,
    );
    assert_eq!(up_next.len(), 2);
    assert_eq!(up_next[0].automation_id, "__memory_upkeep__");
    assert!(up_next[0].catch_up_due);
    assert_eq!(
        up_next[0].kind.forced_run_profile(),
        BotRunProfile::MemoryUpkeepToolFree
    );
    assert_eq!(up_next[1].automation_id, "__look_around__");
    assert_eq!(
        up_next[1].kind.forced_run_profile(),
        BotRunProfile::LookAroundReadOnly
    );
}

/// 【个人助手】【调度回归】无参数，验证首次巡检不会推迟，关闭补做时仍能准点整理且只触发一次。
#[test]
fn first_inspection_and_upkeep_keep_their_scheduled_time() {
    let friday = Utc.with_ymd_and_hms(2026, 12, 11, 22, 0, 0).unwrap();
    let monday = Utc.with_ymd_and_hms(2026, 12, 14, 0, 0, 0).unwrap();
    let look = LookAroundConfig {
        enabled: true,
        enabled_at: Some(friday),
        ..Default::default()
    };
    let mut upkeep = MemoryUpkeepConfig {
        catch_up_on_wake: false,
        ..Default::default()
    };
    let plans = |now, upkeep: &MemoryUpkeepConfig| {
        list_up_next(
            &[BotScheduleInput {
                bot_id: "watch",
                bot_name: "Watch",
                enabled: true,
                automations: &[],
                look_around: &look,
                memory_upkeep: upkeep,
            }],
            now,
        )
    };
    for now in [friday, friday + chrono::Duration::days(1), monday] {
        let plan = plans(now, &upkeep);
        let first = plan
            .iter()
            .find(|p| p.kind == AutomationKind::LookAround)
            .unwrap();
        assert_eq!(first.next_fire_at, monday);
    }
    let tick = monday + chrono::Duration::seconds(3 * 3600 + 25);
    let item = |when, settings: &MemoryUpkeepConfig| {
        plans(when, settings)
            .into_iter()
            .find(|p| p.kind == AutomationKind::MemoryUpkeep)
            .unwrap()
    };
    assert_eq!(
        item(tick, &upkeep).next_fire_at,
        monday + chrono::Duration::hours(3)
    );
    assert!(
        item(tick + chrono::Duration::hours(1), &upkeep).next_fire_at
            > tick + chrono::Duration::hours(1)
    );
    upkeep.last_run_at = Some(tick);
    assert!(item(tick, &upkeep).next_fire_at > tick);
}
