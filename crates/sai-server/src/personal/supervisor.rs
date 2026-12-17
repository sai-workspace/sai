//! 【Personal Agent】【常驻 Bot 生命周期监管器】统一管理守护进程内全部在线 `BotActor`：
//! 1. 启动时执行崩溃/孤儿 Worker 对账（读取 `runtime_manifest.json`，未优雅停机残留的运行中
//!    Worker 标记为 `interrupted (execution=unknown)` 并投递给所属 Bot，绝不盲目重跑有副作用任务）；
//! 2. 自动拉起所有 `enabled && auto_start` 的 Bot，支持 `start_bot`/`stop_bot`/`pause_bot` 单控；
//! 3. 统一对外提供入站投递、出站事件订阅（微信/推送/TUI/Winc）与优雅停机断点写入。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::kernel::ai::{HttpLlmClient, LlmClient};
use sai_core::kernel::personal::BotRuntimeScheduler;
use sai_core::worker::WorkerSummary;
use sai_core::worker::runtime::WorkerRuntimeEvent;

use crate::hub::SessionHub;
use crate::hub::bot_hooks::bot_session_key;

use super::bot_actor::{
    BotActorDeps, BotActorHandle, BotInboundMessage, BotOutboundEvent, BotRuntimeStatus,
};
use super::bot_mailbox::write_json_atomic;
use super::worker_bridge::UnifiedWorkerBridge;

/// 上次守护进程运行态清单（用于重启后崩溃对账与孤儿 Worker 识别）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RuntimeManifest {
    clean_shutdown: bool,
    updated_at: Option<DateTime<Utc>>,
    active_workers: Vec<WorkerSummary>,
}

/// 常驻 `BotSupervisor`（挂载在 `PersonalDaemonService` 与 `ServerAppState` 上，为单一真源）。
pub struct BotSupervisor {
    scheduler: BotRuntimeScheduler,
    hub: Arc<SessionHub>,
    worker_bridge: UnifiedWorkerBridge,
    llm: Arc<dyn LlmClient>,
    launch: BuiltinLaunchConfig,
    default_cwd: PathBuf,
    manifest_path: PathBuf,
    debounce_ms: u64,
    reconciled: AtomicBool,
    starts: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    actors: Mutex<HashMap<String, BotActorHandle>>,
    outbound_tx: broadcast::Sender<BotOutboundEvent>,
}

impl BotSupervisor {
    /// 创建并初始化 `BotSupervisor`，自动执行崩溃孤儿 Worker 对账。
    ///
    /// 参数:
    /// - `scheduler`: Personal Agent 磁盘仓储与调度协调器
    /// - `hub`: 统一 `SessionHub`
    /// - `llm`: 可选 LLM 客户端覆盖（测试可注入脚本桩模型）
    /// - `launch`: 基础内置内核启动配置（不含 Bot 的 `selfDeny`，确保下派 Worker 权限完整）
    /// - `default_cwd`: 默认工作区目录
    /// - `manifest_path`: 运行态清单路径（用于优雅停机与崩溃恢复对账）
    /// - `debounce_ms`: 外部 IM 入站防抖合批窗口（毫秒）
    ///
    /// 返回:
    /// - `Arc<BotSupervisor>`
    pub fn new(
        scheduler: BotRuntimeScheduler,
        hub: Arc<SessionHub>,
        llm: Option<Arc<dyn LlmClient>>,
        launch: BuiltinLaunchConfig,
        default_cwd: PathBuf,
        manifest_path: PathBuf,
        debounce_ms: u64,
    ) -> Arc<Self> {
        let worker_bridge = UnifiedWorkerBridge::new(Arc::clone(&hub), launch.clone());
        let (outbound_tx, _) = broadcast::channel::<BotOutboundEvent>(256);
        let sup = Arc::new(Self {
            scheduler,
            hub,
            worker_bridge,
            llm: llm.unwrap_or_else(|| Arc::new(HttpLlmClient::new())),
            launch,
            default_cwd,
            manifest_path,
            debounce_ms,
            reconciled: AtomicBool::new(false),
            starts: Mutex::new(HashMap::new()),
            actors: Mutex::new(HashMap::new()),
            outbound_tx,
        });

        // 1. 监听 Worker 快照变更并同步刷新运行态清单，便于异常崩毁后重启精确对账
        let mut ev_rx = sup.worker_bridge.subscribe_events();
        let sup_weak = Arc::downgrade(&sup);
        tokio::spawn(async move {
            while let Ok(ev) = ev_rx.recv().await {
                if let WorkerRuntimeEvent::SnapshotsChanged(snaps) = ev
                    && let Some(strong) = sup_weak.upgrade()
                    && strong.reconciled.load(Ordering::Acquire)
                {
                    let summaries: Vec<WorkerSummary> =
                        snaps.into_iter().map(|s| s.summary).collect();
                    strong.persist_manifest(false, summaries);
                }
            }
        });

        sup
    }

