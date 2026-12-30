//! 【共享服务】【Worker 快照与远程操作】接收常驻后端按父会话分组的 Worker 快照，
//! 复用 TUI 现有侧栏与子标签详情，并把审批、配置、消息与控制请求转发给共享服务。

use std::collections::{HashMap, HashSet};

use sai_core::worker::runtime::WorkerDetailSnapshot;
use sai_core::worker::{WorkerRpcRequest, WorkerRpcResponse, WorkerSummary};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use super::App;
use super::child_tabs::ChildTab;
use super::session_slot::{SessionLiveStatus, SidebarWorkerItem};
use super::worker_reply::sidebar_worker_rank;
use super::worker_shared_actions::{response_to_toast, run_shared_worker_request};

/// 共享服务 Worker 在侧栏与子标签中使用的稳定槽位键前缀。
const SHARED_WORKER_SLOT_PREFIX: &str = "shared-worker:";

/// 共享 Worker 操作完成后的界面回执。
pub(super) enum SharedWorkerAction {
    /// 通用提示（控制命令、加载配置等结果）
    Toast { message: String, is_error: bool },
    /// 审批请求已答复
    PermissionFinished {
        parent: String,
        worker_id: String,
        rpc_id: Value,
        error: Option<String>,
    },
    /// 子标签模型/思考等级配置已提交
    OptionFinished {
        parent: String,
        worker_id: String,
        error: Option<String>,
    },
    /// 子标签消息已投递
    SendFinished {
        parent: String,
        worker_id: String,
        request_id: u64,
        prompt: String,
        ok: bool,
        message: String,
    },
}

/// 共享服务托管的 Worker 快照状态（按父会话 ID 分组隔离短 ID）。
#[derive(Default)]
pub struct SharedWorkersState {
    by_parent: HashMap<String, Vec<WorkerDetailSnapshot>>,
    result_tx: Option<mpsc::UnboundedSender<SharedWorkerAction>>,
    result_rx: Option<mpsc::UnboundedReceiver<SharedWorkerAction>>,
}

impl SharedWorkersState {
    /// 【共享服务】【替换快照】用最新快照覆盖指定父会话分组，空列表表示该父会话已无托管 Worker。
    ///
    /// 参数:
    /// - `parent_session_id`: 父会话 ID
    /// - `workers`: 该父会话下共享 Worker 的详情快照
    pub(super) fn replace(
        &mut self,
        parent_session_id: String,
        workers: Vec<WorkerDetailSnapshot>,
    ) {
        if workers.is_empty() {
            self.by_parent.remove(&parent_session_id);
        } else {
            self.by_parent.insert(parent_session_id, workers);
        }
    }

    /// 【共享服务】【查询快照】按父会话 ID 与 Worker 短 ID 查找最新快照。
    ///
    /// 参数:
    /// - `parent_session_id`: 父会话 ID
    /// - `worker_id`: Worker 短 ID
    ///
    /// 返回:
    /// - 命中时返回 `Some(&WorkerDetailSnapshot)`
    pub(super) fn snapshot_for(
        &self,
        parent_session_id: &str,
        worker_id: &str,
    ) -> Option<&WorkerDetailSnapshot> {
        self.by_parent.get(parent_session_id).and_then(|list| {
            list.iter()
                .find(|snap| snap.summary.worker_id.eq_ignore_ascii_case(worker_id))
        })
    }

    /// 【共享服务】【获取分组】读取指定父会话的全部共享 Worker 快照。
    ///
    /// 参数:
    /// - `parent_session_id`: 父会话 ID
    ///
    /// 返回:
    /// - 该父会话下的快照切片，未收录时返回空切片
    pub(super) fn workers_of(&self, parent_session_id: &str) -> &[WorkerDetailSnapshot] {
        self.by_parent
            .get(parent_session_id)
            .map_or(&[], Vec::as_slice)
    }

    /// 【共享服务】【创建回执通道】按需初始化子标签远程操作回执通道。
    ///
    /// 返回:
    /// - 用于异步任务回传界面动作的发送端
    pub(super) fn action_sender(&mut self) -> mpsc::UnboundedSender<SharedWorkerAction> {
        if self.result_tx.is_none() {
            let (tx, rx) = mpsc::unbounded_channel();
            self.result_tx = Some(tx.clone());
            self.result_rx = Some(rx);
        }
        self.result_tx
            .as_ref()
            .expect("共享 Worker 回执通道已初始化")
            .clone()
    }

