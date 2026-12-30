//! 【远程网关】【统一会话中枢】承接外部宿主与常驻 Bot 登记的活跃会话，
//! 在电脑与网页端之间实时镜像事件并转发审批决策，不隐式创建新内核。

mod bot_command;
mod bot_history;
pub mod bot_hooks;
pub mod bridge;
mod dispatch;
pub mod session;
mod shared;
pub mod workspace;

use anyhow::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, mpsc};

use sai_core::acp::{
    AcpEvent, BUILTIN_ACP_PRESET_IDS, BackendHandle, program_exists, resolve_acp_spec,
};
use sai_core::session_discovery::{backend_display_badge, canonical_backend_id};

use crate::protocol::dto::{
    BackendInfoDto, FileReadResponse, SessionActivityState, SessionChangesResponse,
    SessionOverviewDto, WorkspacesResponse,
};
use crate::protocol::stream::{ClientSessionCommand, ServerSessionEvent, SessionSnapshotDto};

use self::bridge::HostBridgeSink;
use self::session::LiveSessionState;
use self::workspace::{browse_subdirectories, build_workspace_item, read_file_scoped};

pub(super) struct HubInner {
    pub(super) workspaces: Vec<PathBuf>,
    pub(super) default_backend: String,
    /// 外部宿主（Winc / sai-tui / 嵌入式桌面）的指令回传通道池（键为 `host_id`）
    pub(super) host_sinks: HashMap<String, HostBridgeSink>,
    /// 所有在线活跃会话（含托管模式与桌面附着模式）
    bot_history: HashMap<String, bot_history::BotHistory>,
    pub(super) sessions: HashMap<String, LiveSessionState>,
    /// 常驻 Personal Bot 会话指令入口（键为 `bot:<id>`，优先路由至 `BotActor` 非阻塞信箱）
    pub(super) bot_sinks: HashMap<String, mpsc::UnboundedSender<ClientSessionCommand>>,
    /// 由 `WorkerRuntime` 脱离编排后移交托管的独立后端句柄（键为独立会话 ID）
    pub(super) detached_backends: HashMap<String, BackendHandle>,
}

/// 线程安全的跨端会话中枢（供 HTTP/WS 路由、`sai serve` 与 Winc 嵌入式宿主共同持有）。
pub struct SessionHub {
    pub(super) next_prompt_id: AtomicU64,
    history_load: Mutex<()>,
    pub(super) inner: Mutex<HubInner>,
}

impl SessionHub {
    /// 创建统一会话中枢。
    ///
    /// 参数:
    /// - `default_cwd`: 默认工作区目录
    /// - `extra_workspaces`: 额外登记的允许访问工作区目录
    /// - `default_backend`: 默认后端标识（如 `"builtin"`）
    ///
    /// 返回:
    /// - `Arc<SessionHub>` 实例
    pub fn new(
        default_cwd: PathBuf,
        extra_workspaces: Vec<PathBuf>,
        default_backend: String,
    ) -> Arc<Self> {
        let mut workspaces = Vec::new();
        workspaces.push(default_cwd.clone());
        for w in extra_workspaces {
            if !workspaces.contains(&w) {
                workspaces.push(w);
            }
        }
        Arc::new(Self {
            next_prompt_id: AtomicU64::new(1),
            history_load: Mutex::new(()),
            inner: Mutex::new(HubInner {
                bot_history: HashMap::new(),
                workspaces,
                default_backend: canonical_backend_id(&default_backend),
                host_sinks: HashMap::new(),
                sessions: HashMap::new(),
                bot_sinks: HashMap::new(),
                detached_backends: HashMap::new(),
            }),
        })
    }

    /// 登记新的允许访问工作区目录（去重，供 Winc 打开新文件夹或切换标签页时动态同步）。
    pub fn register_workspace(&self, path: PathBuf) {
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        if !guard.workspaces.contains(&path) {
            guard.workspaces.push(path);
        }
    }

    /// 绑定嵌入式桌面宿主（如 Winc）的默认命令回传通道（兼容单宿主旧接口）。
    pub fn attach_desktop_sink(&self, sink: HostBridgeSink) {
        self.register_host_sink("desktop".to_owned(), sink);
    }

    /// 【多宿主桥接】【注册外部宿主命令回传通道】支持多个 `Winc` 与 `sai-tui` 实例同时挂载。
    ///
    /// 参数:
    /// - `host_id`: 宿主连接唯一标识（如 `"winc-1"` / `"sai-tui-2"`）
    /// - `sink`: 向该宿主下发 `HostBridgeCommand` 的非阻塞发送端
    pub fn register_host_sink(&self, host_id: String, sink: HostBridgeSink) {
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        guard.host_sinks.insert(host_id, sink);
    }

