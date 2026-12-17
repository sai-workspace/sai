//! 【个人助手】【回合交接】串行启动模型回合，停止期间保留后续消息，主循环继续接收控制指令。

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::{JoinError, JoinHandle};
use tokio::time::Instant;

use crate::hub::bridge::convert_client_images;
use sai_core::acp::{AcpEvent, SessionUpdate, ToolImage};
use sai_core::kernel::agent::loop_runner::run_agent_turn;
use sai_core::kernel::agent::{ActiveTurnHandle, QueuedPromptEntry, TurnQueues};
use sai_core::kernel::build_user_llm_message;
use sai_core::kernel::personal::format_active_workers_ledger;

use super::bot_actor::{BotInboundMessage, BotOutboundEvent};
use super::bot_actor_loop::BotActorLoopState;
use crate::protocol::stream::ClientImagePayload;

enum Input {
    User(BotInboundMessage, Vec<ClientImagePayload>),
    ReviewReceipt(String),
    AsyncReply(String),
}

struct RunningTurn {
    task: JoinHandle<()>,
    cancel: watch::Sender<bool>,
    stop_by: Option<Instant>,
}

#[derive(Default)]
pub(super) struct BotTurns {
    current: Option<RunningTurn>,
    pending: VecDeque<Input>,
    next_prompt_id: u64,
}

impl BotTurns {
    /// 【个人助手】【回合收件】向 queues 投递 entry，异步任务回报使用内部编号并保留真人插话信号。
    fn enqueue(
        queues: &TurnQueues,
        mut entry: QueuedPromptEntry,
        async_reply: bool,
        from_user: bool,
    ) {
        if async_reply {
            entry.prompt_id = 0;
        }
        if async_reply || from_user {
            queues.push_steer(entry);
        } else {
            queues.push_follow_up(entry);
        }
    }

    /// 【个人助手】【停止回合】无参数，直接通知当前任务，无需等待会话锁，重复停止不延长收尾时间。
    pub(super) fn stop(&mut self) {
        if let Some(turn) = self.current.as_mut()
            && turn.stop_by.is_none()
        {
            turn.stop_by = Some(Instant::now() + Duration::from_secs(2));
            let _ = turn.cancel.send(true);
        }
    }

    /// 【个人助手】【回合收尾】无参数，返回任务退出结果。等待可随时让出给主循环，不重置停止期限。
    pub(super) async fn finished(&mut self) -> Result<(), JoinError> {
        let Some(turn) = self.current.as_mut() else {
            return std::future::pending().await;
        };
        let task = &mut turn.task;
        if let Some(deadline) = turn.stop_by {
            match tokio::time::timeout_at(deadline, &mut *task).await {
                Ok(result) => return result,
                Err(_) => task.abort(),
            }
        }
        task.await
    }
}

impl BotActorLoopState {
    /// 【个人助手】【恢复投递】接收上一轮退出结果，清理异常句柄后按到达顺序处理暂存输入。
    pub(super) async fn resume_after_turn(&mut self, result: Result<(), JoinError>) {
        self.turns.current = None;
        if let Err(error) = result {
            self.session.lock().await.active_turn = None;
            self.pending_elicitations
                .cancel_all_in_hub(&self.hub, &self.session_id);
            let reason = if error.is_cancelled() {
                "已终止未及时响应停止指令的回合"
            } else {
                "本轮执行异常，已恢复接收消息"
            };
            let _ = self.runtime.event_tx.send(AcpEvent::Error(reason.into()));
        }
        for input in std::mem::take(&mut self.turns.pending) {
            self.dispatch_input(input).await;
        }
    }

    /// 【个人助手】【用户输入】接收渠道消息，使用空附件列表投递到当前 Bot。
    pub(super) async fn dispatch_user_message(&mut self, msg: BotInboundMessage) {
        self.dispatch_user_message_with_images(msg, Vec::new())
            .await;
    }

    /// 【个人助手】【图文输入】接收消息与图片，在当前回合插话或开启下一轮。
    pub(super) async fn dispatch_user_message_with_images(
        &mut self,
        msg: BotInboundMessage,
        images: Vec<ClientImagePayload>,
    ) {
        self.dispatch_input(Input::User(msg, images)).await;
    }

    /// 【个人助手】【审批回执】接收已核对归属的审批结果 text，在当前回合结束后处理。
    pub(super) async fn dispatch_review_receipt(&mut self, text: String) {
        self.dispatch_input(Input::ReviewReceipt(text)).await;
    }

    /// 【个人助手】【后台回报】将子任务或托管任务结果 text 交给现有权限检查并唤醒可接收回合。
    pub(super) async fn dispatch_async_reply(&mut self, text: String) {
        self.dispatch_input(Input::AsyncReply(text)).await;
    }