    /// 【共享服务】【消费回执】取出当前全部已到达的远程操作界面回执。
    ///
    /// 返回:
    /// - 待应用的动作列表
    pub(super) fn drain_actions(&mut self) -> Vec<SharedWorkerAction> {
        let Some(rx) = &mut self.result_rx else {
            return Vec::new();
        };
        let mut out = Vec::new();
        while let Ok(action) = rx.try_recv() {
            out.push(action);
        }
        out
    }
}

/// 构造共享服务 Worker 在侧栏与子标签中使用的稳定槽位键（包含父会话 ID 以隔离短 ID）。
///
/// 参数:
/// - `parent_session_id`: 父会话 ID
/// - `worker_id`: Worker 短 ID
///
/// 返回:
/// - 形如 `shared-worker:<parent>:<worker>` 的稳定槽位键
pub(super) fn shared_worker_slot_key(parent_session_id: &str, worker_id: &str) -> String {
    format!("{SHARED_WORKER_SLOT_PREFIX}{parent_session_id}:{worker_id}")
}

/// 解析共享服务 Worker 槽位键为 `(父会话 ID, Worker 短 ID)`。
///
/// 参数:
/// - `slot_key`: 待解析的槽位键
///
/// 返回:
/// - 命中共享前缀时返回 `Some((parent, worker_id))`
pub(super) fn parse_shared_worker_slot_key(slot_key: &str) -> Option<(&str, &str)> {
    let rest = slot_key.strip_prefix(SHARED_WORKER_SLOT_PREFIX)?;
    let (parent, worker_id) = rest.rsplit_once(':')?;
    if parent.trim().is_empty() || worker_id.trim().is_empty() {
        return None;
    }
    Some((parent, worker_id))
}

/// 将共享服务返回的 Worker 摘要状态映射为侧栏统一状态、关闭标记与错误标记。
///
/// 参数:
/// - `snapshot`: 共享 Worker 详情快照
///
/// 返回:
/// - `(侧栏状态, 是否已关闭, 是否异常)`
fn shared_worker_status(snapshot: &WorkerDetailSnapshot) -> (SessionLiveStatus, bool, bool) {
    let summary = &snapshot.summary;
    let status = summary.status.trim().to_ascii_lowercase();
    let exit_err = matches!(
        summary.exit_reason.as_deref(),
        Some("timeout" | "error" | "rejected" | "disconnected")
    );
    let has_error = summary.last_error.is_some() || exit_err;

    if snapshot.pending_permission.is_some()
        || matches!(
            status.as_str(),
            "waiting_input" | "waiting_decision" | "waiting_approval" | "waiting_permission"
        )
    {
        return (SessionLiveStatus::WaitingInput, false, false);
    }
    match status.as_str() {
        "running" | "starting" | "connecting" => (SessionLiveStatus::Running, false, false),
        "closed" => (SessionLiveStatus::Inactive, true, has_error),
        "error" | "timeout" | "failed" | "rejected" | "disconnected" => (
            SessionLiveStatus::ActiveIdle { unread_done: false },
            false,
            true,
        ),
        _ if snapshot.busy => (SessionLiveStatus::Running, false, false),
        _ => (
            SessionLiveStatus::ActiveIdle { unread_done: false },
            false,
            has_error,
        ),
    }
}

/// 从共享 Worker 快照提取一行紧凑心跳动作（优先展示待审批标题或最近动态）。
///
/// 参数:
/// - `snapshot`: 共享 Worker 详情快照
///
/// 返回:
/// - 非空动作摘要
fn shared_worker_action(snapshot: &WorkerDetailSnapshot) -> Option<String> {
    if let Some(req) = &snapshot.pending_permission {
        let title = req.title.trim();
        return Some(if title.is_empty() {
            "等待审批".into()
        } else {
            format!("待审: {title}")
        });
    }
    snapshot.recent_lines.iter().rev().find_map(|line| {
        let raw = if line.kind == "tool" && !line.title.trim().is_empty() {
            line.title.trim()
        } else if !line.text.trim().is_empty() {
            line.text.lines().next().unwrap_or("").trim()
        } else {
            line.title.trim()
        };
        if raw.is_empty() {
            None
        } else {
            Some(raw.chars().take(60).collect())
        }
    })
}

/// 判断共享 Worker 是否支持继续输入（等价于 TUI 本地 Worker 的交互判定）。
///
/// 参数:
/// - `summary`: Worker 摘要
///
/// 返回:
/// - 仍可交互时返回 `true`
pub(super) fn shared_worker_is_interactive(summary: &WorkerSummary) -> bool {
    summary.is_interactive()
}