    /// 【多宿主桥接】【注销断开的外部宿主】摘除其指令通道并清理其镜像会话，返回被移除的会话 ID 列表。
    ///
    /// 参数:
    /// - `host_id`: 断开连接的宿主标识
    ///
    /// 返回:
    /// - 随该宿主下线而被清理的会话 ID 列表
    pub fn unregister_host_sink(&self, host_id: &str) -> Vec<String> {
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        guard.host_sinks.remove(host_id);
        let removed: Vec<String> = guard
            .sessions
            .iter()
            .filter(|(_, s)| s.host_id.as_deref() == Some(host_id))
            .map(|(sid, _)| sid.clone())
            .collect();
        for sid in &removed {
            guard.sessions.remove(sid);
        }
        removed
    }

    /// 【多宿主桥接】【同步活跃普通/ACP 会话快照】将 `Winc` 或 `sai-tui` 中的任意后端会话
    /// （`builtin` / `agy` / `codex` / `claude`）实时登记或更新至 `SessionHub`。
    ///
    /// 参数:
    /// - `host_id`: 宿主连接标识
    /// - `host_kind`: 宿主类别（`"winc"` / `"sai-tui"` / `"desktop"`）
    /// - `session_id`: 会话唯一 ID
    /// - `backend`: 后端标识（如 `"agy"` / `"codex"` / `"claude"` / `"builtin"`）
    /// - `cwd`: 工作区目录
    /// - `title`: 会话标题
    /// - `running`: 当前是否处于运行生成态
    /// - `model`: 可选当前模型名称
    /// - `mode`: 可选当前执行模式
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_host_session(
        &self,
        host_id: &str,
        host_kind: &str,
        session_id: &str,
        backend: &str,
        cwd: &str,
        title: &str,
        running: bool,
        model: Option<String>,
        mode: Option<String>,
    ) {
        if session_id.trim().is_empty() {
            return;
        }
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        if guard.bot_sinks.contains_key(session_id)
            || guard
                .sessions
                .get(session_id)
                .is_some_and(|s| s.shared_sink.is_some())
        {
            return;
        }
        if !cwd.trim().is_empty() {
            let pb = PathBuf::from(cwd);
            if !guard.workspaces.contains(&pb) {
                guard.workspaces.push(pb);
            }
        }
        let canonical_backend = canonical_backend_id(backend);
        let session = guard
            .sessions
            .entry(session_id.to_owned())
            .or_insert_with(|| {
                LiveSessionState::new(
                    session_id.to_owned(),
                    canonical_backend.clone(),
                    cwd.to_owned(),
                    true,
                )
            });
        session.desktop_attached = true;
        session.host_id = Some(host_id.to_owned());
        session.host_kind = Some(host_kind.to_owned());
        session.backend = canonical_backend;
        if !cwd.trim().is_empty() {
            session.cwd = cwd.to_owned();
        }
        if !title.trim().is_empty() {
            session.title = title.to_owned();
        }
        session.running = running;
        if model.is_some() {
            session.current_model = model;
        }
        if mode.is_some() {
            session.current_mode = mode;
        }
        session.updated_at = chrono::Utc::now().to_rfc3339();
    }

    /// 【多宿主桥接】【移除已关闭的外部宿主会话】当宿主关闭标签页或切换退出时同步摘除。
    pub fn unregister_host_session(&self, host_id: &str, session_id: &str) -> bool {
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        let matches_host = guard
            .sessions
            .get(session_id)
            .is_some_and(|s| s.host_id.as_deref() == Some(host_id));
        if matches_host {
            guard.sessions.remove(session_id);
            true
        } else {
            false
        }
    }