    /// 【启动引导】【自动上线与崩溃对账】扫描并恢复所有 `enabled && auto_start` 的 Bot，
    /// 并将上次异常退出遗留的未完成 Worker 以 `interrupted (execution=unknown)` 回报所属 Bot。
    ///
    /// 返回:
    /// - 本次成功上线的 Bot ID 列表
    pub fn start_auto_bots(&self) -> Vec<String> {
        let orphans = self.collect_crash_orphans();
        self.persist_manifest(false, Vec::new());
        self.reconciled.store(true, Ordering::Release);

        let mut started = Vec::new();
        if let Ok(bots) = self.scheduler.bots.list_bots() {
            for profile in bots {
                if profile.config.enabled && profile.config.auto_start {
                    let id = profile.config.id.clone();
                    if self.start_bot(&id).is_ok() {
                        started.push(id);
                    }
                }
            }
        }

        // 把上次崩溃遗留的孤儿 Worker 汇报给对应已上线 Bot，由 Bot 核查现场后再决策
        for w in orphans {
            let bot_id = w
                .parent_session_id
                .strip_prefix("bot_")
                .or_else(|| w.parent_session_id.strip_prefix("bot:"))
                .unwrap_or(&w.parent_session_id)
                .to_owned();
            if let Some(actor) = self.get_actor(&bot_id) {
                actor.inject_worker_event(WorkerRuntimeEvent::TurnFinished {
                    worker_id: w.worker_id,
                    parent_session_id: bot_session_key(&bot_id),
                    name: w.name,
                    status: "interrupted".into(),
                    summary: format!(
                        "上次守护进程异常中断，该 Worker（工作区: {}）执行结果未知（execution=unknown）。请先核查仓库或文件状态后再决定是否重派，切勿盲目重复执行不可逆操作。",
                        w.cwd
                    ),
                    error: None,
                    changed_files: w.changed_files,
                    diff_stat: w.diff_stat,
                    artifact_path: w.artifact_path,
                    recent_user_messages: Vec::new(),
                });
            }
        }
        started
    }

    /// 启动单个指定 Bot 并将其接入 `SessionHub` 与 IM 事件总线（已在线时幂等返回）。
    ///
    /// 参数:
    /// - `bot_id`: 目标 Bot 标识
    ///
    /// 返回:
    /// - 该 Bot 在 `SessionHub` 中的规范会话键（`bot:<id>`）
    pub fn start_bot(&self, bot_id: &str) -> Result<String> {
        let clean_id = bot_id.trim().to_ascii_lowercase();
        if let Some(existing) = self.get_actor(&clean_id) {
            return Ok(existing.session_id().to_owned());
        }
        let Some(profile) = self.scheduler.bots.load_bot(&clean_id)? else {
            bail!("未找到 Bot `{clean_id}`");
        };
        if !profile.config.enabled {
            bail!("Bot 已停用，请先在设置中启用");
        }
        // 【个人助手】【启动去重】仅串行化同一 Bot 的冷启动，多个设备同时打开仍只注册一个 Actor
        let start = self
            .starts
            .lock()
            .expect("启动锁中毒")
            .entry(clean_id.clone())
            .or_default()
            .clone();
        let _guard = start.lock().expect("启动锁中毒");
        if let Some(existing) = self.get_actor(&clean_id) {
            return Ok(existing.session_id().to_owned());
        }
        let handle = BotActorHandle::spawn(BotActorDeps {
            profile,
            scheduler: self.scheduler.clone(),
            hub: Arc::clone(&self.hub),
            worker_bridge: self.worker_bridge.clone(),
            llm: Arc::clone(&self.llm),
            launch: self.launch.clone(),
            default_cwd: self.default_cwd.clone(),
            outbound_tx: self.outbound_tx.clone(),
            debounce_ms: self.debounce_ms,
        })?;
        let sid = handle.session_id().to_owned();
        self.actors
            .lock()
            .expect("actors 锁中毒")
            .insert(clean_id, handle);
        Ok(sid)
    }