/// 【共享服务】【检查归属】按 parent_session_id 还原 request 的共享槽位键，显式指定其他父会话时返回错误。
pub(super) fn normalize_shared_worker_request(
    parent_session_id: &str,
    request: &mut WorkerRpcRequest,
) -> Result<(), &'static str> {
    let rewrite_target = |target: &mut String| {
        if target.starts_with(SHARED_WORKER_SLOT_PREFIX) {
            let (parent, worker) =
                parse_shared_worker_slot_key(target).ok_or("无效的共享 Worker 标识")?;
            if parent != parent_session_id {
                return Err("不能操作其他会话的 Worker");
            }
            *target = worker.to_owned();
        }
        Ok(())
    };
    match request {
        WorkerRpcRequest::Spawn {
            parent_session_id: parent,
            ..
        }
        | WorkerRpcRequest::Attach {
            parent_session_id: parent,
            ..
        } => {
            if parent
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty() && id != parent_session_id)
            {
                return Err("Worker 父会话不匹配");
            }
            *parent = Some(parent_session_id.to_owned());
            Ok(())
        }
        WorkerRpcRequest::Wait { targets, .. } => targets.iter_mut().try_for_each(rewrite_target),
        WorkerRpcRequest::Send { target, .. }
        | WorkerRpcRequest::Status { target, .. }
        | WorkerRpcRequest::Cancel { target }
        | WorkerRpcRequest::Merge { target, .. }
        | WorkerRpcRequest::Close {
            target: Some(target),
            ..
        }
        | WorkerRpcRequest::Detach {
            target: Some(target),
        } => rewrite_target(target),
        _ => Ok(()),
    }
}

impl App {
    /// 【共享服务】【判断后端】返回主后端是否归共享服务管理；断线不允许回退到本地 Worker。
    pub(super) fn using_shared_worker_service(&self) -> bool {
        self.primary_host.offline || self.client.as_ref().is_some_and(|c| c.is_shared())
    }

