//! 【个人助手】【回合交接】停止和新输入连续入队时，新的指令必须进入下一轮。

use super::*;
use crate::protocol::stream::{ClientSessionCommand, ServerSessionEvent};
use sai_core::kernel::personal::BotRoleMode;
use tokio::sync::Notify;

#[derive(Default)]
struct PausedFirstReply {
    started: Notify,
    received: Mutex<Vec<LlmContext>>,
}

impl LlmClient for PausedFirstReply {
    /// 【个人助手】【模拟回复】记录上下文，首次请求保持挂起，下一次请求返回固定正文。
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<tokio::sync::mpsc::UnboundedSender<StreamDelta>>,
        _cancel: tokio::sync::watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        let mut seen = self.received.lock().unwrap();
        seen.push(context.clone());
        if seen.len() == 1 {
            self.started.notify_one();
            return Box::pin(std::future::pending());
        }
        Box::pin(async move {
            let text = "下一条已处理".to_owned();
            delta_tx
                .unwrap()
                .send(StreamDelta::Text(text.clone()))
                .unwrap();
            AssistantMessage {
                content: vec![ContentBlock::Text { text }],
                api: model.api,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: LlmUsage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 2,
            }
        })
    }
}

/// 【个人助手】【回合交接】无参数，验证直接执行与协调器模式均能在连续停止后处理新消息。
#[tokio::test]
async fn rapid_stop_and_send_do_not_drop_or_duplicate_messages() {
    for role in [BotRoleMode::Coordinator, BotRoleMode::Direct] {
        let dir = temp_bot_dir("rapid-stop");
        let sched = make_scheduler(&dir);
        let mut cfg = BotConfig::new_safe("chief", "Chief", "").unwrap();
        cfg.role_mode = role;
        sched.bots.create_bot(cfg, "", "").unwrap();
        let launch = BuiltinLaunchConfig {
            models_path: Some(dir.join("models.json")),
            personal_root: Some(dir.clone()),
            ..Default::default()
        };
        let model = Arc::new(PausedFirstReply::default());
        let hub = SessionHub::new(
            dir.clone(),
            vec![],
            "builtin".into(),
            launch.clone(),
            Arc::new(PushQueueManager::new()),
        );
        let supervisor = BotSupervisor::new(
            sched,
            hub.clone(),
            Some(model.clone()),
            launch,
            dir.clone(),
            dir.join("manifest.json"),
            0,
        );
        supervisor.start_auto_bots();
        let sid = "bot_chief";
        let mut events = hub.subscribe_session_events(sid).unwrap();
        let send = |text: &str| {
            hub.dispatch_command(
                sid,
                ClientSessionCommand::Prompt {
                    text: text.into(),
                    images: vec![],
                    steer: false,
                },
            )
            .unwrap();
        };
        // 1. 确认旧回合正在等待模型，连续投递停止和两条新输入，中间不让出执行权
        send("本轮请停止");
        tokio::time::timeout(Duration::from_secs(3), model.started.notified())
            .await
            .unwrap();
        hub.dispatch_command(sid, ClientSessionCommand::Cancel)
            .unwrap();
        send("第二条新消息");
        send("第三条新消息");
        // 2. 所有客户端应先收到上一轮结束事件，再收到新消息和回复
        let mut received = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match events.recv().await.unwrap() {
                    ServerSessionEvent::UserMessage { text, .. } => received.push(text),
                    ServerSessionEvent::PromptFinished { stop_reason, .. }
                        if stop_reason == "cancelled" =>
                    {
                        received.push("停止".into())
                    }
                    ServerSessionEvent::AgentMessageChunk { text } if text == "下一条已处理" =>
                    {
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("停止后的新消息未得到回复");
        assert_eq!(
            received,
            ["本轮请停止", "停止", "第二条新消息", "第三条新消息"]
        );
        let requests = model.received.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[1].tools.iter().any(|t| t.name == "bash"));
        let input = serde_json::to_string(&requests[1].messages).unwrap();
        for text in ["第二条新消息", "第三条新消息"] {
            assert_eq!(input.matches(text).count(), 1);
        }
        drop(requests);
        supervisor.shutdown_all();
        let _ = std::fs::remove_dir_all(dir);
    }
}