    /// 【多宿主桥接】【同步外部宿主实时事件】将指定宿主的 `AcpEvent` 投影到 `LiveSessionState` 并广播。
    pub fn ingest_host_event(
        &self,
        host_id: &str,
        host_kind: &str,
        session_id: &str,
        backend: &str,
        cwd: &str,
        event: &AcpEvent,
    ) {
        if session_id.trim().is_empty() {
            return;
        }
        {
            let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
            if guard.bot_sinks.contains_key(session_id)
                || (host_id != "app-server"
                    && guard
                        .sessions
                        .get(session_id)
                        .is_some_and(|s| s.shared_sink.is_some()))
            {
                return;
            }
            if host_id != "app-server" && !cwd.trim().is_empty() {
                let pb = PathBuf::from(cwd);
                if !guard.workspaces.contains(&pb) {
                    guard.workspaces.push(pb);
                }
            }
            let canonical_backend = canonical_backend_id(backend);
            let session = guard
                .sessions
                .entry(session_id.to_owned())
                .or_insert_with(|| {
                    LiveSessionState::new(
                        session_id.to_owned(),
                        canonical_backend.clone(),
                        cwd.to_owned(),
                        true,
                    )
                });
            session.desktop_attached = true;
            session.host_id = Some(host_id.to_owned());
            session.host_kind = Some(host_kind.to_owned());
            if !backend.trim().is_empty() {
                session.backend = canonical_backend;
            }
            if !cwd.trim().is_empty() {
                session.cwd = cwd.to_owned();
            }
            session.apply_acp_event(event);
        }
    }

    /// 【多宿主桥接】【同步外部宿主用户输入】保证本地端输入立即反映在 `SessionHub` 与所有订阅方。
    #[allow(clippy::too_many_arguments)]
    pub fn ingest_host_user_prompt(
        &self,
        host_id: &str,
        host_kind: &str,
        session_id: &str,
        backend: &str,
        cwd: &str,
        text: String,
        image_labels: Vec<String>,
    ) {
        if session_id.trim().is_empty() {
            return;
        }
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        if guard.bot_sinks.contains_key(session_id)
            || (host_id != "app-server"
                && guard
                    .sessions
                    .get(session_id)
                    .is_some_and(|s| s.shared_sink.is_some()))
        {
            return;
        }
        let canonical_backend = canonical_backend_id(backend);
        let session = guard
            .sessions
            .entry(session_id.to_owned())
            .or_insert_with(|| {
                LiveSessionState::new(
                    session_id.to_owned(),
                    canonical_backend.clone(),
                    cwd.to_owned(),
                    true,
                )
            });
        session.desktop_attached = true;
        session.host_id = Some(host_id.to_owned());
        session.host_kind = Some(host_kind.to_owned());
        if !backend.trim().is_empty() {
            session.backend = canonical_backend;
        }
        if !cwd.trim().is_empty() {
            session.cwd = cwd.to_owned();
        }
        session.record_user_prompt(text, image_labels);
    }

    /// 由嵌入式桌面宿主推送一条活跃标签页的实时 `AcpEvent`，同步到手机端时间线与免 FCM 推送队列。
    ///
    /// 参数:
    /// - `session_id`: 桌面标签页当前会话 ID
    /// - `backend`: 所属后端标识
    /// - `cwd`: 会话所属工作区目录
    /// - `event`: 收到的 `AcpEvent`
    pub fn ingest_desktop_event(
        &self,
        session_id: &str,
        backend: &str,
        cwd: &str,
        event: &AcpEvent,
    ) {
        self.ingest_host_event("desktop", "desktop", session_id, backend, cwd, event);
    }

    /// 由嵌入式桌面宿主同步用户刚在电脑端发送的消息（确保手机端实时可见电脑端输入）。
    pub fn ingest_desktop_user_prompt(
        &self,
        session_id: &str,
        backend: &str,
        cwd: &str,
        text: String,
    ) {
        self.ingest_host_user_prompt(
            "desktop",
            "desktop",
            session_id,
            backend,
            cwd,
            text,
            Vec::new(),
        );
    }

    /// 由嵌入式桌面宿主同步桌面侧已解决的权限审批或 `ask_user`，避免手机端残留过期卡片。
    pub fn mark_desktop_decision_resolved(
        &self,
        session_id: &str,
        request_id: &str,
        is_elicitation: bool,
    ) {
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        if let Some(session) = guard.sessions.get_mut(session_id) {
            if is_elicitation {
                let _ = session.take_elicitation(request_id);
            } else {
                let _ = session.take_permission(request_id);
            }
        }
    }

    /// 返回当前活跃会话总数与待人工决策总数（供网关状态快照使用）。
    pub fn stats(&self) -> (usize, usize) {
        let guard = self.inner.lock().expect("SessionHub 锁中毒");
        let sessions = guard.sessions.len();
        let decisions = guard
            .sessions
            .values()
            .map(LiveSessionState::pending_decision_count)
            .sum();
        (sessions, decisions)
    }