    /// 【共享服务】【绑定实例】校验父会话 parent 已就绪，返回当前订阅使用的客户端，禁止重新发现替代实例。
    pub(super) fn shared_worker_client(
        &self,
        parent: &str,
    ) -> Result<sai_client::Client, &'static str> {
        let foreground = self.active_backend_id == 0
            && !self.connecting
            && self.transcript.session_id.as_deref() == Some(parent);
        let background = self.parallel_sessions.get(parent).is_some_and(|slot| {
            slot.backend_id == 0 && !slot.connecting && slot.session_id == parent
        });
        if self.primary_host.offline
            || self.primary_host.detached.contains_key(parent)
            || !self.using_shared_worker_service()
            || !(foreground || background)
        {
            return Err("共享会话未就绪，请重新接管后再操作");
        }
        self.primary_host.shared.clone().ok_or("未绑定共享服务实例")
    }

    /// 返回当前前台会话用于向共享服务发起 Worker 请求的父会话 ID。
    ///
    /// 返回:
    /// - 当前会话就绪时返回 `Some(session_id)`
    pub(crate) fn shared_parent_session_id(&self) -> Option<String> {
        self.transcript
            .session_id
            .clone()
            .filter(|sid| !sid.trim().is_empty())
            .or_else(|| self.active_slot_key().filter(|key| !key.trim().is_empty()))
    }

    /// 【共享服务】【同步快照】接收共享服务推送的当前父会话 Worker 详情快照，
    /// 更新侧栏展示与已打开子标签，不从服务端完成事件反向生成任何回报或重放动作。
    ///
    /// 参数:
    /// - `session_id`: 快照所属父会话 ID
    /// - `workers`: 该父会话下共享 Worker 的详情快照列表
    pub(crate) fn sync_shared_workers(
        &mut self,
        session_id: String,
        workers: Vec<sai_core::worker::runtime::WorkerDetailSnapshot>,
    ) {
        let snapshots = workers.clone();
        self.workers.shared.replace(session_id.clone(), workers);
        for idx in 0..self.child_tabs.tabs.len() {
            let Some(parent) = self.child_tabs.tabs[idx].shared_parent.clone() else {
                continue;
            };
            if parent != session_id {
                continue;
            }
            let Some(worker_id) = self.child_tabs.tabs[idx].worker_id.clone() else {
                continue;
            };
            let matched = snapshots
                .iter()
                .find(|snap| snap.summary.worker_id.eq_ignore_ascii_case(&worker_id));
            if let Some(snapshot) = matched {
                apply_shared_snapshot_to_tab(&mut self.child_tabs.tabs[idx], snapshot);
            } else {
                mark_shared_tab_removed(&mut self.child_tabs.tabs[idx]);
            }
        }
    }

    /// 【共享服务】【侧栏投影】把当前父会话的共享 Worker 快照转换为侧栏条目，
    /// 与本地独立 Worker 条目合并展示且不覆盖本地 Worker。
    ///
    /// 参数:
    /// - `local_slot_keys`: 本地已有 Worker 槽位键集合（用于避免重复）
    /// - `local_session_ids`: 本地已有 Worker 底层会话 ID 集合（用于避免重复）
    ///
    /// 返回:
    /// - `(排序权重, 顺序键, 侧栏条目)` 列表
    pub(super) fn shared_sidebar_workers(
        &self,
        local_slot_keys: &HashSet<String>,
        local_session_ids: &HashSet<String>,
    ) -> Vec<(u8, String, SidebarWorkerItem)> {
        let mut parents: Vec<String> = Vec::new();
        if let Some(sid) = self
            .transcript
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|sid| !sid.is_empty())
        {
            parents.push(sid.to_owned());
        }
        if let Some(slot_key) = self.active_slot_key()
            && !parents.iter().any(|p| p == &slot_key)
        {
            parents.push(slot_key);
        }

        let current_shared = self
            .child_tabs
            .current()
            .and_then(|tab| tab.shared_parent.as_ref().zip(tab.worker_id.as_ref()))
            .map(|(parent, worker)| (parent.clone(), worker.clone()));

        let mut out = Vec::new();
        for parent in parents {
            for snapshot in self.workers.shared.workers_of(&parent) {
                let summary = &snapshot.summary;
                let slot_key = shared_worker_slot_key(&parent, &summary.worker_id);
                if local_slot_keys.contains(&slot_key) {
                    continue;
                }
                if let Some(sid) = summary.session_id.as_deref()
                    && local_session_ids.contains(sid)
                {
                    continue;
                }
                let (status, closed, has_error) = shared_worker_status(snapshot);
                let name = if summary.name.trim().is_empty() {
                    summary.worker_id.clone()
                } else {
                    summary.name.clone()
                };
                let is_current = current_shared.as_ref().is_some_and(|(p, w)| {
                    p == &parent && w.eq_ignore_ascii_case(&summary.worker_id)
                });
                out.push((
                    sidebar_worker_rank(status, closed, has_error),
                    summary.worker_id.clone(),
                    SidebarWorkerItem {
                        slot_key,
                        name,
                        acp_label: summary.acp.clone(),
                        model_label: summary.model.clone(),
                        role: summary.role.clone(),
                        group: summary.group.clone(),
                        is_current,
                        closed,
                        has_error,
                        elapsed_secs: summary.duration_ms.map(|ms| ms / 1000),
                        current_action: shared_worker_action(snapshot),
                        status,
                    },
                ));
            }
        }
        out
    }

    /// 【共享服务】【当前会话摘要】收集当前前台会话可用的共享 Worker 摘要及所属父会话。
    ///
    /// 返回:
    /// - `(父会话 ID, Worker 摘要)` 列表
    pub(super) fn shared_worker_summaries_for_active(&self) -> Vec<(String, WorkerSummary)> {
        let mut parents: Vec<String> = Vec::new();
        if let Some(sid) = self
            .transcript
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|sid| !sid.is_empty())
        {
            parents.push(sid.to_owned());
        }
        if let Some(slot_key) = self.active_slot_key()
            && !parents.iter().any(|p| p == &slot_key)
        {
            parents.push(slot_key);
        }
        let mut out = Vec::new();
        for parent in parents {
            for snapshot in self.workers.shared.workers_of(&parent) {
                out.push((parent.clone(), snapshot.summary.clone()));
            }
        }
        out
    }

    /// 【共享服务】【转发控制请求】共享模式下把外部控制请求发往共享服务并异步回填响应；
    /// 特权 guard 永不序列化转交。
    ///
    /// 参数:
    /// - `guard`: 进程内可信 Bot 授权（共享模式必须为空）
    /// - `request`: 待转发的控制请求
    /// - `reply`: 调用方回复通道
    pub(super) fn handle_shared_worker_control_call(
        &mut self,
        guard: Option<std::sync::Arc<crate::kernel::personal::BotExecutionGuard>>,
        request: WorkerRpcRequest,
        reply: oneshot::Sender<WorkerRpcResponse>,
    ) {
        if guard.is_some() {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: "共享服务模式禁止序列化转交特权 guard，请由主内核在服务端直接处理".into(),
            });
            return;
        }
        let Some(parent) = self.shared_parent_session_id() else {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: "当前会话尚未就绪，无法向共享服务转发 Worker 请求".into(),
            });
            return;
        };
        self.spawn_shared_rpc(parent, request, Some(reply));
    }

    /// 【共享服务】【转发并提示】供 TUI 斜杠命令使用的异步请求，完成后通过回执通道显示 Toast。
    ///
    /// 参数:
    /// - `request`: 待转发的控制请求
    pub(super) fn forward_shared_control_with_toast(&mut self, request: WorkerRpcRequest) {
        let Some(parent) = self.shared_parent_session_id() else {
            self.toast("当前会话尚未就绪，无法向共享服务转发 Worker 请求", true);
            return;
        };
        self.spawn_shared_rpc(parent, request, None);
    }

    /// 【共享服务】【指定父会话转发】按显式父会话 ID 转发控制请求，完成后弹出 Toast。
    ///
    /// 参数:
    /// - `parent`: 父会话 ID
    /// - `request`: 待转发的控制请求
    pub(super) fn forward_shared_control_for_parent_with_toast(
        &mut self,
        parent: String,
        request: WorkerRpcRequest,
    ) {
        self.spawn_shared_rpc(parent, request, None);
    }

    /// 【共享服务】【派发请求】在 Tokio 运行时中连接共享服务并执行请求。
    ///
    /// 参数:
    /// - `parent`: 父会话 ID
    /// - `request`: 控制请求
    /// - `reply`: 可选同步响应通道
    fn spawn_shared_rpc(
        &mut self,
        parent: String,
        mut request: WorkerRpcRequest,
        reply: Option<oneshot::Sender<WorkerRpcResponse>>,
    ) {
        let bound = normalize_shared_worker_request(&parent, &mut request)
            .and_then(|()| self.shared_worker_client(&parent))
            .and_then(|client| {
                tokio::runtime::Handle::try_current()
                    .map(|rt| (rt, client))
                    .map_err(|_| "当前运行时不支持共享服务 Worker 请求")
            });
        let (handle, client) = match bound {
            Ok(pair) => pair,
            Err(reason) => {
                if let Some(reply) = reply {
                    let _ = reply.send(WorkerRpcResponse::Err {
                        message: reason.to_owned(),
                    });
                } else {
                    self.toast(reason, true);
                }
                return;
            }
        };
        let tx = self.workers.shared.action_sender();
        let wake = self.workers.event_tx.clone();
        handle.spawn(async move {
            let response = run_shared_worker_request(client, parent, request).await;
            if let Some(reply) = reply {
                let _ = reply.send(response);
            } else {
                let (message, is_error) = response_to_toast(&response);
                let _ = tx.send(SharedWorkerAction::Toast { message, is_error });
                if let Some(wake) = wake {
                    let _ = wake.send((u64::MAX, crate::acp::AcpEvent::HostConfigReloaded));
                }
            }
        });
    }
}

