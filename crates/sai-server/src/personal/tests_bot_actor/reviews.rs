//! 【个人助手】【审批回归】通过真实常驻 Bot 验证跨端裁决和重启恢复。

use super::*;
use crate::protocol::stream::ClientSessionCommand;
use sai_core::kernel::personal::{
    AutomationKind, BotPermissionMode, BotPreflightOutcome, InboxResolutionKind,
};
use sai_core::kernel::tools::bash::BashTool;

/// 【个人助手】【跨端竞争】无参数，验证重启后恢复审批卡、聊天与收件箱同时确认只执行一次。
#[tokio::test]
async fn one_approval_survives_restart_and_runs_only_once() {
    let dir = temp_bot_dir("reviews");
    let sched = make_scheduler(&dir.join("state"));
    let mut cfg = BotConfig::new_safe("chief", "Chief", "").unwrap();
    cfg.workspaces.push(dir.clone());
    let profile = sched.bots.create_bot(cfg, "", "").unwrap();
    let mut guard = sched.build_guard_for_run(&profile, AutomationKind::Routine, None, false);
    guard.task_key = "test-task".into();
    let args = serde_json::json!({"command":"echo completed >> count.txt"});
    let BotPreflightOutcome::QueuedToInbox { item_id, .. } =
        guard.preflight_tool("bot_chief", &BashTool, &args)
    else {
        panic!("应等待审批")
    };
    let launch = BuiltinLaunchConfig {
        models_path: Some(dir.join("models.json")),
        personal_root: Some(dir.clone()),
        ..BuiltinLaunchConfig::default()
    };
    for cycle in 0..3 {
        let hub = SessionHub::new(
            dir.clone(),
            Vec::new(),
            "builtin".into(),
            launch.clone(),
            Arc::new(PushQueueManager::new()),
        );
        let bot = BotSupervisor::new(
            sched.clone(),
            hub.clone(),
            Some(Arc::new(RecordingStubLlm::new(vec!["收到"]))),
            launch.clone(),
            dir.clone(),
            dir.join("manifest.json"),
            0,
        );
        let sid = bot.start_bot("chief").unwrap();
        if cycle < 2 {
            tokio::time::timeout(Duration::from_secs(4), async {
                while hub.stats().1 != 1 {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .unwrap();
            assert!(!dir.join("count.txt").exists());
        }
        if cycle == 1 {
            // 1. 收件箱与聊天使用同一个编号，重复回复不会新建第二个执行任务
            sched
                .inbox
                .resolve(&item_id, InboxResolutionKind::ApproveOnce, "inbox")
                .unwrap();
            hub.dispatch_command(
                &sid,
                ClientSessionCommand::AnswerElicitation {
                    request_id: format!("rpc_bot_review_{item_id}"),
                    action: "accept".into(),
                    content: Some(serde_json::json!({"confirm_bot_tool":true})),
                },
            )
            .unwrap();
            tokio::time::timeout(Duration::from_secs(4), async {
                while !dir.join("count.txt").exists() || hub.stats().1 > 0 {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .unwrap();
        }
        if cycle > 0 {
            // 2. 新实例至少完成一次磁盘同步，已消费的操作不能再次出现
            tokio::time::sleep(Duration::from_millis(450)).await;
            assert_eq!(
                std::fs::read_to_string(dir.join("count.txt")).unwrap(),
                "completed\n"
            );
            assert_eq!(hub.stats().1, 0);
        }
        bot.shutdown_all();
    }
    let _ = std::fs::remove_dir_all(dir);
}

struct CommandModel;

impl LlmClient for CommandModel {
    /// 【个人助手】【命令模拟】接收模型和消息上下文，每条测试消息请求一次本地命令，工具返回后结束回合。
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<tokio::sync::mpsc::UnboundedSender<StreamDelta>>,
        _cancel: tokio::sync::watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        let target = match context.messages.last() {
            Some(sai_core::kernel::ai::LlmMessage::User { content, .. }) => {
                content.iter().find_map(|c| match c {
                    ContentBlock::Text { text } if text.ends_with("rename-check") => Some("rename"),
                    ContentBlock::Text { text } if text.ends_with("local-check") => Some("local"),
                    ContentBlock::Text { text } if text.ends_with("wechat-check") => Some("wechat"),
                    ContentBlock::Text { text } if text.ends_with("guest-check") => Some("guest"),
                    _ => None,
                })
            }
            _ => None,
        };
        Box::pin(async move {
            let (block, stop_reason) = if target == Some("rename") {
                (
                    ContentBlock::ToolCall {
                        id: "self_rename".into(),
                        name: "bot_self".into(),
                        arguments: serde_json::json!({"action":"profile","name":"松鼠"}),
                        raw_arguments: None,
                    },
                    StopReason::ToolUse,
                )
            } else if let Some(file) = target {
                (
                    ContentBlock::ToolCall {
                        id: format!("call_{file}"),
                        name: "bash".into(),
                        arguments: serde_json::json!({"command":format!("cd src && printf 'hello world' | tr 'a-z' 'A-Z' > {file}")}),
                        raw_arguments: None,
                    },
                    StopReason::ToolUse,
                )
            } else {
                let text = "完成".to_owned();
                if let Some(tx) = delta_tx {
                    let _ = tx.send(StreamDelta::Text(text.clone()));
                }
                (ContentBlock::Text { text }, StopReason::Stop)
            };
            AssistantMessage {
                content: vec![block],
                api: model.api,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: LlmUsage::default(),
                stop_reason,
                error_message: None,
                timestamp: 1,
            }
        })
    }
}

/// 【个人助手】【命令来源】无参数，验证同一 Bot 外部请求仍需确认，切换到已配对客户端后允许本地组合命令。
#[tokio::test]
async fn local_prompt_runs_bash_while_guest_command_stays_pending() {
    check_command_source(BotPermissionMode::AcceptEdits, false).await;
}

/// 【个人助手】【微信权限】无参数，验证微信主人沿用两种工作模式，访客即使在允许名单内也仍需审批。
#[tokio::test]
async fn wechat_owner_runs_bash_in_workspace_and_full() {
    for mode in [
        BotPermissionMode::AcceptEdits,
        BotPermissionMode::FullAccess,
    ] {
        check_command_source(mode, true).await;
    }
}

/// 【个人助手】【命令来源】传入权限模式和是否经微信投递，验证真实文件内容与待审批数量，无返回值。
async fn check_command_source(mode: BotPermissionMode, wechat: bool) {
    let dir = temp_bot_dir("command-source");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let sched = make_scheduler(&dir.join("state"));
    let mut cfg = BotConfig::new_workspace("local", "Local", "").unwrap();
    cfg.permission_mode = mode;
    cfg.who_can_ask.push("guest".into());
    sched.bots.create_bot(cfg, "", "").unwrap();
    let launch = BuiltinLaunchConfig {
        models_path: Some(dir.join("models.json")),
        personal_root: Some(dir.join("state")),
        ..BuiltinLaunchConfig::default()
    };
    let hub = SessionHub::new(
        dir.clone(),
        Vec::new(),
        "builtin".into(),
        launch.clone(),
        Arc::new(PushQueueManager::new()),
    );
    let bot = BotSupervisor::new(
        sched.clone(),
        hub.clone(),
        Some(Arc::new(CommandModel)),
        launch,
        dir.clone(),
        dir.join("manifest.json"),
        0,
    );
    let sid = bot.start_bot("local").unwrap();
    // 1. 允许发送消息的外部用户不具备本机所有者权限
    bot.deliver_inbound(
        "local",
        BotInboundMessage {
            channel: if wechat { "wechat" } else { "external" }.into(),
            sender_id: "guest".into(),
            text: "guest-check".into(),
            dedup_key: None,
            context_token: None,
            is_local_owner: false,
        },
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while hub.stats().1 == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    // 【个人助手】【审批分离】等待审批期间没有执行事件
    assert_eq!(
        hub.inspect_live_session_detail(&sid)
            .unwrap()
            .tool_calls_count,
        0
    );
    // 2. 通过真实会话入口派发组合命令，检查文件落在工作区内且没有额外审批
    let target = if wechat {
        bot.deliver_inbound(
            "local",
            BotInboundMessage {
                channel: "wechat".into(),
                sender_id: "owner".into(),
                text: "wechat-check".into(),
                dedup_key: None,
                context_token: None,
                is_local_owner: true,
            },
        )
        .unwrap();
        dir.join("src/wechat")
    } else {
        hub.dispatch_command(
            &sid,
            ClientSessionCommand::Prompt {
                text: "local-check".into(),
                images: vec![],
                steer: false,
            },
        )
        .unwrap();
        dir.join("src/local")
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while std::fs::read_to_string(&target).unwrap_or_default() != "HELLO WORLD" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let pending = sched.inbox.list_pending_now(Some("local")).unwrap();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].detail.contains("> guest"));
    assert!(!dir.join("src/guest").exists());
    bot.shutdown_all();
    let _ = std::fs::remove_dir_all(dir);
}

/// 【个人助手】【档案审批】无参数，验证外部消息无法触发自我修改，本机聊天单次批准后同步在线名称。
#[tokio::test]
async fn owner_self_edit_resumes_after_approval_and_updates_title() {
    let dir = temp_bot_dir("self-review");
    let sched = make_scheduler(&dir.join("state"));
    let mut cfg = BotConfig::new_safe("chief", "Chief", "").unwrap();
    cfg.who_can_ask.push("guest".into());
    sched.bots.create_bot(cfg, "", "").unwrap();
    let launch = BuiltinLaunchConfig {
        models_path: Some(dir.join("models.json")),
        personal_root: Some(dir.join("state")),
        ..BuiltinLaunchConfig::default()
    };
    let hub = SessionHub::new(
        dir.clone(),
        Vec::new(),
        "builtin".into(),
        launch.clone(),
        Arc::new(PushQueueManager::new()),
    );
    let bot = BotSupervisor::new(
        sched.clone(),
        hub.clone(),
        Some(Arc::new(CommandModel)),
        launch,
        dir.clone(),
        dir.join("manifest.json"),
        0,
    );
    let sid = bot.start_bot("chief").unwrap();
    let mut replies = bot.subscribe_outbound();
    bot.deliver_inbound(
        "chief",
        BotInboundMessage {
            channel: "external".into(),
            sender_id: "guest".into(),
            text: "rename-check".into(),
            dedup_key: None,
            context_token: None,
            is_local_owner: false,
        },
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), replies.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(sched.inbox.list_pending_now(None).unwrap().is_empty());
    hub.dispatch_command(
        &sid,
        ClientSessionCommand::Prompt {
            text: "rename-check".into(),
            images: vec![],
            steer: false,
        },
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while hub.stats().1 == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let pending = sched.inbox.list_pending_now(Some("chief")).unwrap();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].detail.contains("松鼠"));
    assert_eq!(
        sched.bots.load_bot("chief").unwrap().unwrap().config.name,
        "Chief"
    );
    sched
        .inbox
        .resolve(&pending[0].id, InboxResolutionKind::ApproveOnce, "chat")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while hub.session_snapshot(&sid).unwrap().title != "Bot: 松鼠" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let cfg = sched.bots.load_bot("chief").unwrap().unwrap().config;
    assert_eq!(cfg.name, "松鼠");
    assert_eq!(cfg.id, "chief");
    assert_eq!(
        cfg.permission_mode,
        sai_core::kernel::personal::BotPermissionMode::Ask
    );
    bot.shutdown_all();
    let _ = std::fs::remove_dir_all(dir);
}

/// 【个人助手】【命令回执】无参数，验证同时批准的慢命令、快命令和未批准的操作互不影响。
#[cfg(unix)]
#[tokio::test]
async fn separate_reviews_preserve_command_and_output_when_finishing_out_of_order() {
    let dir = temp_bot_dir("review-order");
    let sched = make_scheduler(&dir.join("state"));
    let mut cfg = BotConfig::new_safe("chief", "Chief", "").unwrap();
    cfg.workspaces.push(dir.clone());
    let profile = sched.bots.create_bot(cfg, "", "").unwrap();
    let mut guard = sched.build_guard_for_run(&profile, AutomationKind::Routine, None, false);
    guard.task_key = "review-order".into();
    let request = |command: &str| {
        let args = serde_json::json!({"command": command});
        let BotPreflightOutcome::QueuedToInbox { item_id, .. } =
            guard.preflight_tool("bot_chief", &BashTool, &args)
        else {
            panic!("应等待审批");
        };
        item_id
    };
    let slow = request("sleep 1 && printf slow | tr a-z A-Z");
    let fast = request("printf fast | tr a-z A-Z");
    let pending = request("echo denied > pending");
    let launch = BuiltinLaunchConfig {
        models_path: Some(dir.join("models.json")),
        personal_root: Some(dir.join("state")),
        ..BuiltinLaunchConfig::default()
    };
    let hub = SessionHub::new(
        dir.clone(),
        Vec::new(),
        "builtin".into(),
        launch.clone(),
        Arc::new(PushQueueManager::new()),
    );
    let llm = Arc::new(RecordingStubLlm::new(vec!["收到", "收到"]));
    let bot = BotSupervisor::new(
        sched.clone(),
        hub.clone(),
        Some(llm.clone()),
        launch,
        dir.clone(),
        dir.join("manifest.json"),
        0,
    );
    let sid = bot.start_bot("chief").unwrap();
    // 1. 改变无关的子代理配额，不能导致已批准的 Bash 被错误丢弃
    let mut cfg = profile.config;
    cfg.max_concurrent_workers += 1;
    sched.bots.save_config(&mut cfg).unwrap();
    for id in [&slow, &fast] {
        sched
            .inbox
            .resolve(id, InboxResolutionKind::ApproveOnce, "chat")
            .unwrap();
    }
    // 2. 只核对每次模型调用收到的新回执，避免将历史消息误判为本次结果
    let messages = tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let messages: Vec<_> = llm
                .recorded_requests()
                .iter()
                .filter_map(|req| {
                    req.messages.iter().rev().find_map(|message| {
                        let sai_core::kernel::ai::LlmMessage::User { content, .. } = message else {
                            return None;
                        };
                        content.iter().find_map(|block| match block {
                            ContentBlock::Text { text }
                                if text.contains("<runtime-context review=") =>
                            {
                                Some(text.clone())
                            }
                            _ => None,
                        })
                    })
                })
                .collect();
            if messages.len() >= 2 {
                break messages;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(messages[0].contains(&format!("bot_exec_{fast}")) && messages[0].contains("FAST"));
    assert!(!messages[0].contains(&slow));
    assert!(messages[1].contains(&format!("bot_exec_{slow}")) && messages[1].contains("SLOW"));
    assert!(messages[1].contains("exit 0") && !messages[1].contains(&fast));
    assert_eq!(
        hub.inspect_live_session_detail(&sid)
            .unwrap()
            .tool_calls_count,
        2
    );
    assert_eq!(sched.inbox.list_pending_now(None).unwrap()[0].id, pending);
    assert!(!dir.join("pending").exists());
    bot.shutdown_all();
    let _ = std::fs::remove_dir_all(dir);
}
