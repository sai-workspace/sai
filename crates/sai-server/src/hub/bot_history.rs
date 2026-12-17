//! 【个人助手】【聊天记录】每个 Bot 一份可分页的用户可见消息，独立于模型上下文和运行日志。

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use sai_core::acp::{AcpEvent, SessionUpdate};
use sai_core::kernel::session::jsonl_store::JsonlSessionStore;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, oneshot};

use super::{SessionHub, session::LiveSessionState};
use crate::protocol::dto::TimelineItemDto;
use crate::protocol::stream::{ClientSessionCommand, ServerSessionEvent, SessionSnapshotDto};

const PAGE: usize = 50;

#[derive(Clone, Deserialize, Serialize)]
struct Record {
    timestamp: i64,
    message: TimelineItemDto,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary {
    pub bot_id: String,
    pub preview: String,
    pub received: usize,
    pub updated_at: i64,
    pub running: bool,
    pub matched: Option<String>,
}

enum WriteRequest {
    Message(Arc<Record>),
    Flush(oneshot::Sender<()>),
}

#[derive(Default)]
pub(super) struct BotHistory {
    records: Vec<Arc<Record>>,
    receipts: crate::personal::bot_mailbox::IdempotencyRing,
    received: usize,
    streaming: bool,
    writer: Option<mpsc::UnboundedSender<WriteRequest>>,
}

impl BotHistory {
    /// 【个人助手】【读取消息】接收 Bot 目录和已加载的旧记录，返回消息索引，首次使用时导入可见正文。
    fn open(dir: &Path, previous: Option<&[SessionUpdate]>) -> Result<Self> {
        let path = dir.join("messages.jsonl");
        let mut chat = Self::default();
        if path.is_file() {
            for line in BufReader::new(std::fs::File::open(&path)?).lines() {
                let line = line?;
                if line.is_empty() {
                    continue;
                }
                let mut row: Record = serde_json::from_str(&line)?;
                // 1. 【个人助手】【旧版消息】旧版仅在外层记录了毫秒时间，缺少有效记录时不补当前时间
                if let TimelineItemDto::User { sent_at_ms, .. } = &mut row.message
                    && sent_at_ms.is_none()
                    && row.timestamp > 0
                {
                    *sent_at_ms = Some(row.timestamp);
                }
                if matches!(row.message, TimelineItemDto::Assistant { .. }) {
                    chat.received += 1;
                }
                chat.records.push(Arc::new(row));
            }
        }
        if chat.records.is_empty() {
            // 1. 仅导入原有聊天正文，跳过工具、思考及内部事件
            let source = dir.join("session.jsonl");
            let loaded;
            let updates: &[SessionUpdate] = if let Some(previous) = previous {
                previous
            } else if source.is_file() {
                loaded = JsonlSessionStore::load_file(&source)?.replay_updates();
                &loaded
            } else {
                &[]
            };
            let stamp = source
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |v| v.as_millis() as i64);
            let mut mirror =
                LiveSessionState::new(String::new(), "builtin".into(), String::new(), false);
            mirror.hydrate_updates(updates);
            for row in super::bridge::project_transcript_timeline(&mirror.transcript) {
                match row {
                    TimelineItemDto::User {
                        text,
                        image_labels,
                        sent_at_ms,
                        ..
                    } => chat.user_at(text, image_labels, sent_at_ms),
                    TimelineItemDto::Assistant { text, .. } => {
                        chat.chunk(&text);
                        chat.finish();
                    }
                    _ => continue,
                }
            }
            for record in &mut chat.records {
                let row = Arc::make_mut(record);
                row.timestamp = match &row.message {
                    TimelineItemDto::User { sent_at_ms, .. } => sent_at_ms.unwrap_or(0),
                    _ => stamp,
                };
            }
            if !chat.records.is_empty() {
                let temp = dir.join(format!(
                    ".messages-{}.tmp",
                    crate::auth::mac::random_secret(6)
                ));
                let mut options = std::fs::OpenOptions::new();
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
                let mut file = options.create_new(true).write(true).open(&temp)?;
                for record in &chat.records {
                    writeln!(file, "{}", serde_json::to_string(record.as_ref())?)?;
                }
                file.sync_all()?;
                drop(file);
                std::fs::rename(temp, &path)?;
            }
        }

