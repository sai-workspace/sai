//! 【上下文压缩】【进度回归】在完整响应返回前核验真实正文、候选切换与持久化边界。

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{mpsc, oneshot, watch};

use crate::acp::{AcpCommand, AcpEvent, CompactionProgress, CompactionReport, SessionUpdate};

use super::adapter_prompt_inspect::build_user_llm_message;
use super::ai::{
    LlmClient, LlmContext, ModelSpec, StopReason, StreamDelta, StreamFuture, StreamOptions,
};
use super::session::compaction_prompt::compile_v2_checkpoint;
use super::session::jsonl_store::JsonlSessionStore;
use super::session::{SessionEntryKind, SessionTree};
use super::tests_e2e_helpers::{recv_event, temp_workspace};
use super::tests_prefix_cache_helpers::RecordingMockLlm;
use super::{BuiltinBackend, BuiltinLaunchConfig};

struct GatedLlm(mpsc::UnboundedSender<oneshot::Sender<StopReason>>);

impl LlmClient for GatedLlm {
    /// 通过 delta_tx 发送混合增量，等待测试指定停止原因后返回完整响应，刻意不处理取消。
    fn stream<'a>(
        &'a self,
        _model: &'a ModelSpec,
        _context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        Box::pin(async move {
            let (release, outcome) = oneshot::channel();
            self.0.send(release).unwrap();
            let tx = delta_tx.expect("缺少摘要增量接收端");
            for delta in [
                StreamDelta::Thinking("内部思考".into()),
                StreamDelta::ToolCallArguments {
                    id: "call".into(),
                    chunk: "{}".into(),
                },
                StreamDelta::Text(String::new()),
                StreamDelta::Text("Build result".into()),
            ] {
                tx.send(delta).unwrap();
            }
            let stop_reason = outcome.await.unwrap();
            tx.send(StreamDelta::Text(" recorded".into())).unwrap();
            let mut reply = RecordingMockLlm::text_reply("Build result recorded");
            reply.stop_reason = stop_reason;
            reply
        })
    }
}

struct Session {
    dir: PathBuf,
    file: PathBuf,
    sid: String,
    backend: BuiltinBackend,
    events: mpsc::UnboundedReceiver<AcpEvent>,
    releases: mpsc::UnboundedReceiver<oneshot::Sender<StopReason>>,
}

impl Session {
    /// 落盘两轮历史，返回装有可暂停模型的独立会话。
    async fn load() -> Self {
        let dir = temp_workspace("compaction-progress");
        let mut tree = SessionTree::new(dir.to_string_lossy().into_owned(), None);
        for text in ["Remember the build result.", "Continue the review."] {
            tree.append(SessionEntryKind::Message {
                message: build_user_llm_message(text.into(), Vec::new()),
            });
        }
        let sid = tree.header.id.clone();
        let sessions_dir = dir.join("sessions");
        let file = JsonlSessionStore::new(sessions_dir.clone())
            .create(&tree)
            .unwrap();
        let (gate, releases) = mpsc::unbounded_channel();
        let (tx, mut events) = mpsc::unbounded_channel();
        let backend = BuiltinBackend::spawn_with_clients(
            tree.header.cwd.clone(),
            Vec::new(),
            BuiltinLaunchConfig {
                sessions_dir: Some(sessions_dir),
                memories_dir: Some(dir.join("memories")),
                personal_root: Some(dir.join("personal")),
                ..Default::default()
            },
            Arc::new(GatedLlm(gate)),
            None,
            tx,
        );
        backend.send(AcpCommand::LoadSession {
            session_id: sid.clone(),
            cwd: tree.header.cwd,
        });
        loop {
            match recv_event(&mut events).await {
                AcpEvent::Update {
                    update: SessionUpdate::AvailableCommands(_),
                    ..
                } => break,
                AcpEvent::Error(reason) => panic!("{reason}"),
                _ => {}
            }
        }
        Self {
            dir,
            file,
            sid,
            backend,
            events,
            releases,
        }
    }

    /// 发送编号为 prompt_id 的手动压缩请求，无返回值。
    fn compact(&self, prompt_id: u64) {
        self.backend.send(AcpCommand::Prompt {
            prompt_id,
            session_id: self.sid.clone(),
            text: "/compact".into(),
            images: Vec::new(),
        });
    }