    /// 停止单个指定 Bot（不销毁磁盘会话历史与记忆，不影响其他在线 Bot）。
    pub fn stop_bot(&self, bot_id: &str) -> bool {
        let clean_id = bot_id.trim().to_ascii_lowercase();
        let removed = self.actors.lock().expect("actors 锁中毒").remove(&clean_id);
        if let Some(actor) = removed {
            actor.shutdown();
            true
        } else {
            false
        }
    }

    /// 暂停或恢复指定在线 Bot 的外部入站消费。
    pub fn set_bot_paused(&self, bot_id: &str, paused: bool) -> bool {
        self.get_actor(bot_id).is_some_and(|a| a.set_paused(paused))
    }

    /// 向指定 Bot 非阻塞投递一条用户入站消息（若配置已启用且尚未启动，自动按需拉起）。
    pub fn deliver_inbound(&self, bot_id: &str, msg: BotInboundMessage) -> Result<()> {
        let clean_id = bot_id.trim().to_ascii_lowercase();
        // 1. 【个人助手】【渠道准入】先检查磁盘配置，已停用的渠道不能触发冷启动
        let profile = self
            .scheduler
            .bots
            .load_bot(&clean_id)?
            .ok_or_else(|| anyhow::anyhow!("Bot 不存在"))?;
        if !profile.config.enabled
            || (msg.channel == "wechat" && !profile.config.preferences.wechat_enabled)
        {
            bail!("Bot 或微信接入已停用");
        }
        let actor = match self.get_actor(&clean_id) {
            Some(a) => a,
            None => {
                self.start_bot(&clean_id)?;
                self.get_actor(&clean_id)
                    .ok_or_else(|| anyhow::anyhow!("拉起 Bot `{clean_id}` 失败"))?
            }
        };
        if !actor.send_inbound(msg) {
            bail!("Bot `{clean_id}` 信箱已关闭");
        }
        Ok(())
    }

    /// 【网页对话】【任务审批】接收 Bot、任务、请求和单次授权选项，返回邮箱内最终核对结果。
    pub(crate) async fn answer_current_approval(
        &self,
        id: &str,
        worker: String,
        request: String,
        option: Option<String>,
    ) -> bool {
        let Some(actor) = self.get_actor(id) else {
            return false;
        };
        let (result, rx) = tokio::sync::oneshot::channel();
        actor.submit_approval(super::bot_worker_approval::CheckedApproval {
            worker,
            request,
            option,
            result,
        }) && matches!(
            tokio::time::timeout(std::time::Duration::from_secs(2), rx).await,
            Ok(Ok(true))
        )
    }

    /// 放行或拒绝指定 Bot 下属 Worker 的挂起权限审批。
    pub fn answer_worker_approval(
        &self,
        bot_id: &str,
        worker_id: String,
        allow: bool,
        option_id: Option<String>,
    ) -> Result<()> {
        let actor = self
            .get_actor(bot_id)
            .ok_or_else(|| anyhow::anyhow!("Bot `{bot_id}` 当前未在线"))?;
        if !actor.answer_worker_approval(worker_id, allow, option_id) {
            bail!("投递 Worker 审批答复失败");
        }
        Ok(())
    }