    /// 【个人助手】【准备输入】接收消息、图片和忙碌状态，返回附带任务状态的模型输入。
    fn prepare_user(
        &self,
        msg: BotInboundMessage,
        images: &[ClientImagePayload],
        busy: bool,
    ) -> String {
        self.update_reply_route(&msg.channel, &msg.sender_id, msg.context_token.clone());
        let workers = self
            .worker_bridge
            .list_worker_summaries(Some(&self.session_id));
        let live_sessions: Vec<_> = self
            .worker_bridge
            .list_live_sessions()
            .into_iter()
            .filter(|s| s.session_id != self.session_id)
            .collect();
        let mut ledger_xml = format_active_workers_ledger(&workers, &live_sessions);
        // 【个人助手】【审批同步】只向所有者提供当前工作区仍待处理的审批编号
        if msg.is_local_owner
            && let Some(ids) = self.reviews.pending_ids()
        {
            let mut pending = self.worker_review_ids();
            if !ids.is_empty() {
                pending.push(ids);
            }
            if !pending.is_empty() || msg.text.contains("审批") || msg.text.contains("ny-") {
                let ids = pending.join(", ");
                ledger_xml.push_str(&format!(
                    "\n<pending-bot-reviews>{ids}</pending-bot-reviews>"
                ));
            }
        }
        let full_prompt = if ledger_xml.is_empty() {
            msg.text.clone()
        } else {
            format!("{ledger_xml}\n\n{}", msg.text)
        };
        // 1. 【个人助手】【消息同步】与模型输出共用同一事件队列，确保旧回合结束先于下一条输入
        let labels = images
            .iter()
            .map(|img| ToolImage {
                path: None,
                mime_type: Some(img.mime_type.clone()),
                base64_data: None,
            })
            .collect();
        let _ = self.runtime.event_tx.send(AcpEvent::Update {
            session_id: self.session_id.clone(),
            update: SessionUpdate::UserMessageChunk {
                sent_at_ms: Some(chrono::Utc::now().timestamp_millis()),
                text: msg.text,
                images: labels,
            },
        });
        if busy {
            let _ = self.outbound_tx.send(BotOutboundEvent::InstantAck {
                bot_id: self.profile.config.id.clone(),
                channel: msg.channel,
                recipient: msg.sender_id,
                context_token: msg.context_token,
                text: format!(
                    "[Bot:{}] 收到，已实时插话同步到当前处理中，不会阻塞。",
                    self.profile.config.id
                ),
            });
        }
        full_prompt
    }

    /// 【个人助手】【回合调度】接收用户或后台输入，只向仍能消费消息的回合投递，结束期间按顺序暂存。
    async fn dispatch_input(&mut self, input: Input) {
        // 1. 等待旧回合释放独占权时不阻塞事件循环
        if self
            .turns
            .current
            .as_ref()
            .is_some_and(|turn| turn.stop_by.is_some())
        {
            self.turns.pending.push_back(input);
            return;
        }
        // 1. 【个人助手】【投递复核】防抖和排队期间可能撤销授权，执行前再按最新档案核对
        if let Input::User(msg, _) = &input
            && ((!msg.is_local_owner && !self.refresh_access().await)
                || !self.profile.config.enabled
                || (msg.channel == "wechat" && !self.profile.config.preferences.wechat_enabled)
                || !self
                    .profile
                    .config
                    .allows_requester(&msg.sender_id, msg.is_local_owner))
        {
            let _ = self.runtime.event_tx.send(AcpEvent::Error(
                "Bot 已停用、档案不可用或消息授权已撤销".into(),
            ));
            return;
        }
        let mut guard = self.session.lock().await;
        if self.turns.current.is_some() && guard.active_turn.is_none() {
            self.turns.pending.push_back(input);
            return;
        }
        // 【个人助手】【任务授权】每条独立用户输入都使用新编号，既有待批操作仍可按原编号授权
        let idle = guard.active_turn.is_none();
        if let Some(bound) = guard.bot_guard.as_mut() {
            let owner_request = matches!(&input, Input::User(msg, _)
                if msg.is_local_owner && matches!(msg.channel.as_str(),
                    "attach" | "local" | "tui" | "winc" | "mobile" | "wechat"));
            // 【个人助手】【权限隔离】不同权限的输入分回合执行，避免访客或后台通知借用主人权限
            if !idle && bound.owner_request != owner_request {
                self.turns.pending.push_back(input);
                return;
            }
            if matches!(&input, Input::User(..)) {
                let access = Arc::make_mut(bound);
                access.task_key = crate::auth::mac::random_secret(16);
                access.owner_request = owner_request;
            } else if idle {
                // 后台唤醒不借用上一个用户的直接执行权限
                let access = Arc::make_mut(bound);
                access.owner_request = false;
                if access.task_key.is_empty() {
                    access.task_key = crate::auth::mac::random_secret(16);
                }
            }
        }
        // 2. 在会话锁内选择插话或新回合，防止旧队列在检查后被移除
        let async_reply = matches!(&input, Input::AsyncReply(_));
        let (text, images, from_user) = match input {
            Input::ReviewReceipt(text) | Input::AsyncReply(text) => (text, Vec::new(), false),
            Input::User(msg, images) => (
                self.prepare_user(msg, &images, guard.active_turn.is_some()),
                images,
                true,
            ),
        };
        self.turns.next_prompt_id = self.turns.next_prompt_id.wrapping_add(1).max(1);
        let prompt_id = self.turns.next_prompt_id;
        // 3. 【个人助手】【图文输入】与普通会话共用同一组装逻辑，正文在前，图片按原顺序附加
        let entry = QueuedPromptEntry {
            prompt_id,
            message: build_user_llm_message(text, convert_client_images(images)),
        };

        if let Some(turn) = &guard.active_turn {
            BotTurns::enqueue(&turn.queues, entry, async_reply, from_user);
        } else {
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let queues = Arc::new(TurnQueues::default());
            guard.active_turn = Some(ActiveTurnHandle {
                cancel_tx: cancel_tx.clone(),
                queues: Arc::clone(&queues),
            });
            drop(guard);
            // 【个人助手】【绑定文件通道】系统唤醒或非微信回合不得沿用之前的接收人
            let mut rt = self.runtime.clone();
            let enabled = self.route_slot.lock().is_ok_and(|mut route| {
                route.files_enabled =
                    from_user && route.channel == "wechat" && !route.recipient.trim().is_empty();
                route.files_enabled
            });
            if !enabled {
                rt.im_runtime = None;
            }
            let sess = Arc::clone(&self.session);
            self.turns.current = Some(RunningTurn {
                task: tokio::spawn(run_agent_turn(rt, sess, entry, queues, cancel_rx)),
                cancel: cancel_tx,
                stop_by: None,
            });
        }
    }

