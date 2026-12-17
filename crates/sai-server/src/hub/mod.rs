//! 【远程网关】【统一会话中枢】同时驱动两种会话模式：
//! 1. `Managed`：由 `sai-server` 自身托管的 `BackendHandle` 多后端池（支撑 `sai serve` 常驻守护进程与手机端新建会话）；
//! 2. `Attached`：由嵌入式桌面宿主（如 Winc `AgentHost`）实时镜像接入的标签页，实现电脑与手机同屏协同与审批同步。

mod bot_history;
pub mod bot_hooks;
pub mod bridge;
mod dispatch;
pub mod session;
pub mod workspace;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::{broadcast, mpsc, oneshot};

use sai_core::acp::{
    AcpCommand, AcpEvent, BUILTIN_ACP_PRESET_IDS, BackendHandle, program_exists, resolve_acp_spec,
};
use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::session_discovery::{
    DEFAULT_MAX_SESSIONS_PER_BACKEND, backend_display_badge, canonical_backend_id,
    discover_all_backend_sessions,
};

use crate::protocol::dto::{
    BackendInfoDto, CreateSessionRequest, FileReadResponse, SessionActivityState,
    SessionChangesResponse, SessionOverviewDto, WorkspacesResponse,
};
use crate::protocol::stream::{ClientSessionCommand, ServerSessionEvent, SessionSnapshotDto};
use crate::push::PushQueueManager;

use self::bridge::HostBridgeSink;
use self::session::LiveSessionState;
use self::workspace::{browse_subdirectories, build_workspace_item, read_file_scoped};

/// 托管后端等待新建会话完成的回调队列条目。
pub(super) struct PendingCreateWaiter {
    pub(super) cwd: String,
    pub(super) reply: oneshot::Sender<Result<String>>,
}

/// 托管在 `SessionHub` 内的后端实例（每个 `(backend_id, cwd)` 复用或独立创建）。
pub(super) struct ManagedBackendSlot {
    pub(super) handle: BackendHandle,
    pub(super) create_waiters: Vec<PendingCreateWaiter>,
}

pub(super) struct HubInner {
    pub(super) workspaces: Vec<PathBuf>,
    pub(super) default_cwd: PathBuf,
    pub(super) default_backend: String,
    pub(super) launch: BuiltinLaunchConfig,
    /// 外部宿主（Winc / sai-tui / 嵌入式桌面）的指令回传通道池（键为 `host_id`）
    pub(super) host_sinks: HashMap<String, HostBridgeSink>,
    /// 所有在线活跃会话（含托管模式与桌面附着模式）
    bot_history: HashMap<String, bot_history::BotHistory>,
    pub(super) sessions: HashMap<String, LiveSessionState>,
    /// 托管模式下的后端实例池（键为规范后端标识）
    pub(super) backends: HashMap<String, ManagedBackendSlot>,
    /// 常驻 Personal Bot 会话指令入口（键为 `bot:<id>`，优先路由至 `BotActor` 非阻塞信箱）
    pub(super) bot_sinks: HashMap<String, mpsc::UnboundedSender<ClientSessionCommand>>,
    /// 由 `WorkerRuntime` 脱离编排后移交托管的独立后端句柄（键为独立会话 ID）
    pub(super) detached_backends: HashMap<String, BackendHandle>,
}