    /// 【Personal Agent】【接收 Worker 轮次中 CLI 汇报】供 `POST /api/v1/bots/{id}/workers/report` 调用：
    /// 自动脱敏、解析 Worker 展示名、刷新状态快照并立即唤醒/插话目标父 Bot。
    ///
    /// 参数:
    /// - `bot_id`: 目标父 Bot ID
    /// - `worker_id`: 上报方 Worker ID（如 `wa-1` / `w-1`）
    /// - `worker_name`: 可选显示名称（缺省自动按 `worker_id` 反查）
    /// - `kind`: 上报类别（`progress` / `question` / `blocker` / `done` / `error`）
    /// - `message`: 汇报正文
    /// - `changed_files`: 可选改动文件列表
    /// - `artifact_path`: 可选产物路径
    ///
    /// 返回:
    /// - 投递成功返回可读确认提示文本
    #[allow(clippy::too_many_arguments)]
    pub fn deliver_worker_report(
        &self,
        bot_id: &str,
        worker_id: String,
        worker_name: Option<String>,
        kind: String,
        message: String,
        changed_files: Vec<String>,
        artifact_path: Option<String>,
    ) -> Result<String> {
        let clean_bot = bot_id.trim().to_ascii_lowercase();
        if clean_bot.is_empty() {
            bail!("缺少目标 Bot ID");
        }
        let trimmed_msg = message.trim();
        if trimmed_msg.is_empty() {
            bail!("汇报正文不能为空");
        }
        let clean_wid = worker_id.trim().to_owned();
        if clean_wid.is_empty() {
            bail!("缺少 Worker ID");
        }

        // 1. 按需拉起或定位在线目标父 Bot
        let actor = match self.get_actor(&clean_bot) {
            Some(a) => a,
            None => {
                self.start_bot(&clean_bot)?;
                self.get_actor(&clean_bot)
                    .ok_or_else(|| anyhow::anyhow!("拉起目标 Bot `{clean_bot}` 失败"))?
            }
        };

        // 2. 自动补全 Worker 展示名称并对正文执行凭据脱敏
        let resolved_name = worker_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                self.worker_bridge
                    .list_worker_summaries(None)
                    .into_iter()
                    .find(|w| {
                        w.worker_id.eq_ignore_ascii_case(&clean_wid)
                            || w.session_id
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(&clean_wid))
                    })
                    .map(|w| w.name)
            })
            .unwrap_or_else(|| clean_wid.clone());
        let redacted = self.scheduler.secrets.redact_output(trimmed_msg);
        let norm_kind = match kind.trim().to_ascii_lowercase().as_str() {
            "question" | "blocker" | "done" | "error" | "progress" => {
                kind.trim().to_ascii_lowercase()
            }
            _ => "progress".to_owned(),
        };

        // 3. 同步更新已纳管 Worker 的最新中期汇报预览，取出近期人工接管消息并立即非阻塞唤醒父 Bot
        self.worker_bridge
            .record_mid_turn_report(&clean_wid, &norm_kind, &redacted);
        let recent_user_messages = self.worker_bridge.take_recent_human_messages(&clean_wid);
        if !actor.report_worker_mid_turn(
            clean_wid.clone(),
            resolved_name.clone(),
            norm_kind.clone(),
            redacted,
            changed_files,
            artifact_path,
            recent_user_messages,
        ) {
            bail!("目标 Bot `{clean_bot}` 信箱已关闭");
        }
        Ok(format!(
            "已向 Bot `{clean_bot}` 上报 Worker `{resolved_name}` ({clean_wid}) 的 {norm_kind} 信息"
        ))
    }

    /// 订阅全部在线 Bot 产出的出站回复、即时回执与审批卡片事件流。
    pub fn subscribe_outbound(&self) -> broadcast::Receiver<BotOutboundEvent> {
        self.outbound_tx.subscribe()
    }

    /// 返回统一的 `UnifiedWorkerBridge` 句柄（供控制面 API 与 `attach`/`detach` 使用）。
    pub fn worker_bridge(&self) -> &UnifiedWorkerBridge {
        &self.worker_bridge
    }

    /// 汇总所有已配置 Bot 的实时在线状态列表（包含未启动的离线 Bot）。
    pub async fn list_runtime_statuses(&self) -> Vec<BotRuntimeStatus> {
        let online_handles: Vec<(String, BotActorHandle)> = {
            let guard = self.actors.lock().expect("actors 锁中毒");
            guard.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        let mut by_id: HashMap<String, BotRuntimeStatus> = HashMap::new();
        // 【个人助手】【状态查询】各 Bot 独立应答，慢任务不能拖住其他联系人的状态刷新
        let results = futures_util::future::join_all(
            online_handles
                .into_iter()
                .map(|(id, handle)| async move { (id, handle.status().await) }),
        )
        .await;
        for (id, status) in results {
            if let Some(st) = status {
                by_id.insert(id, st);
            }
        }
        let mut out = Vec::new();
        if let Ok(profiles) = self.scheduler.bots.list_bots() {
            for p in profiles {
                if let Some(st) = by_id.remove(&p.config.id) {
                    out.push(st);
                } else {
                    out.push(BotRuntimeStatus {
                        bot_id: p.config.id.clone(),
                        name: p.config.name.clone(),
                        session_id: bot_session_key(&p.config.id),
                        role_mode: p.config.role_mode,
                        online: false,
                        paused: false,
                        auto_start: p.config.auto_start,
                        auto_connect_im: p.config.auto_connect_im,
                        active_workers: 0,
                        pending_approvals: 0,
                        session_entries: 0,
                        started_at: p.config.updated_at,
                    });
                }
            }
        }
        out.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| a.bot_id.cmp(&b.bot_id))
        });
        out
    }

    /// 列出所有当前在线且开启 `auto_connect_im` 的 Bot ID（供微信等 IM 桥接自动挂载身份）。
    pub fn online_im_bot_ids(&self) -> Vec<String> {
        let online_ids: Vec<String> = self
            .actors
            .lock()
            .expect("actors 锁中毒")
            .keys()
            .cloned()
            .collect();
        online_ids
            .into_iter()
            .filter(|id| {
                self.scheduler
                    .bots
                    .load_bot(id)
                    .ok()
                    .flatten()
                    .is_some_and(|p| {
                        p.config.enabled
                            && p.config.preferences.wechat_enabled
                            && p.config.auto_connect_im
                    })
            })
            .collect()
    }

    /// 优雅停机：写入 `clean_shutdown = true` 标记，关闭全部在线 BotActor 与 WorkerRuntime。
    pub fn shutdown_all(&self) {
        self.persist_manifest(true, Vec::new());
        let drained: Vec<BotActorHandle> = self
            .actors
            .lock()
            .expect("actors 锁中毒")
            .drain()
            .map(|(_, h)| h)
            .collect();
        for actor in drained {
            actor.shutdown();
        }
        self.worker_bridge.shutdown_all();
    }

    fn get_actor(&self, bot_id: &str) -> Option<BotActorHandle> {
        let clean = bot_id.trim().to_ascii_lowercase();
        self.actors
            .lock()
            .expect("actors 锁中毒")
            .get(&clean)
            .cloned()
    }

    fn collect_crash_orphans(&self) -> Vec<WorkerSummary> {
        let Ok(raw) = std::fs::read_to_string(&self.manifest_path) else {
            return Vec::new();
        };
        let Ok(manifest) = serde_json::from_str::<RuntimeManifest>(&raw) else {
            return Vec::new();
        };
        if manifest.clean_shutdown {
            return Vec::new();
        }
        manifest
            .active_workers
            .into_iter()
            .filter(|w| w.status == "running" || w.status == "waiting_permission")
            .collect()
    }

    fn persist_manifest(&self, clean_shutdown: bool, active_workers: Vec<WorkerSummary>) {
        let manifest = RuntimeManifest {
            clean_shutdown,
            updated_at: Some(Utc::now()),
            active_workers,
        };
        let _ = write_json_atomic(&self.manifest_path, &manifest);
    }
}
