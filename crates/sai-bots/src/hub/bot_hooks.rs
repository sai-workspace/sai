//! 【远程网关】【常驻 Bot 与脱离 Worker 会话挂接】在 `SessionHub` 中为常驻 `BotActor`
//! 提供单一真源镜像通道（`/ws/v1/sessions/bot:<id>` 多端同屏投影），并承接从 `WorkerRuntime`
//! 零拷贝脱离的独立会话注册与活跃会话发现。

/// 【个人助手】【异步审批】持久化请求不阻塞当前会话的输入或执行状态。
pub(crate) const BOT_REVIEW_PREFIX: &str = "rpc_bot_review_";

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::mpsc;

use sai_core::acp::{AcpEvent, ConfigOption, PermissionRequest, SessionUpdate};
use sai_core::kernel::personal::coordinator::plan_progress;
use sai_core::transcript::{EntryKind, Transcript};
use sai_core::worker::LiveSessionBrief;
use sai_core::worker::runtime::DetachedWorkerTransfer;

use crate::protocol::stream::ClientSessionCommand;

use super::SessionHub;
use super::session::LiveSessionState;

/// 构造常驻 Personal Bot 在 `SessionHub` 中的规范会话键（`bot_<bot_id>`，严格兼容 URL 与跨平台安全标识）。
///
/// 参数:
/// - `bot_id`: 规范化后的 Bot 标识
///
/// 返回:
/// - 固定会话键 `bot_<bot_id>`
pub fn bot_session_key(bot_id: &str) -> String {
    format!("bot_{}", bot_id.trim())
}

/// 在线会话细粒度活动态与上下文摘要（用于已纳管 Worker 状态投影）。
#[derive(Debug, Clone)]
pub struct LiveSessionDetail {
    pub activity: String,
    pub model: Option<String>,
    pub latest_reply: Option<String>,
    pub progress: Option<String>,
    pub latest_user_prompt: Option<String>,
    pub pending_permission_id: Option<String>,
    pub tool_calls_count: usize,
}

/// 在线会话完整只读快照（用于将已纳管 `wa-*` 会话的真实对话流同步至 GUI 子视图）。
#[derive(Debug, Clone)]
pub struct LiveSessionTranscriptSnapshot {
    pub detail: LiveSessionDetail,
    pub running: bool,
    pub pending_permission: Option<PermissionRequest>,
    pub config_options: Vec<ConfigOption>,
    pub transcript: Transcript,
}

impl SessionHub {
    /// 【常驻 Bot】【登记在线主会话】将 `BotActor` 绑定为 `SessionHub` 中的实时会话，
    /// 使 WeChat、TUI、Winc 与手机端全部投影同一上下文与事件流。
    ///
    /// 参数:
    /// - `session_id`: 规范 Bot 会话键（`bot_<id>`）
    /// - `bot_name`: Bot 显示名称
    /// - `cwd`: Bot 工作区路径
    /// - `model`: 当前生效模型名称
    /// - `cmd_tx`: 发往 `BotActor` 信箱的控制指令通道
    ///
    /// 返回登记结果，拒绝覆盖其他宿主或尚未注销的旧实例。
    pub(crate) fn register_bot_session(
        &self,
        session_id: String,
        bot_name: String,
        cwd: String,
        model: Option<String>,
        cmd_tx: mpsc::UnboundedSender<ClientSessionCommand>,
    ) -> anyhow::Result<()> {
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        anyhow::ensure!(
            !guard.bot_sinks.contains_key(&session_id)
                && !guard.detached_backends.contains_key(&session_id)
                && !guard
                    .sessions
                    .get(&session_id)
                    .is_some_and(|s| s.desktop_attached),
            "会话编号已由其他实例使用"
        );
        let entry = guard.sessions.entry(session_id.clone()).or_insert_with(|| {
            LiveSessionState::new(session_id.clone(), "builtin".into(), cwd.clone(), false)
        });
        entry.title = format!("Bot: {bot_name}");
        entry.cwd = cwd;
        if model.is_some() {
            entry.current_model = model;
        }
        guard.bot_sinks.insert(session_id, cmd_tx);
        Ok(())
    }