    /// 列出已登记工作区及可选的受限子目录浏览条目。
    pub fn list_workspaces(&self, browse: Option<&str>) -> Result<WorkspacesResponse> {
        let roots = {
            let guard = self.inner.lock().expect("SessionHub 锁中毒");
            guard.workspaces.clone()
        };
        let workspaces = roots.iter().map(|p| build_workspace_item(p)).collect();
        let entries = match browse.map(str::trim).filter(|s| !s.is_empty()) {
            Some(dir) => browse_subdirectories(Path::new(dir), &roots)?,
            None => Vec::new(),
        };
        Ok(WorkspacesResponse {
            workspaces,
            entries,
        })
    }

    /// 在已登记工作区边界内只读读取指定文件。
    pub fn read_workspace_file(&self, workspace: &str, path: &str) -> Result<FileReadResponse> {
        let roots = {
            let guard = self.inner.lock().expect("SessionHub 锁中毒");
            guard.workspaces.clone()
        };
        read_file_scoped(Path::new(workspace), path, &roots)
    }

    /// 返回本机可用的 Agent 后端列表（含内置内核与常见 ACP 预设可用性检测）。
    pub fn list_backends(&self) -> Vec<BackendInfoDto> {
        let default_backend = {
            let guard = self.inner.lock().expect("SessionHub 锁中毒");
            guard.default_backend.clone()
        };
        let mut out = Vec::new();
        out.push(BackendInfoDto {
            id: "builtin".to_owned(),
            badge: backend_display_badge("builtin"),
            is_builtin: true,
            available: true,
            is_default: default_backend == "builtin",
        });
        for preset in BUILTIN_ACP_PRESET_IDS {
            let spec = resolve_acp_spec(Some(preset), "builtin");
            let id = spec.label.clone();
            let available = spec.is_builtin || program_exists(&spec.program);
            out.push(BackendInfoDto {
                badge: backend_display_badge(&id),
                is_builtin: spec.is_builtin,
                available,
                is_default: default_backend == id,
                id,
            });
        }
        out
    }

    /// 汇总当前已登记的在线会话概况（按「待决定 -> 运行中 -> 最近」优先级排序），不扫描磁盘历史。
    pub fn list_sessions(&self) -> Vec<SessionOverviewDto> {
        let mut out: Vec<SessionOverviewDto> = {
            let guard = self.inner.lock().expect("SessionHub 锁中毒");
            guard
                .sessions
                .values()
                .map(LiveSessionState::to_overview)
                .collect()
        };
        out.sort_by(|a, b| {
            state_rank(a.state)
                .cmp(&state_rank(b.state))
                .then_with(|| b.live.cmp(&a.live))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
        });
        out
    }

    /// 获取已注册会话的完整历史快照；未在 Hub 注册时直接返回错误，绝不冷加载独立后端。
    pub async fn get_or_load_snapshot(
        self: &Arc<Self>,
        session_id: &str,
    ) -> Result<SessionSnapshotDto> {
        self.session_snapshot(session_id)
            .ok_or_else(|| anyhow::anyhow!("会话未在服务中登记: {session_id}"))
    }

    /// 获取活跃会话快照（不触发磁盘懒加载）。
    pub fn session_snapshot(&self, session_id: &str) -> Option<SessionSnapshotDto> {
        let guard = self.inner.lock().expect("SessionHub 锁中毒");
        guard
            .sessions
            .get(session_id)
            .map(LiveSessionState::to_snapshot)
    }

    /// 获取单个会话概览。
    pub fn session_overview(&self, session_id: &str) -> Option<SessionOverviewDto> {
        let guard = self.inner.lock().expect("SessionHub 锁中毒");
        guard
            .sessions
            .get(session_id)
            .map(LiveSessionState::to_overview)
    }

    /// 获取指定会话的文件改动 Diff 汇总。
    pub fn session_changes(&self, session_id: &str) -> Option<SessionChangesResponse> {
        let guard = self.inner.lock().expect("SessionHub 锁中毒");
        guard
            .sessions
            .get(session_id)
            .map(LiveSessionState::to_changes)
    }

    /// 订阅指定会话的实时广播通道（若会话尚未在内存则先创建空实时壳）。
    pub fn subscribe_session(
        &self,
        session_id: &str,
    ) -> Option<(SessionSnapshotDto, broadcast::Receiver<ServerSessionEvent>)> {
        let guard = self.inner.lock().expect("SessionHub 锁中毒");
        let session = guard.sessions.get(session_id)?;
        Some((session.to_snapshot(), session.subscribe()))
    }
}

fn state_rank(state: SessionActivityState) -> u8 {
    match state {
        SessionActivityState::WaitingDecision => 0,
        SessionActivityState::Running => 1,
        SessionActivityState::Error => 2,
        SessionActivityState::Idle => 3,
    }
}