    /// 取消当前会话的请求，无返回值。
    fn cancel(&self) {
        self.backend.send(AcpCommand::Cancel {
            session_id: self.sid.clone(),
        });
    }

    /// 返回本会话下一条更新，不跳过提前出现的结算或其他会话事件。
    async fn update(&mut self) -> SessionUpdate {
        match recv_event(&mut self.events).await {
            AcpEvent::Update { session_id, update } if session_id == self.sid => update,
            event => panic!("预期当前会话更新，收到 {event:?}"),
        }
    }

    /// 核对首段正文，返回候选编号和结束该响应的发送端。
    async fn preview(&mut self) -> (u64, oneshot::Sender<StopReason>) {
        let SessionUpdate::CompactionProgress {
            id,
            progress: CompactionProgress::Started,
        } = self.update().await
        else {
            panic!("缺少摘要起点");
        };
        assert!(
            matches!(self.update().await, SessionUpdate::CompactionProgress {
            id: active, progress: CompactionProgress::Text(text),
        } if active == id && text == "Build result")
        );
        (id, self.releases.try_recv().unwrap())
    }

    /// 【上下文压缩】【末段正文】核对编号 id 对应的最后一段增量，无返回值。
    async fn tail(&mut self, id: u64) {
        assert!(
            matches!(self.update().await, SessionUpdate::CompactionProgress {
            id: active, progress: CompactionProgress::Text(text),
        } if active == id && text == " recorded")
        );
    }

    /// 【上下文压缩】【手动提交】检查编号 id 对应的回执通知与取消事件有明确区分，无返回值。
    async fn manual_committed(&mut self, id: u64) {
        assert!(
            matches!(self.update().await, SessionUpdate::CompactionProgress {
            id: active, progress: CompactionProgress::ManualCommitted,
        } if active == id)
        );
    }

    /// 【上下文压缩】【预览结束】核对编号 id 对应的结束通知，无返回值。
    async fn closed(&mut self, id: u64) {
        assert!(
            matches!(self.update().await, SessionUpdate::CompactionProgress {
            id: active, progress: CompactionProgress::Finished,
        } if active == id)
        );
    }

    /// 检查编号 prompt 的请求以 reason 结算，无返回值。
    async fn finished(&mut self, prompt: u64, reason: &str) {
        assert!(
            matches!(recv_event(&mut self.events).await, AcpEvent::PromptFinished {
            prompt_id, stop_reason, ..
        } if prompt_id == prompt && stop_reason == reason)
        );
    }

    /// 重读持久化文件，返回分割线数量，同时核对回放中没有临时摘要。
    fn boundaries(&self) -> usize {
        let updates = JsonlSessionStore::load_file(&self.file)
            .unwrap()
            .replay_updates();
        assert!(
            !updates
                .iter()
                .any(|u| matches!(u, SessionUpdate::CompactionProgress { .. }))
        );
        updates
            .iter()
            .filter(|u| matches!(u, SessionUpdate::ContextCompacted))
            .count()
    }
}