    /// 【常驻 Bot】【水合持久化历史与配置】在 `BotActor` 启动读取既有 `bots/<id>/session.jsonl` 后，
    /// 将历史时间线、模型/思考配置项与上下文窗口占用同步至 `SessionHub`，保证 TUI/Winc 附着即见完整历史。
    ///
    /// 参数:
    /// - `session_id`: 规范 Bot 会话键（`bot_<id>`）
    /// - `updates`: 持久化会话树回放出的历史 `SessionUpdate` 序列
    /// - `config_options`: 当前可用模型/思考/模式配置项
    /// - `current_mode`: 当前执行模式
    /// - `current_model`: 当前激活模型名称
    /// - `context_used`: 估算已用上下文 token
    /// - `context_window`: 模型上下文窗口大小
    #[allow(clippy::too_many_arguments)]
    pub fn hydrate_bot_session_state(
        &self,
        session_id: &str,
        updates: &[SessionUpdate],
        config_options: Vec<ConfigOption>,
        current_mode: Option<String>,
        current_model: Option<String>,
        context_used: u64,
        context_window: u64,
    ) {
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        let Some(sess) = guard.sessions.get_mut(session_id) else {
            return;
        };
        if sess.transcript.entries.is_empty() && !updates.is_empty() {
            sess.hydrate_updates(updates);
        }
        if !config_options.is_empty() {
            sess.config_options = config_options;
        }
        if current_mode.is_some() {
            sess.current_mode = current_mode;
        }
        if current_model.is_some() {
            sess.current_model = current_model;
        }
        if context_used > 0 {
            sess.transcript.context_used = context_used;
        }
        if context_window > 0 {
            sess.transcript.context_window = context_window;
        }
    }

    /// 【常驻 Bot】【注销在线主会话指令入口】停用 Bot 时摘除控制通道，保留会话镜像供回看。
    ///
    /// 参数:
    /// - `session_id`: 规范 Bot 会话键
    pub(crate) fn unregister_bot_session(&self, session_id: &str) {
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        guard.bot_sinks.remove(session_id);
        if let Some(chat) = guard.bot_history.get_mut(session_id) {
            chat.finish();
        }
        if let Some(sess) = guard.sessions.get_mut(session_id) {
            sess.running = false;
            // 【个人助手】【停止清理】仅保留历史，不把上一代助手的确认表单交给下次启动
            while let Some((id, _)) = sess.pending_elicitations.last() {
                sess.take_elicitation(&id.clone());
            }
            while let Some((id, _)) = sess.pending_permissions.last() {
                sess.take_permission(&id.clone());
            }
        }
    }

    /// 【常驻 Bot】【同步入站用户消息】确保来自微信、定时唤醒或任意客户端的输入实时同步至所有订阅端。
    ///
    /// 参数:
    /// - `session_id`: 规范 Bot 会话键
    /// - `text`: 用户消息文本
    /// - `image_labels`: 可选图片标签列表
    pub fn ingest_bot_user_prompt(
        &self,
        session_id: &str,
        text: String,
        image_labels: Vec<String>,
    ) {
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        if let Some(sess) = guard.sessions.get_mut(session_id) {
            sess.record_user_prompt(text.clone(), image_labels.clone());
            if let Some(chat) = guard.bot_history.get_mut(session_id) {
                chat.user(text, image_labels);
            }
        }
    }

    /// 【常驻 Bot】【镜像内核事件】把 `BotActor` 产出的 `AcpEvent` 投影到 `LiveSessionState` 并广播。
    ///
    /// 参数:
    /// - `session_id`: 规范 Bot 会话键
    /// - `event`: 收到的 `AcpEvent`
    pub fn ingest_bot_event(&self, session_id: &str, event: &AcpEvent) {
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        if let Some(chat) = guard.bot_history.get_mut(session_id) {
            chat.observe(event);
        }
        if let Some(sess) = guard.sessions.get_mut(session_id) {
            sess.apply_acp_event(event);
        }
    }