        // 2. 后台按投递顺序追加整条消息，磁盘操作不占用会话中枢锁
        let mut options = std::fs::OpenOptions::new();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.append(true).create(true).open(path)?;
        let (tx, mut rx) = mpsc::unbounded_channel::<WriteRequest>();
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            let mut file = tokio::fs::File::from_std(file);
            while let Some(request) = rx.recv().await {
                let record = match request {
                    WriteRequest::Message(record) => record,
                    WriteRequest::Flush(tx) => {
                        if file.sync_data().await.is_ok() {
                            let _ = tx.send(());
                        }
                        continue;
                    }
                };
                let mut bytes = serde_json::to_vec(record.as_ref()).expect("聊天记录可序列化");
                bytes.push(b'\n');
                if let Err(error) = file.write_all(&bytes).await {
                    eprintln!("【个人助手】【聊天记录】写入失败 {error}");
                    break;
                }
                if let Err(error) = file.flush().await {
                    eprintln!("【个人助手】【聊天记录】刷新失败 {error}");
                    break;
                }
            }
        });
        chat.writer = Some(tx);
        Ok(chat)
    }

    /// 【个人助手】【保存消息】无参数，把最新一条完整消息投递给写入队列。
    fn persist_last(&self) {
        if let (Some(tx), Some(row)) = (&self.writer, self.records.last())
            && tx.send(WriteRequest::Message(row.clone())).is_err()
        {
            eprintln!("【个人助手】【聊天记录】写入队列已关闭");
        }
    }

    /// 【个人助手】【用户消息】接收原始文本和图片标签，分配连续编号并提交，无返回值。
    pub(super) fn user(&mut self, text: String, image_labels: Vec<String>) {
        self.user_at(
            text,
            image_labels,
            Some(chrono::Utc::now().timestamp_millis()),
        );
    }

    /// 【个人助手】【历史消息】接收正文、图片和原始时间，迁移记录时保留已知时间，无返回值。
    fn user_at(&mut self, text: String, image_labels: Vec<String>, sent_at_ms: Option<i64>) {
        self.finish();
        let id = self.records.len() as u64 + 1;
        self.records.push(Arc::new(Record {
            timestamp: sent_at_ms.unwrap_or(0),
            message: TimelineItemDto::User {
                sent_at_ms,
                id,
                text,
                image_labels,
            },
        }));
        self.persist_last();
    }

    /// 【个人助手】【流式正文】追加片段 text，仅首个片段分配消息编号。
    fn chunk(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.streaming
            && let Some(Record {
                message: TimelineItemDto::Assistant { text: body, .. },
                ..
            }) = self.records.last_mut().map(Arc::make_mut)
        {
            body.push_str(text);
            return;
        }
        self.streaming = true;
        self.received += 1;
        let id = self.records.len() as u64 + 1;
        self.records.push(Arc::new(Record {
            timestamp: chrono::Utc::now().timestamp_millis(),
            message: TimelineItemDto::Assistant {
                id,
                text: text.into(),
                done_line: None,
                metrics: None,
            },
        }));
    }

    /// 【个人助手】【结束消息】无参数，提交正在生成的正文，重复完成事件不会重复写入。
    pub(super) fn finish(&mut self) {
        if std::mem::take(&mut self.streaming) {
            self.persist_last();
        }
    }

    /// 【个人助手】【接收事件】由内核事件 event 推进正文，内部状态与工具输出不进入历史。
    pub(super) fn observe(&mut self, event: &AcpEvent) {
        match event {
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(text),
                ..
            } => self.chunk(text),
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCall { .. }
                    | SessionUpdate::AgentThoughtChunk(_)
                    | SessionUpdate::Plan(_),
                ..
            }
            | AcpEvent::PromptFinished { .. }
            | AcpEvent::Error(_)
            | AcpEvent::PromptRejected { .. }
            | AcpEvent::Disconnected(_) => self.finish(),
            _ => {}
        }
    }

    /// 【个人助手】【历史分页】接收排他的消息编号 before，返回按时间正序排列的上一页。
    fn page(&self, before: Option<usize>) -> Vec<TimelineItemDto> {
        let end = before.map_or(self.records.len(), |id| {
            id.saturating_sub(1).min(self.records.len())
        });
        self.records[end.saturating_sub(PAGE)..end]
            .iter()
            .map(|row| row.message.clone())
            .collect()
    }
}

/// 【个人助手】【摘要】接收一条消息，返回可见文本，省略运行过程。
fn body(record: &Record) -> &str {
    match &record.message {
        TimelineItemDto::User { text, .. } | TimelineItemDto::Assistant { text, .. } => text,
        _ => "",
    }
}