/// 线程安全的跨端会话中枢（供 HTTP/WS 路由、`sai serve` 与 Winc 嵌入式宿主共同持有）。
pub struct SessionHub {
    pub(super) push: Arc<PushQueueManager>,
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
    /// - `launch`: 内置内核启动参数覆盖
    /// - `push`: 免 FCM 推送队列管理器
    ///
    /// 返回:
    /// - `Arc<SessionHub>` 实例
    pub fn new(
        default_cwd: PathBuf,
        extra_workspaces: Vec<PathBuf>,
        default_backend: String,
        launch: BuiltinLaunchConfig,
        push: Arc<PushQueueManager>,
    ) -> Arc<Self> {
        let mut workspaces = Vec::new();
        workspaces.push(default_cwd.clone());
        for w in extra_workspaces {
            if !workspaces.contains(&w) {
                workspaces.push(w);
            }
        }
        Arc::new(Self {
            push,
            next_prompt_id: AtomicU64::new(1),
            history_load: Mutex::new(()),
            inner: Mutex::new(HubInner {
                bot_history: HashMap::new(),
                workspaces,
                default_cwd,
                default_backend: canonical_backend_id(&default_backend),
                launch,
                host_sinks: HashMap::new(),
                sessions: HashMap::new(),
                backends: HashMap::new(),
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

    /// 更新内置内核启动参数（如模型配置变更后同步）。
    pub fn update_launch(&self, launch: BuiltinLaunchConfig) {
        let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
        guard.launch = launch;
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
        if guard.bot_sinks.contains_key(session_id) {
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
        let pushes = {
            let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
            if guard.bot_sinks.contains_key(session_id) {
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
            if !backend.trim().is_empty() {
                session.backend = canonical_backend;
            }
            if !cwd.trim().is_empty() {
                session.cwd = cwd.to_owned();
            }
            session.apply_acp_event(event)
        };
        for push_event in pushes {
            self.push.broadcast(push_event);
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
        if guard.bot_sinks.contains_key(session_id) {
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

    /// 汇总全部在线会话与磁盘历史会话（按「待决定 -> 运行中 -> 最近」优先级排序）。
    pub fn list_sessions(&self) -> Vec<SessionOverviewDto> {
        let mut live_ids = HashSet::new();
        let mut out = Vec::new();
        {
            let guard = self.inner.lock().expect("SessionHub 锁中毒");
            for session in guard.sessions.values() {
                live_ids.insert(session.session_id.clone());
                out.push(session.to_overview());
            }
        }
        // 合并磁盘多后端历史会话（不覆盖已在线的实时会话）
        for hist in discover_all_backend_sessions(DEFAULT_MAX_SESSIONS_PER_BACKEND) {
            if live_ids.contains(&hist.session_id) {
                continue;
            }
            let backend = canonical_backend_id(&hist.backend);
            out.push(SessionOverviewDto {
                session_id: hist.session_id,
                title: if hist.title.trim().is_empty() {
                    "历史会话".to_owned()
                } else {
                    hist.title
                },
                cwd: hist.cwd,
                backend_badge: backend_display_badge(&backend),
                backend,
                updated_at: hist.updated_at,
                state: SessionActivityState::Idle,
                live: false,
                desktop_attached: false,
                host_kind: None,
                pending_decisions: 0,
                current_model: None,
                current_mode: None,
                parent_session_id: hist.parent_session_id,
            });
        }
        out.sort_by(|a, b| {
            state_rank(a.state)
                .cmp(&state_rank(b.state))
                .then_with(|| b.live.cmp(&a.live))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
        });
        out
    }

    /// 在托管后端池中创建一条新会话（可选指定工作区、后端与初始提示词）。
    ///
    /// 参数:
    /// - `self`: `Arc<SessionHub>`
    /// - `req`: 新建会话参数
    ///
    /// 返回:
    /// - 新建成功的 `SessionOverviewDto`
    pub async fn create_session(
        self: &Arc<Self>,
        req: CreateSessionRequest,
    ) -> Result<SessionOverviewDto> {
        let (cwd, backend_id, roots) = {
            let guard = self.inner.lock().expect("SessionHub 锁中毒");
            let chosen_cwd = req
                .cwd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| guard.default_cwd.clone());
            let backend = req
                .backend
                .as_deref()
                .map(canonical_backend_id)
                .unwrap_or_else(|| guard.default_backend.clone());
            (chosen_cwd, backend, guard.workspaces.clone())
        };

        // 校验新建会话的工作区合法性
        let canon_cwd = std::fs::canonicalize(&cwd)
            .with_context(|| format!("目标工作区不存在: {}", cwd.display()))?;
        let allowed = roots.iter().any(|r| {
            std::fs::canonicalize(r)
                .map(|cr| canon_cwd.starts_with(&cr))
                .unwrap_or(false)
        });
        if !allowed {
            anyhow::bail!("目标工作区未在允许列表内");
        }
        let cwd_str = canon_cwd.to_string_lossy().into_owned();

        // 确保托管后端已拉起，并等待 SessionReady 返回新 session_id
        self.ensure_managed_backend(&backend_id, &cwd_str)?;
        let (reply_tx, reply_rx) = oneshot::channel();
        {
            let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
            let slot = guard
                .backends
                .get_mut(&backend_id)
                .ok_or_else(|| anyhow::anyhow!("后端 {backend_id} 尚未就绪"))?;
            slot.create_waiters.push(PendingCreateWaiter {
                cwd: cwd_str.clone(),
                reply: reply_tx,
            });
            slot.handle.send(AcpCommand::NewSession {
                cwd: cwd_str.clone(),
            });
        }

        let session_id = tokio::time::timeout(Duration::from_secs(20), reply_rx)
            .await
            .context("等待后端创建新会话超时")?
            .context("后端创建会话通道已关闭")??;

        // 若附带初始模型或提示词，立即下发
        if let Some(model) = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = self.dispatch_command(
                &session_id,
                ClientSessionCommand::SetConfigOption {
                    config_id: "model".to_owned(),
                    value: model.to_owned(),
                },
            );
        }
        if let Some(prompt) = req
            .initial_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = self.dispatch_command(
                &session_id,
                ClientSessionCommand::Prompt {
                    text: prompt.to_owned(),
                    images: Vec::new(),
                    steer: false,
                },
            );
        }

        self.session_overview(&session_id)
            .ok_or_else(|| anyhow::anyhow!("新会话已创建但未登记至中枢"))
    }

    /// 获取或惰性恢复指定会话的完整历史快照（若仅存在于磁盘历史则触发托管后端 `LoadSession`）。
    pub async fn get_or_load_snapshot(
        self: &Arc<Self>,
        session_id: &str,
    ) -> Result<SessionSnapshotDto> {
        if let Some(snap) = self.session_snapshot(session_id) {
            return Ok(snap);
        }

        // 查找磁盘历史会话摘要并拉起对应后端加载
        let found = discover_all_backend_sessions(DEFAULT_MAX_SESSIONS_PER_BACKEND)
            .into_iter()
            .find(|s| s.session_id == session_id)
            .ok_or_else(|| anyhow::anyhow!("会话不存在: {session_id}"))?;
        let backend_id = canonical_backend_id(&found.backend);
        let cwd = if found.cwd.trim().is_empty() {
            self.inner
                .lock()
                .expect("SessionHub 锁中毒")
                .default_cwd
                .to_string_lossy()
                .into_owned()
        } else {
            found.cwd.clone()
        };

        self.ensure_managed_backend(&backend_id, &cwd)?;
        {
            let mut guard = self.inner.lock().expect("SessionHub 锁中毒");
            guard
                .sessions
                .entry(session_id.to_owned())
                .or_insert_with(|| {
                    let mut st = LiveSessionState::new(
                        session_id.to_owned(),
                        backend_id.clone(),
                        cwd.clone(),
                        false,
                    );
                    st.title = found.title.clone();
                    st
                });
            if let Some(slot) = guard.backends.get(&backend_id) {
                slot.handle.send(AcpCommand::LoadSession {
                    session_id: session_id.to_owned(),
                    cwd,
                });
            }
        }
        // 给后端短暂回放时间以聚合历史时间线
        tokio::time::sleep(Duration::from_millis(250)).await;
        self.session_snapshot(session_id)
            .ok_or_else(|| anyhow::anyhow!("加载历史会话失败: {session_id}"))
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