    /// 【会话发现】【列出在线会话摘要】供 `WorkerRpcRequest::Sessions` 与协调器活账本使用。
    ///
    /// 参数:
    /// - `adopted_map`: 当前已被纳管为 Worker 的映射（`session_id -> worker_id`）
    ///
    /// 返回:
    /// - 当前所有在线活跃会话的 [`LiveSessionBrief`] 列表（含运行中、待输入、待审批与外部 ACP 会话）
    pub fn list_live_session_briefs(
        &self,
        adopted_map: &HashMap<String, String>,
    ) -> Vec<LiveSessionBrief> {
        let guard = self.inner.lock().expect("SessionHub 锁中毒");
        let mut out: Vec<LiveSessionBrief> = guard
            .sessions
            .values()
            .map(|s| {
                let source = if guard.bot_sinks.contains_key(&s.session_id) {
                    "bot".to_owned()
                } else if let Some(kind) = &s.host_kind {
                    kind.clone()
                } else if s.desktop_attached {
                    "desktop".to_owned()
                } else if guard.detached_backends.contains_key(&s.session_id) {
                    "detached_worker".to_owned()
                } else {
                    "managed".to_owned()
                };
                let worker_id = adopted_map.get(&s.session_id).cloned();
                LiveSessionBrief {
                    session_id: s.session_id.clone(),
                    backend: s.backend.clone(),
                    cwd: s.cwd.clone(),
                    title: s.title.clone(),
                    running: s.running,
                    activity: s.activity_label().to_owned(),
                    pending_decisions: s.pending_decision_count(),
                    model: s.current_model.clone(),
                    source,
                    is_worker: worker_id.is_some(),
                    worker_id,
                }
            })
            .collect();
        out.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        out
    }

    /// 【Worker -> Session】【镜像已脱离 Worker 的后续事件】保证脱离编排后的后端进程仍实时推送至 `SessionHub`。
    ///
    /// 参数:
    /// - `session_id`: 脱离后注册的独立会话 ID
    /// - `event`: 底层后端持续产出的 `AcpEvent`
    pub fn ingest_detached_worker_event(&self, session_id: &str, event: &AcpEvent) {
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        if let Some(sess) = guard.sessions.get_mut(session_id) {
            sess.apply_acp_event(event);
        }
    }