impl SessionHub {
    /// 【个人助手】【消息重试】接收 Bot 键、配对设备、消息编号和指令，返回投递结果。同一网关内跨连接去重。
    pub(crate) fn dispatch_chat(
        &self,
        sid: &str,
        device: &str,
        message_id: Option<String>,
        command: ClientSessionCommand,
    ) -> Result<()> {
        let mut guard = self.inner.lock().expect("会话锁中毒");
        let sender = guard
            .bot_sinks
            .get(sid)
            .filter(|s| !s.is_closed())
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("机器人已离线，消息未发送"))?;
        let history = guard
            .bot_history
            .get_mut(sid)
            .ok_or_else(|| anyhow::anyhow!("联系人不存在"))?;
        // 1. 【个人助手】【消息重试】同一把锁保护查询、投递和登记，避免不同连接同时入队
        let receipt = if matches!(command, ClientSessionCommand::Prompt { .. })
            && let Some(id) = message_id
        {
            anyhow::ensure!(
                id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()),
                "消息编号无效"
            );
            let key = format!("{device}:{id}");
            if history.receipts.contains(&key) {
                return Ok(());
            }
            Some(key)
        } else {
            None
        };
        // 2. 【个人助手】【消息重试】只在成功入队后登记，发送失败仍可使用原编号重试
        sender
            .send(command)
            .map_err(|_| anyhow::anyhow!("机器人已离线，消息未发送"))?;
        if let Some(key) = receipt {
            history.receipts.check_and_insert(Some(&key));
        }
        Ok(())
    }

    /// 【个人助手】【加载历史】接收固定会话键、Bot 目录及可选回放数据，只初始化一次，返回加载结果。
    pub(crate) fn load_bot_history(
        &self,
        sid: &str,
        dir: &Path,
        prior: Option<&[SessionUpdate]>,
    ) -> Result<()> {
        if self
            .inner
            .lock()
            .expect("会话锁中毒")
            .bot_history
            .contains_key(sid)
        {
            return Ok(());
        }
        let _loading = self.history_load.lock().expect("消息加载锁中毒");
        if !self
            .inner
            .lock()
            .expect("会话锁中毒")
            .bot_history
            .contains_key(sid)
        {
            let history = BotHistory::open(dir, prior)?;
            self.inner
                .lock()
                .expect("会话锁中毒")
                .bot_history
                .insert(sid.into(), history);
        }
        Ok(())
    }

    /// 【个人助手】【联系人摘要】按 Bot 编号和搜索词返回最近消息、累计回复数及当前运行状态。
    pub(crate) fn bot_summary(&self, bot_id: String, query: &str) -> Option<Summary> {
        let sid = super::bot_hooks::bot_session_key(&bot_id);
        let guard = self.inner.lock().ok()?;
        let chat = guard.bot_history.get(&sid)?;
        // 1. 在锁内只复制记录引用，长历史的全文搜索不能阻塞任何 Bot 的实时收发
        let last = chat.records.last().cloned();
        let received = chat.received;
        let running = guard.sessions.get(&sid).is_some_and(|s| s.running);
        let search = (!query.is_empty()).then(|| chat.records.clone());
        drop(guard);
        let matched = search.and_then(|rows| {
            rows.iter()
                .rev()
                .find(|row| body(row).to_lowercase().contains(query))
                .map(|row| body(row).chars().take(120).collect())
        });
        Some(Summary {
            bot_id,
            preview: last
                .as_ref()
                .map_or_else(String::new, |row| body(row).chars().take(160).collect()),
            updated_at: last.map_or(0, |row| row.timestamp),
            received,
            running,
            matched,
        })
    }

    /// 【个人助手】【关闭网关】无参数，等待各联系人的已提交消息落盘，调用方限制总等待时间。
    pub(crate) async fn flush_bot_history(&self) {
        let pending = {
            let mut guard = self.inner.lock().expect("会话锁中毒");
            guard
                .bot_history
                .values_mut()
                .filter_map(|chat| {
                    chat.finish();
                    let (tx, rx) = oneshot::channel();
                    chat.writer.as_ref()?.send(WriteRequest::Flush(tx)).ok()?;
                    Some(rx)
                })
                .collect::<Vec<_>>()
        };
        if futures_util::future::join_all(pending)
            .await
            .iter()
            .any(Result::is_err)
        {
            eprintln!("【个人助手】【关闭网关】部分聊天记录未完成写入");
        }
    }

    /// 【个人助手】【聊天历史】接收固定会话键和分页游标，返回该联系人的历史消息。
    pub(crate) fn bot_page(
        &self,
        sid: &str,
        before: Option<usize>,
    ) -> Option<Vec<TimelineItemDto>> {
        Some(self.inner.lock().ok()?.bot_history.get(sid)?.page(before))
    }

    /// 【个人助手】【订阅聊天】按会话键原子截取最近消息并订阅增量，普通客户端继续使用完整执行记录。
    pub(crate) fn subscribe_bot_chat(
        &self,
        sid: &str,
    ) -> Option<(SessionSnapshotDto, broadcast::Receiver<ServerSessionEvent>)> {
        let guard = self.inner.lock().ok()?;
        let session = guard.sessions.get(sid)?;
        let timeline = guard.bot_history.get(sid)?.page(None);
        Some((
            session.snapshot_with_timeline(timeline),
            session.subscribe(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【个人助手】【消息重试】无参数，验证离线重发、同设备去重和跨设备消息隔离。
    #[test]
    fn retry_only_skips_delivered_prompts_from_the_same_device() {
        let hub = SessionHub::new(
            std::env::temp_dir(),
            vec![],
            "builtin".into(),
            Default::default(),
            Arc::new(crate::push::PushQueueManager::new()),
        );
        let sid = "bot_test";
        let send = |device: &str, id: &str| {
            hub.dispatch_chat(
                sid,
                device,
                Some(id.into()),
                ClientSessionCommand::Prompt {
                    text: "测试".into(),
                    images: vec![],
                    steer: false,
                },
            )
        };
        let id = "0123456789abcdef0123456789abcdef";
        assert!(send("a", id).is_err());
        let (tx, mut rx) = mpsc::unbounded_channel();
        {
            let mut guard = hub.inner.lock().unwrap();
            guard.bot_history.insert(sid.into(), BotHistory::default());
            guard.bot_sinks.insert(sid.into(), tx);
        }
        assert!(send("a", "invalid").is_err());
        send("a", id).unwrap();
        send("a", id).unwrap();
        send("b", id).unwrap();
        assert_eq!(rx.len(), 2);
        rx.close();
        assert!(send("b", &"b".repeat(32)).is_err());
    }

    /// 【个人助手】【聊天分页】无参数，验证连续消息、回复合并、重复完成和历史游标边界。
    #[test]
    fn pages_are_stable_across_new_replies() {
        let mut history = BotHistory::default();
        for n in 0..52 {
            history.user(n.to_string(), vec![]);
        }
        history.chunk("第");
        history.chunk("一条");
        history.finish();
        history.finish();
        assert_eq!(history.received, 1);
        assert_eq!(history.page(None).len(), 50);
        assert_eq!(history.page(Some(4)).len(), 3);
        assert_eq!(body(history.records.last().unwrap()), "第一条");
        assert!(history.page(Some(1)).is_empty());
    }

    /// 【个人助手】【消息恢复】无参数，验证旧记录只迁移一次，历史不随模型上下文重建。
    #[tokio::test]
    async fn restores_visible_history_without_model_session() {
        let dir = std::env::temp_dir().join(format!(
            "bot-history-{}",
            crate::auth::mac::random_secret(8)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let old = [
            SessionUpdate::UserMessageChunk {
                sent_at_ms: Some(1700000000000),
                text: "之前的输入".into(),
                images: vec![],
            },
            SessionUpdate::AgentThoughtChunk("内部思考".into()),
            SessionUpdate::AgentMessageChunk("之前的回复".into()),
        ];
        let mut chat = BotHistory::open(&dir, Some(&old)).unwrap();
        assert_eq!(chat.records.len(), 2);
        chat.user("下一条".into(), vec![]);
        chat.chunk("你好");
        chat.finish();
        drop(chat);
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while std::fs::read_to_string(dir.join("messages.jsonl"))
                .unwrap()
                .lines()
                .count()
                != 4
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let restored = BotHistory::open(&dir, Some(&old)).unwrap();
        assert_eq!(restored.received, 2);
        assert_eq!(restored.records.len(), 4);
        assert!(matches!(
            restored.page(None)[0],
            TimelineItemDto::User {
                sent_at_ms: Some(1700000000000),
                ..
            }
        ));
        assert_eq!(body(&restored.records[2]), "下一条");
        drop(restored);
        let _ = std::fs::remove_dir_all(dir);
    }
}