    /// 【个人助手】【切换会话】更新回复通道 `channel`、接收人 `recipient` 和上下文 `context_token`，无返回值。
    pub(super) fn update_reply_route(
        &self,
        channel: &str,
        recipient: &str,
        context_token: Option<String>,
    ) {
        if let Ok(mut guard) = self.route_slot.lock() {
            // 【个人助手】【切换会话】跨会话插话仅更新文本路由，文件发送需等新回合重新绑定
            if guard.files_enabled && (guard.channel != channel || guard.recipient != recipient) {
                guard.files_enabled = false;
                self.pending_elicitations
                    .cancel_file_confirmation(&self.hub, &self.session_id);
            }
            guard.channel = channel.to_owned();
            guard.recipient = recipient.to_owned();
            guard.context_token = context_token;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【个人助手】【回报时机】验证后台完成通知不触发用户插话并进入下一请求。
    #[test]
    fn async_reply_reaches_next_request_without_interrupting_approval() {
        let queues = TurnQueues::default();
        let signal = queues.subscribe_user_steer();
        let entry = |prompt_id, text: &str| QueuedPromptEntry {
            prompt_id,
            message: build_user_llm_message(text.into(), Vec::new()),
        };
        BotTurns::enqueue(&queues, entry(1, "审批回执"), false, false);
        BotTurns::enqueue(&queues, entry(2, "搜索完成"), true, false);
        BotTurns::enqueue(&queues, entry(3, "子任务完成"), true, false);
        BotTurns::enqueue(&queues, entry(4, "命令完成"), true, false);
        assert!(!signal.has_changed().unwrap());
        assert!(!queues.has_pending_user_steer());
        let replies = queues.drain_steering();
        assert_eq!(replies.len(), 3);
        assert!(replies.iter().all(|reply| reply.prompt_id == 0));
        let receipts = queues.drain_follow_up();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].prompt_id, 1);
        BotTurns::enqueue(&queues, entry(5, "用户插话"), false, true);
        assert!(signal.has_changed().unwrap());
        assert_eq!(queues.drain_steering()[0].prompt_id, 5);
    }

    /// 【个人助手】【停止超时】无参数，模拟忽略取消信号的异步操作，验证截止期限和强制结束。
    #[tokio::test]
    async fn stop_does_not_prolong_a_stuck_turn() {
        let (cancel, rx) = watch::channel(false);
        let mut turns = BotTurns {
            current: Some(RunningTurn {
                cancel,
                task: tokio::spawn(std::future::pending::<()>()),
                stop_by: None,
            }),
            ..Default::default()
        };
        turns.stop();
        assert!(*rx.borrow());
        turns.current.as_mut().unwrap().stop_by = Some(Instant::now());
        turns.stop();
        let result = tokio::time::timeout(Duration::from_secs(1), turns.finished())
            .await
            .unwrap();
        assert!(result.unwrap_err().is_cancelled());
    }
}
