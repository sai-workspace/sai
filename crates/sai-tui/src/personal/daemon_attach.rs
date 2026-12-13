//! 【Personal Agent】【TUI 全功能常驻 Daemon Bot 附着与侧栏同步】
//! 1. 进入 `/bots`、`/bot <id>`、侧栏点击 Bot 或 `sai --bot <id>` 时，后台非阻塞自动 `ensure`
//!    `sai daemon`（连带 IM 常驻）并附着唯一持久化会话 `bot_<id>` 到完整 Ratatui TUI 槽位；
//! 2. 关闭 `sai` 前台仅断开客户端 WebSocket，后台 `sai daemon` 与常驻 Bot 持续工作，随时可再回来看历史；
//! 3. 后台低频非阻塞轮询 `BotStore` 与 `sai daemon` 运行态，驱动右侧边栏独立「Bots」分区零阻塞刷新。

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use sai_core::acp::AcpEvent;
use sai_core::kernel::personal::BotStore;
use sai_core::worker::WorkerSummary;
use sai_server::hub::bot_hooks::bot_session_key;
use sai_server::ipc::attach::AttachClient;
use sai_server::ipc::daemon_backend::spawn_daemon_backend;
use tokio::sync::mpsc;

use crate::app::{App, SessionLiveStatus, SidebarBotItem};
use crate::personal::daemon_ensure::ensure_daemon_running;

/// 侧栏缓存的单条 Bot 基础与守护进程实时态快照。
#[derive(Debug, Clone)]
pub struct CachedBotEntry {
    pub bot_id: String,
    pub name: String,
    pub online: bool,
    pub active_workers: usize,
}

/// 后台守护进程附着与侧栏状态刷新事件。
pub enum DaemonAttachEvent {
    ReviewCount { revision: u64, count: usize },
    /// 【终端】【停止回执】退出前收到守护进程停止请求的处理结果
    BotStoppedForQuit { stopped: bool },
    /// 【常驻 Bot】【子会话】当前打开的 Worker 增量快照
    ChildSnapshot(Box<super::child_sync::ChildSnapshot>),
    WorkerControl {
        bot: String,
        worker: String,
        rpc: Option<serde_json::Value>,
        error: Option<String>,
    },
    /// 【常驻 Bot】【发送回执】按原始 Bot、Worker 和请求编号确认草稿
    WorkerSent {
        bot_id: String,
        worker_id: String,
        request_id: Option<u64>,
        prompt: String,
        ok: bool,
        message: String,
    },
    /// 后台轮询产出的最新 Bots 清单与守护进程在线状态
    BotsRefreshed(Vec<CachedBotEntry>),
    /// 后台轮询产出的在线 Bot 下属守护进程 Worker 快照（按小写 `bot_id` 索引）
    BotWorkersRefreshed(HashMap<String, Vec<WorkerSummary>>),
    /// 单个 Bot 刚上线附着后的即时下属 Worker 快照（避免等待 5 秒周期）
    SingleBotWorkersRefreshed {
        bot_id: String,
        workers: Vec<WorkerSummary>,
    },
    /// 异步 `ensure_daemon_running` + `start_bot` 已就绪，交由主线程先注册后端句柄再启动事件转发（零时序竞态）
    BotClientReady {
        backend_id: u64,
        slot_key: String,
        bot_id: String,
        bot_name: String,
        client: AttachClient,
    },
    /// 后台启动或附着常驻 Bot 失败
    BotAttachFailed {
        backend_id: u64,
        slot_key: String,
        bot_id: String,
        error: String,
    },
    /// 来自 `sai daemon` 的外部宿主控制指令（用于 Bot 纳管或跨端驱动当前普通/ACP 会话）
    HostCommand(sai_server::protocol::host_bridge::HostBridgeDownstream),
}