    /// 【Worker -> Session】【接管已脱离的 Worker】保留其 `Transcript`、工作区（含 Worktree）
    /// 与底层 `BackendHandle`，将其注册为 `SessionHub` 中可独立对话的普通会话。
    ///
    /// 参数:
    /// - `self`: `Arc<SessionHub>`
    /// - `transfer`: `WorkerRuntime` 移交的完整脱离现场
    ///
    /// 返回:
    /// - 注册完成的独立会话 ID
    pub fn register_detached_worker_session(
        self: &Arc<Self>,
        transfer: DetachedWorkerTransfer,
    ) -> String {
        let sid = transfer
            .session_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("detached-{}", transfer.worker_id));
        let eff_cwd = transfer
            .worktree_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| transfer.cwd.clone());

        let mut live = LiveSessionState::new(
            sid.clone(),
            transfer.backend.clone(),
            eff_cwd.clone(),
            false,
        );
        live.title = match transfer.worktree_branch.as_deref() {
            Some(branch) => format!("{} ({branch})", transfer.name),
            None => transfer.name.clone(),
        };
        live.parent_session_id = transfer.parent_session_id;
        live.transcript = transfer.transcript;
        live.transcript.session_id = Some(sid.clone());

        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        let pb = std::path::PathBuf::from(&eff_cwd);
        if !guard.workspaces.contains(&pb) {
            guard.workspaces.push(pb);
        }
        guard.sessions.insert(sid.clone(), live);
        if let Some(handle) = transfer.handle {
            guard.detached_backends.insert(sid.clone(), handle);
        }
        sid
    }

    /// 检查指定会话当前是否在线且记录其关键元数据（供 `attach` 校验使用）。
    ///
    /// 参数:
    /// - `session_id`: 目标会话 ID
    ///
    /// 返回:
    /// - `Some((backend, cwd, title, running, is_bot))`
    pub fn inspect_live_session(
        &self,
        session_id: &str,
    ) -> Option<(String, String, String, bool, bool)> {
        let guard = self.inner.lock().expect("SessionHub 锁中毒");
        let sess = guard.sessions.get(session_id)?;
        let is_bot = guard.bot_sinks.contains_key(session_id);
        Some((
            sess.backend.clone(),
            sess.cwd.clone(),
            sess.title.clone(),
            sess.running,
            is_bot,
        ))
    }

    /// 检查指定在线会话的细粒度活动状态、模型与最近一条助手回复（供已纳管 Worker 状态投影使用）。
    ///
    /// 参数:
    /// - `session_id`: 目标会话 ID
    ///
    /// 返回:
    /// - 在线时返回 `Some(LiveSessionDetail)`
    pub fn inspect_live_session_detail(&self, session_id: &str) -> Option<LiveSessionDetail> {
        let guard = self.inner.lock().expect("SessionHub 锁中毒");
        let sess = guard.sessions.get(session_id)?;
        let pending_permission_id = sess
            .pending_permissions
            .last()
            .map(|(req_id, _)| req_id.clone());
        let tool_calls_count = sess
            .transcript
            .entries
            .iter()
            .filter(|e| matches!(e.kind, EntryKind::Tool { .. }))
            .count();
        Some(LiveSessionDetail {
            activity: sess.activity_label().to_owned(),
            model: sess.current_model.clone(),
            latest_reply: sess.latest_reply_text(),
            progress: plan_progress(&sess.transcript.latest_plan),
            latest_user_prompt: sess.latest_user_prompt_text(),
            pending_permission_id,
            tool_calls_count,
        })
    }

    /// 导出指定在线会话的完整只读对话流与挂起审批快照（供 `UnifiedWorkerBridge` 投影已纳管 `wa-*` Worker）。
    pub fn snapshot_live_session_transcript(
        &self,
        session_id: &str,
    ) -> Option<LiveSessionTranscriptSnapshot> {
        let guard = self.inner.lock().expect("SessionHub 锁中毒");
        let sess = guard.sessions.get(session_id)?;
        let pending_permission = sess.pending_permissions.last().map(|(_, req)| req.clone());
        let pending_permission_id = sess
            .pending_permissions
            .last()
            .map(|(req_id, _)| req_id.clone());
        let tool_calls_count = sess
            .transcript
            .entries
            .iter()
            .filter(|e| matches!(e.kind, EntryKind::Tool { .. }))
            .count();
        Some(LiveSessionTranscriptSnapshot {
            detail: LiveSessionDetail {
                activity: sess.activity_label().to_owned(),
                model: sess.current_model.clone(),
                latest_reply: sess.latest_reply_text(),
                progress: plan_progress(&sess.transcript.latest_plan),
                latest_user_prompt: sess.latest_user_prompt_text(),
                pending_permission_id,
                tool_calls_count,
            },
            running: sess.running,
            pending_permission,
            config_options: sess.config_options.clone(),
            transcript: sess.transcript.clone(),
        })
    }

    /// 订阅指定在线会话的事件广播通道（供已纳管普通会话回传完工信号给父 Bot）。
    pub fn subscribe_session_events(
        &self,
        session_id: &str,
    ) -> Option<tokio::sync::broadcast::Receiver<crate::protocol::stream::ServerSessionEvent>> {
        let guard = self.inner.lock().expect("SessionHub 锁中毒");
        guard
            .sessions
            .get(session_id)
            .map(LiveSessionState::subscribe)
    }
}