impl Drop for Session {
    /// 清理本测试的隔离目录，无返回值。
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 【上下文压缩】【回放配置】核对 updates 只有一条压缩结果，且只在 details 开启时提供正文，无返回值。
fn check_compaction_replay(updates: &[SessionUpdate], details: bool) {
    let mut reports = updates.iter().filter(|update| {
        matches!(
            update,
            SessionUpdate::ContextCompacted
                | SessionUpdate::CompactionReport(_)
                | SessionUpdate::CompactionProgress { .. }
        )
    });
    if details {
        assert!(
            matches!(reports.next(), Some(SessionUpdate::CompactionReport(
            CompactionReport::Summary(body)
        )) if body == "构建通过")
        );
    } else {
        assert!(matches!(
            reports.next(),
            Some(SessionUpdate::ContextCompacted)
        ));
    }
    assert!(reports.next().is_none());
}

/// 【上下文压缩】【会话加载】验证磁盘、内存和树导航遵循相同的详情开关，无参数和返回值。
#[tokio::test]
async fn compaction_reports_follow_launch_config_on_load_and_navigation() {
    let dir = temp_workspace("compaction-replay");
    let cwd = dir.to_string_lossy().into_owned();
    let sessions = dir.join("sessions");
    for details in [false, true] {
        // 1. 【上下文压缩】【隔离记录】只在临时目录创建有原话和工具证据的检查点
        let mut tree = SessionTree::new(cwd.clone(), None);
        let session_id = tree.header.id.clone();
        let boundary = tree.append(SessionEntryKind::Compaction {
            summary: compile_v2_checkpoint(
                "构建通过",
                &[("u".into(), "用户原话".into())],
                &["工具记录".into()],
                None,
                &[],
                true,
            ),
            first_kept_entry_id: None,
            tokens_before: 2000,
            read_files: Vec::new(),
            modified_files: Vec::new(),
            incremental: false,
            archived_from_id: None,
            archived_to_id: None,
            is_snip: false,
        });
        JsonlSessionStore::new(sessions.clone())
            .create(&tree)
            .unwrap();
        let (tx, mut events) = mpsc::unbounded_channel();
        let backend = BuiltinBackend::spawn_with_clients(
            cwd.clone(),
            Vec::new(),
            BuiltinLaunchConfig {
                sessions_dir: Some(sessions.clone()),
                memories_dir: Some(dir.join("memories")),
                personal_root: Some(dir.join("personal")),
                compaction_reports: details,
                ..Default::default()
            },
            Arc::new(RecordingMockLlm::new(Vec::new())),
            None,
            tx,
        );
        // 2. 【上下文压缩】【重复加载】第一次从磁盘恢复，第二次使用已加载的内存会话
        for _ in 0..2 {
            backend.send(AcpCommand::LoadSession {
                session_id: session_id.clone(),
                cwd: cwd.clone(),
            });
            let mut updates = Vec::new();
            loop {
                match recv_event(&mut events).await {
                    AcpEvent::Update {
                        update: SessionUpdate::AvailableCommands(_),
                        ..
                    } => break,
                    AcpEvent::Update { update, .. } => updates.push(update),
                    AcpEvent::Error(reason) => panic!("{reason}"),
                    _ => {}
                }
            }
            check_compaction_replay(&updates, details);
        }
        // 3. 【上下文压缩】【导航回放】经根节点切回压缩记录，避免旧分支的内容残留
        for target in ["root", boundary.id.as_str()] {
            backend.send(AcpCommand::NavigateSessionTree {
                session_id: session_id.clone(),
                target_id: target.into(),
            });
            let AcpEvent::SessionTreeNavigated(nav) = recv_event(&mut events).await else {
                panic!("缺少导航回放事件");
            };
            if target == "root" {
                assert!(!nav.updates.iter().any(|update| matches!(
                    update,
                    SessionUpdate::ContextCompacted | SessionUpdate::CompactionReport(_)
                )));
            } else {
                check_compaction_replay(&nav.updates, details);
            }
        }
        backend.shutdown().await;
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// 验证响应结束前已收到正文，重试替换候选，成功后按原顺序提交检查点和回执。
#[tokio::test]
async fn streams_before_completion_and_restarts_after_truncation() {
    let mut session = Session::load().await;
    session.compact(1);

    // 1. 暂不释放响应，确认已转发正文且未提前结算
    let (first, release) = session.preview().await;
    assert!(matches!(
        session.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(session.boundaries(), 0);

    // 2. 截断的候选不提交，下一次请求使用独立编号
    release.send(StopReason::Length).unwrap();
    session.tail(first).await;
    let (second, release) = session.preview().await;
    assert!(second > first);
    release.send(StopReason::Stop).unwrap();
    session.tail(second).await;
    assert!(matches!(
        session.update().await,
        SessionUpdate::ContextCompacted
    ));

    // 3. 提交后的取消不能撤销检查点或吞掉回执
    session.cancel();
    assert!(matches!(
        session.update().await,
        SessionUpdate::Usage { .. }
    ));
    session.manual_committed(second).await;
    assert!(
        matches!(session.update().await, SessionUpdate::AgentMessageChunk(text)
        if text.contains("上下文压缩完成") && text.contains("Build result recorded"))
    );
    session.finished(1, "end_turn").await;
    assert_eq!(session.boundaries(), 1);
}

/// 验证紧跟命令的取消、重复请求、分支切换与流式期间取消均不产生错误提交。
#[tokio::test]
async fn cancel_closes_preview_without_committing() {
    let mut session = Session::load().await;
    session.compact(1);
    session.cancel();
    session.finished(1, "cancelled").await;

    session.compact(2);
    let (id, release) = session.preview().await;
    session.compact(3);
    assert!(matches!(
        recv_event(&mut session.events).await,
        AcpEvent::PromptRejected { prompt_id: 3, .. }
    ));
    session.backend.send(AcpCommand::NavigateSessionTree {
        session_id: session.sid.clone(),
        target_id: "root".into(),
    });
    assert!(matches!(recv_event(&mut session.events).await,
        AcpEvent::Error(text) if text.contains("当前会话正在压缩")));

    session.cancel();
    session.closed(id).await;
    session.finished(2, "cancelled").await;
    assert!(release.is_closed());
    assert_eq!(session.boundaries(), 0);
}

/// 验证重试耗尽时结束最后一个预览，只返回失败回执。
#[tokio::test]
async fn failed_candidates_leave_no_boundary() {
    let mut session = Session::load().await;
    session.compact(1);
    for attempt in 1..=3 {
        let (id, release) = session.preview().await;
        release.send(StopReason::Length).unwrap();
        session.tail(id).await;
        if attempt == 3 {
            session.closed(id).await;
        }
    }
    assert!(
        matches!(session.update().await, SessionUpdate::AgentMessageChunk(text)
        if text.contains("上下文压缩未执行"))
    );
    session.finished(1, "end_turn").await;
    assert_eq!(session.boundaries(), 0);
}

/// 验证手动压缩期间的下一轮输入不改写摘要快照，主回合在途时避免并发摘要覆盖当前预览。
#[tokio::test]
async fn concurrent_input_preserves_the_pending_checkpoint() {
    let mut session = Session::load().await;
    session.compact(1);
    let (id, release) = session.preview().await;
    let entries = JsonlSessionStore::load_file(&session.file)
        .unwrap()
        .entries
        .len();

    // 1. 主回合可正常登记，同时内核仍能响应检查分支的命令
    session.backend.send(AcpCommand::Prompt {
        prompt_id: 2,
        session_id: session.sid.clone(),
        text: "Next turn".into(),
        images: vec![],
    });
    session.backend.send(AcpCommand::InspectSessionTree {
        session_id: session.sid.clone(),
    });
    match recv_event(&mut session.events).await {
        AcpEvent::SessionTreeSnapshot(snapshot) => assert_eq!(snapshot.total_entries, entries),
        event => panic!("提前收到了下一轮事件 {event:?}"),
    }
    release.send(StopReason::Stop).unwrap();
    session.tail(id).await;
    assert!(matches!(
        session.update().await,
        SessionUpdate::ContextCompacted
    ));
    assert!(matches!(
        session.update().await,
        SessionUpdate::Usage { .. }
    ));
    session.manual_committed(id).await;
    assert!(matches!(
        session.update().await,
        SessionUpdate::AgentMessageChunk(_)
    ));
    session.finished(1, "end_turn").await;

    // 2. 新回合开始后不能再并发执行手动摘要，正常输入仍能完成
    let release = tokio::time::timeout(std::time::Duration::from_secs(5), session.releases.recv())
        .await
        .unwrap()
        .unwrap();
    session.compact(3);
    loop {
        match recv_event(&mut session.events).await {
            AcpEvent::PromptRejected { prompt_id: 3, .. } => break,
            AcpEvent::Update {
                update: SessionUpdate::CompactionProgress { .. },
                ..
            } => panic!("并发请求覆盖了预览"),
            _ => {}
        }
    }
    release.send(StopReason::Stop).unwrap();
    loop {
        if let AcpEvent::PromptFinished {
            prompt_id: 2,
            stop_reason,
            ..
        } = recv_event(&mut session.events).await
        {
            assert_eq!(stop_reason, "end_turn");
            break;
        }
    }
    assert_eq!(session.boundaries(), 1);
}

/// 验证内核关闭并丢弃挂起的请求时，已开始的预览也会结束。
#[tokio::test]
async fn shutdown_drops_pending_preview() {
    let mut session = Session::load().await;
    session.compact(1);
    let (id, release) = session.preview().await;
    session.backend.send(AcpCommand::Shutdown);
    session.closed(id).await;
    assert!(release.is_closed());
    assert_eq!(session.boundaries(), 0);
}