/// 启动后台低频 Bots 状态同步协程（每 5 秒非阻塞合并磁盘 BotStore 与本机 `sai daemon` 在线态）。
///
/// 参数:
/// - `enabled`: 非 demo 模式下启用
/// - `tx`: 事件回传通道
pub fn spawn_bots_sidebar_watcher(enabled: bool, tx: mpsc::UnboundedSender<DaemonAttachEvent>) {
    if !enabled {
        return;
    }
    tokio::spawn(async move {
        loop {
            let (list, workers_by_bot) = collect_bots_and_workers_snapshot().await;
            if tx.send(DaemonAttachEvent::BotsRefreshed(list)).is_err() {
                break;
            }
            if tx
                .send(DaemonAttachEvent::BotWorkersRefreshed(workers_by_bot))
                .is_err()
            {
                break;
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

/// 在线 Bot 运行态摘要映射表（`bot_id -> (online, active_workers)`）。
type BotRuntimeMap = HashMap<String, (bool, usize)>;

/// 在线 Bot 下属 Worker 摘要映射表（规范小写 `bot_id -> Vec<WorkerSummary>`）。
type BotWorkersMap = HashMap<String, Vec<WorkerSummary>>;

/// 异步采集全部已配置 Bot 状态及在线 Bot 在守护进程中托管的子 Worker 清单（带超时上限，绝不阻塞）。
///
/// 返回:
/// - `(Bot 侧栏缓存列表, 按小写 bot_id 索引的 WorkerSummary 列表)`
async fn collect_bots_and_workers_snapshot() -> (Vec<CachedBotEntry>, BotWorkersMap) {
    let profiles = tokio::task::spawn_blocking(|| {
        BotStore::default_store().list_bots().unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    if profiles.is_empty() {
        return (Vec::new(), HashMap::new());
    }

    let (runtime_map, workers_by_bot): (BotRuntimeMap, BotWorkersMap) =
        match tokio::time::timeout(Duration::from_millis(600), async {
        let client = AttachClient::discover(None).await.ok()?;
        let runtimes = client.list_bot_runtimes().await.ok()?;
        let mut rmap = HashMap::new();
        let mut wmap = HashMap::new();
        for r in runtimes {
            let online = r.online;
            let bid = r.bot_id.clone();
            rmap.insert(r.bot_id, (online, r.active_workers));
            if online
                && let Ok(snap) = client.list_bot_workers(&bid).await
            {
                wmap.insert(bid.to_ascii_lowercase(), snap.workers);
            }
        }
        Some((rmap, wmap))
    })
    .await
    {
        Ok(Some(pair)) => pair,
        _ => (HashMap::new(), HashMap::new()),
    };

    let entries = profiles
        .into_iter()
        .map(|p| {
            let (online, active_workers) = runtime_map
                .get(&p.config.id)
                .copied()
                .unwrap_or((false, 0));
            CachedBotEntry {
                bot_id: p.config.id,
                name: p.config.name,
                online,
                active_workers,
            }
        })
        .collect();
    (entries, workers_by_bot)
}

impl App {
    /// 绑定后台 Daemon 附着事件通道，并立即预热一次本地磁盘 Bot 列表（零网络阻塞）。
    pub fn attach_daemon_tx(&mut self, tx: mpsc::UnboundedSender<DaemonAttachEvent>) {
        self.personal_live.daemon_tx = Some(tx);
        if self.personal_live.cached_bots.is_empty()
            && let Ok(list) = BotStore::default_store().list_bots()
        {
            self.personal_live.cached_bots = list
                .into_iter()
                .map(|p| CachedBotEntry {
                    bot_id: p.config.id,
                    name: p.config.name,
                    online: false,
                    active_workers: 0,
                })
                .collect();
        }
    }

    /// 【Personal Agent】【进入常驻 Bot 会话】自动在后台拉起 `sai daemon` 并附着 `bot_<id>`
    /// 到完整 TUI 并行会话槽位；关闭前台 `sai` 仅断开客户端流，后台 Bot 持续工作，随时可回来看历史。
    ///
    /// 参数:
    /// - `bot_id`: 目标 Bot 标识
    pub fn enter_daemon_bot_session(&mut self, bot_id: &str) {
        let trimmed = bot_id.trim();
        if trimmed.is_empty() {
            return;
        }
        let profile = match BotStore::default_store().load_bot(trimmed) {
            Ok(Some(p)) => p,
            Ok(None) => {
                self.toast(
                    format!("未找到 Bot `{trimmed}`（可先在 /bots 中创建）"),
                    true,
                );
                return;
            }
            Err(err) => {
                self.toast(format!("读取 Bot `{trimmed}` 失败：{err}"), true);
                return;
            }
        };

        let bid = profile.config.id.clone();
        let bname = profile.config.name.clone();
        let slot_key = bot_session_key(&bid);

        // 1. 若当前前台已附着该常驻 Bot，无需重复建连
        if self.active_slot_key().as_deref() == Some(slot_key.as_str())
            && self.active_backend_id != 0
        {
            self.toast(format!("当前已在常驻 Bot「{bname}」会话中"), false);
            return;
        }

        // 2. 若后台并行槽位已附着该 Bot，O(1) 瞬间切回前台
        if self.parallel_sessions.contains_key(&slot_key) {
            self.switch_or_load_session(slot_key);
            return;
        }

        // 3. 离线/测试/无异步通道环境回退本地直连绑定
        let Some(daemon_tx) = self.personal_live.daemon_tx.clone() else {
            if let Err(err) = self.bind_active_bot(Some(&bid)) {
                self.toast(err, true);
            }
            return;
        };
        if self.workers.event_tx.is_none() {
            if let Err(err) = self.bind_active_bot(Some(&bid)) {
                self.toast(err, true);
            }
            return;
        }

        // 4. 驻留原普通会话，初始化前台常驻 Bot 附着槽位并后台异步建连（零 UI 卡顿）
        let target_cwd = profile
            .config
            .workspaces
            .first()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.cwd.clone());
        let backend_id = self.workers.alloc_backend_id_for_slot(
            slot_key.clone(),
            "daemon".into(),
            format!("daemon:{slot_key}"),
        );
        self.park_foreground_session(false);
        self.clear_foreground_for_new_load(Some(slot_key.clone()), target_cwd.clone());
        self.active_backend_id = backend_id;
        self.active_bot = Some((bid.clone(), bname.clone()));
        self.transcript.session_id = Some(slot_key.clone());
        self.toast(
            format!("正在后台上线并接入常驻 Bot「{bname}」({bid})…"),
            false,
        );

        tokio::spawn(async move {
            let cwd_path = PathBuf::from(&target_cwd);
            let client = match ensure_daemon_running(Some(cwd_path.as_path())).await {
                Ok(c) => c,
                Err(err) => {
                    let _ = daemon_tx.send(DaemonAttachEvent::BotAttachFailed {
                        backend_id,
                        slot_key,
                        bot_id: bid,
                        error: err.to_string(),
                    });
                    return;
                }
            };
            if let Err(err) = client.start_bot(&bid).await {
                let _ = daemon_tx.send(DaemonAttachEvent::BotAttachFailed {
                    backend_id,
                    slot_key,
                    bot_id: bid,
                    error: format!("上线常驻 Bot 失败：{err}"),
                });
                return;
            }
            let client_for_workers = client.clone();
            let bid_for_workers = bid.clone();
            let _ = daemon_tx.send(DaemonAttachEvent::BotClientReady {
                backend_id,
                slot_key,
                bot_id: bid,
                bot_name: bname,
                client,
            });
            // 上线后立即补推一次该 Bot 的下属 Worker 与在线态，避免等待 5 秒轮询周期
            if let Ok(snap) = client_for_workers.list_bot_workers(&bid_for_workers).await {
                let _ = daemon_tx.send(DaemonAttachEvent::SingleBotWorkersRefreshed {
                    bot_id: bid_for_workers,
                    workers: snap.workers,
                });
            }
            let (list, workers_by_bot) = collect_bots_and_workers_snapshot().await;
            let _ = daemon_tx.send(DaemonAttachEvent::BotsRefreshed(list));
            let _ = daemon_tx.send(DaemonAttachEvent::BotWorkersRefreshed(workers_by_bot));
        });
    }

    /// 消费后台常驻 Bot 附着与侧栏刷新事件。
    pub fn handle_daemon_attach_event(&mut self, ev: DaemonAttachEvent) {
        match ev {
            DaemonAttachEvent::BotStoppedForQuit { stopped } => self.finish_bot_quit(stopped),
            DaemonAttachEvent::WorkerControl {
                bot,
                worker,
                rpc,
                error,
            } => self.finish_worker_control(bot, worker, rpc, error),
            DaemonAttachEvent::ReviewCount {revision,count} => {
                if self.personal_live.inbox_revision == revision {
                    self.personal_live.pending_inbox_count = count;
                    if let Some(hub) = self.personal_hub.as_mut() {
                        hub.refresh();
                        self.personal_live.pending_inbox_count = hub.inbox_items.len();
                    }
                }
            }
            DaemonAttachEvent::ChildSnapshot(update) => self.apply_child_snapshot(*update),
            DaemonAttachEvent::WorkerSent {
                bot_id,
                worker_id,
                request_id,
                prompt,
                ok,
                message,
            } => {
                self.finish_child_send(&bot_id, &worker_id, request_id, &prompt, ok, message);
            }
            DaemonAttachEvent::BotsRefreshed(list) => {
                self.personal_live.cached_bots = list;
            }
            DaemonAttachEvent::BotWorkersRefreshed(workers_by_bot) => {
                self.personal_live.cached_bot_workers = workers_by_bot;
            }
            DaemonAttachEvent::SingleBotWorkersRefreshed { bot_id, workers } => {
                self.personal_live
                    .cached_bot_workers
                    .insert(bot_id.to_ascii_lowercase(), workers);
            }
            DaemonAttachEvent::BotClientReady {
                backend_id,
                slot_key,
                bot_id,
                bot_name,
                client,
            } => {
                // 1. 主线程先同步注册 BackendHandle，再启动 raw_rx -> worker_event_rx 转发，
                //    保证 Initialized 到达时 client_for_backend(backend_id) 必然就绪、不丢 LoadSession
                let Some(agg_ev_tx) = self.workers.event_tx.clone() else {
                    return;
                };
                let (raw_tx, mut raw_rx) = mpsc::unbounded_channel::<AcpEvent>();
                self.personal_live.daemon_client = Some(client.clone());
                let handle = spawn_daemon_backend(client, raw_tx);
                self.workers.register_custom_backend(backend_id, handle);
                tokio::spawn(async move {
                    while let Some(ev) = raw_rx.recv().await {
                        if agg_ev_tx.send((backend_id, ev)).is_err() {
                            break;
                        }
                    }
                });
                if let Some(entry) = self
                    .personal_live
                    .cached_bots
                    .iter_mut()
                    .find(|b| b.bot_id == bot_id)
                {
                    entry.online = true;
                }
                if self.active_backend_id == backend_id {
                    self.toast(
                        format!("已连接「{bot_name}」，关闭窗口后继续运行"),
                        false,
                    );
                }
                let _ = slot_key;
            }
            DaemonAttachEvent::BotAttachFailed {
                backend_id,
                slot_key,
                bot_id,
                error,
            } => {
                self.workers.backend_to_slot.remove(&backend_id);
                self.workers.backend_info.remove(&backend_id);
                if self.active_backend_id == backend_id {
                    self.connecting = false;
                    self.active_backend_id = 0;
                    self.pending_resume = None;
                } else if let Some(slot) = self.parallel_sessions.get_mut(&slot_key) {
                    slot.connecting = false;
                }
                self.toast(format!("接入 Bot `{bot_id}` 失败：{error}"), true);
            }
            DaemonAttachEvent::HostCommand(cmd) => {
                self.handle_daemon_host_command(cmd);
            }
        }
    }

    /// 汇总供右侧边栏「Bots」独立分区展示的实时条目列表（零磁盘 I/O，纯内存合并在线态与当前焦点）。
    pub fn build_sidebar_bots(&self) -> Vec<SidebarBotItem> {
        let fg_slot = self.active_slot_key();
        let mut out: Vec<SidebarBotItem> = self
            .personal_live
            .cached_bots
            .iter()
            .map(|b| {
                let slot_key = bot_session_key(&b.bot_id);
                let is_fg = fg_slot.as_deref() == Some(slot_key.as_str())
                    || self
                        .active_bot
                        .as_ref()
                        .is_some_and(|(id, _)| id == &b.bot_id);
                let status = if is_fg {
                    self.current_session_live_status()
                } else if let Some(slot) = self.parallel_sessions.get(&slot_key) {
                    slot.live_status()
                } else if b.online {
                    SessionLiveStatus::ActiveIdle { unread_done: false }
                } else {
                    SessionLiveStatus::Inactive
                };
                SidebarBotItem {
                    bot_id: b.bot_id.clone(),
                    name: b.name.clone(),
                    online: b.online || is_fg || self.parallel_sessions.contains_key(&slot_key),
                    active_workers: b.active_workers,
                    is_current: is_fg,
                    status,
                }
            })
            .collect();

        // 若当前绑定了尚未进入缓存的新 Bot，兜底补入一行确保侧栏立即可见
        if let Some((cur_id, cur_name)) = &self.active_bot
            && !out.iter().any(|b| b.bot_id == *cur_id)
        {
            out.insert(
                0,
                SidebarBotItem {
                    bot_id: cur_id.clone(),
                    name: cur_name.clone(),
                    online: true,
                    active_workers: 0,
                    is_current: true,
                    status: self.current_session_live_status(),
                },
            );
        }

        // 当前焦点与在线 Bot 置顶，其余按名称稳定排序
        out.sort_by(|a, b| {
            b.is_current
                .cmp(&a.is_current)
                .then_with(|| b.online.cmp(&a.online))
                .then_with(|| a.bot_id.cmp(&b.bot_id))
        });
        out
    }
}
