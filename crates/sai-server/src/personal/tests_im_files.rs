//! 【个人助手】【文件外发测试】仅使用模拟模型、本地临时目录和内存出站队列。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamFuture, StreamOptions,
};
use sai_core::kernel::personal::{BotConfig, BotPermissionMode};
use sai_core::kernel::tools::im::ImFileKind;
use tokio::sync::{broadcast, mpsc, watch};

use super::PersonalDaemonService;
use super::bot_actor::{BotInboundMessage, BotOutboundEvent};
use super::supervisor::BotSupervisor;
use crate::hub::SessionHub;
use crate::push::PushQueueManager;

struct FileModel;

impl LlmClient for FileModel {
    /// 根据 `context` 中的工具结果和 `model` 元数据生成一次文件调用或回执，通过 `delta_tx` 输出回复。
    /// 测试无需生成选项 `_options` 和取消信号 `_cancel`，返回模拟模型响应。
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        Box::pin(async move {
            let result = context.messages.iter().find_map(|message| match message {
                LlmMessage::ToolResult { is_error, .. } => Some(*is_error),
                _ => None,
            });
            let (block, stop_reason) = if let Some(error) = result {
                let text = if error { "未发送" } else { "已入队" }.to_owned();
                if let Some(tx) = delta_tx {
                    let _ = tx.send(StreamDelta::Text(text.clone()));
                }
                (ContentBlock::Text { text }, StopReason::Stop)
            } else {
                (
                    ContentBlock::ToolCall {
                        id: "file-1".into(),
                        name: "send_file".into(),
                        arguments: serde_json::json!({"path":"report.pdf","caption":"报告","kind":"file"}),
                        raw_arguments: None,
                    },
                    StopReason::ToolUse,
                )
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

struct FileBot {
    dir: PathBuf,
    supervisor: Arc<BotSupervisor>,
    events: broadcast::Receiver<BotOutboundEvent>,
}

impl FileBot {
    /// 在隔离目录中以权限模式 `mode` 启动测试 Bot，返回持有事件订阅的夹具。
    fn start(mode: BotPermissionMode) -> Self {
        // 1. 【个人助手】【文件外发测试】准备临时工作目录和 Bot 配置
        let dir = std::env::temp_dir().join(format!("sai-im-test-{}", rand::random::<u64>()));
        let service = PersonalDaemonService::with_root(dir.clone());
        let mut config = BotConfig::new_safe("files", "文件助手", "").unwrap();
        config.permission_mode = mode;
        service.scheduler.bots.create_bot(config, "", "").unwrap();
        let launch = BuiltinLaunchConfig {
            models_path: Some(dir.join("models.json")),
            personal_root: Some(dir.clone()),
            ..Default::default()
        };

        // 2. 【个人助手】【文件外发测试】使用内存订阅替代微信守护进程
        let hub = SessionHub::new(
            dir.clone(),
            Vec::new(),
            "builtin".into(),
            launch.clone(),
            Arc::new(PushQueueManager::new()),
        );
        let supervisor = BotSupervisor::new(
            service.scheduler,
            hub,
            Some(Arc::new(FileModel)),
            launch,
            dir.clone(),
            dir.join("manifest.json"),
            0,
        );
        let events = supervisor.subscribe_outbound();
        supervisor.start_bot("files").unwrap();
        Self {
            dir,
            supervisor,
            events,
        }
    }

    /// 模拟 `channel` 通道上的 `sender` 发来 `text`，投递失败则测试失败。
    fn inbound(&self, channel: &str, sender: &str, text: &str) {
        self.supervisor
            .deliver_inbound(
                "files",
                BotInboundMessage {
                    channel: channel.into(),
                    sender_id: sender.into(),
                    context_token: Some("test-context".into()),
                    text: text.into(),
                    dedup_key: None,
                    is_local_owner: true,
                },
            )
            .unwrap();
    }

    /// 等待并返回下一条事件，超时则测试失败。
    async fn next(&mut self) -> BotOutboundEvent {
        tokio::time::timeout(Duration::from_secs(5), self.events.recv())
            .await
            .unwrap()
            .unwrap()
    }
}

impl Drop for FileBot {
    /// 停止测试 Bot 并清理临时目录，无返回值。
    fn drop(&mut self) {
        self.supervisor.shutdown_all();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 验证完整权限仍需明确确认，并且文件事件准确携带当前会话信息。
#[tokio::test]
async fn send_file_requires_confirmation_and_binds_current_conversation() {
    let mut bot = FileBot::start(BotPermissionMode::FullAccess);
    std::fs::write(bot.dir.join("report.pdf"), b"test").unwrap();
    bot.inbound("wechat", "owner", "发报告");
    assert!(
        matches!(bot.next().await, BotOutboundEvent::Reply {text, ..} if text.contains("report.pdf") && text.contains("报告"))
    );
    bot.inbound("wechat", "owner", "同意");
    let event = bot.next().await;
    let wire = serde_json::to_value(&event).unwrap();
    assert_eq!(wire["kind"], "file");
    assert_eq!(wire["media_kind"], "file");
    let BotOutboundEvent::File {
        bot_id,
        channel,
        recipient,
        context_token,
        path,
        caption,
        kind,
    } = serde_json::from_value(wire).unwrap()
    else {
        panic!("确认后应收到文件事件");
    };
    assert_eq!(bot_id, "files");
    assert_eq!(channel, "wechat");
    assert_eq!(recipient, "owner");
    assert_eq!(context_token.as_deref(), Some("test-context"));
    assert_eq!(path, bot.dir.join("report.pdf"));
    assert_eq!(caption.as_deref(), Some("报告"));
    assert_eq!(kind, ImFileKind::File);
    assert!(matches!(bot.next().await, BotOutboundEvent::Reply {text,..} if text == "已入队"));
}

/// 验证拒绝、缺失文件、非微信与只读回合均不会产生文件事件。
#[tokio::test]
async fn send_file_fails_closed_without_route_permission_or_file() {
    for (mode, channel, answer) in [
        (BotPermissionMode::Ask, "wechat", Some("拒绝")),
        (BotPermissionMode::Ask, "wechat", Some("同意")),
        (BotPermissionMode::Ask, "attach", None),
        (BotPermissionMode::ReadOnly, "wechat", None),
    ] {
        let mut bot = FileBot::start(mode);
        if answer != Some("同意") {
            std::fs::write(bot.dir.join("report.pdf"), b"test").unwrap();
        }
        bot.inbound(channel, "owner", "发报告");
        if let Some(answer) = answer {
            assert!(
                matches!(bot.next().await, BotOutboundEvent::Reply {text, ..} if text.contains("report.pdf"))
            );
            bot.inbound(channel, "owner", answer);
        }
        assert!(matches!(bot.next().await, BotOutboundEvent::Reply {text,..} if text == "未发送"));
    }
}

/// 验证其他微信会话的肯定答复不能批准原会话外发，也不能接收原会话的文件。
#[tokio::test]
async fn send_file_cancels_pending_confirmation_on_recipient_change() {
    let mut bot = FileBot::start(BotPermissionMode::Ask);
    std::fs::write(bot.dir.join("report.pdf"), b"test").unwrap();
    bot.inbound("wechat", "owner", "发报告");
    assert!(
        matches!(bot.next().await, BotOutboundEvent::Reply {text, ..} if text.contains("report.pdf"))
    );
    bot.inbound("wechat", "another", "同意");
    let event = bot.next().await;
    let reply = if matches!(event, BotOutboundEvent::InstantAck { .. }) {
        bot.next().await
    } else {
        event
    };
    assert!(matches!(reply, BotOutboundEvent::Reply {text, ..} if text == "未发送"));
}