/// 把共享 Worker 快照应用到已打开的子标签，保留用户现有折叠状态。
///
/// 参数:
/// - `tab`: 目标共享子标签
/// - `snapshot`: 最新共享 Worker 快照
fn apply_shared_snapshot_to_tab(tab: &mut ChildTab, snapshot: &WorkerDetailSnapshot) {
    tab.kind = if shared_worker_is_interactive(&snapshot.summary) {
        super::child_tabs::ChildKind::Interactive
    } else {
        super::child_tabs::ChildKind::ReadOnly
    };
    tab.busy = snapshot.busy;
    tab.status = snapshot.summary.status.clone();
    tab.controls.cwd = snapshot.summary.cwd.clone();
    tab.controls.model = snapshot.summary.model.clone();
    let options = if tab.kind == super::child_tabs::ChildKind::Interactive {
        snapshot.config_options.clone()
    } else {
        Vec::new()
    };
    tab.controls
        .refresh(snapshot.pending_permission.clone(), options);
    let mut next = snapshot.transcript.clone();
    std::sync::Arc::make_mut(&mut next).restore_worker_folds(&tab.transcript);
    tab.transcript = next;
}

/// 当共享 Worker 从快照中消失时，将子标签收敛为只读已移除状态。
///
/// 参数:
/// - `tab`: 目标共享子标签
fn mark_shared_tab_removed(tab: &mut ChildTab) {
    tab.kind = super::child_tabs::ChildKind::ReadOnly;
    tab.controls = Default::default();
    tab.status = "Worker 已移除".into();
    tab.busy = false;
}
