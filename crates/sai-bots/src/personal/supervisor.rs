//! 【个人助手】【生命周期】仅管理显式启动的机器人，不从历史运行清单启动任务或重放消息。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::{Result, bail};
use tokio::sync::broadcast;

use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::kernel::ai::{HttpLlmClient, LlmClient};
use sai_core::kernel::personal::BotRuntimeScheduler;
use sai_core::worker::WorkerSummary;

use crate::hub::SessionHub;
use crate::hub::bot_hooks::bot_session_key;

use super::bot_actor::{
    BotActorDeps, BotActorHandle, BotInboundMessage, BotOutboundEvent, BotRuntimeStatus,
};
use super::worker_bridge::UnifiedWorkerBridge;

const STOP_LIMIT: Duration = Duration::from_secs(10);

/// 常驻 `BotSupervisor`（挂载在 `PersonalDaemonService` 与 `ServerAppState` 上，为单一真源）。
pub struct BotSupervisor {
    scheduler: BotRuntimeScheduler,
    hub: Arc<SessionHub>,
    worker_bridge: UnifiedWorkerBridge,
    llm: Arc<dyn LlmClient>,
    launch: BuiltinLaunchConfig,
    default_cwd: PathBuf,
    debounce_ms: u64,
    closing: RwLock<bool>,
    starts: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    actors: Mutex<HashMap<String, BotActorHandle>>,
    outbound_tx: broadcast::Sender<BotOutboundEvent>,
}

impl BotSupervisor {
    /// 【个人助手】【初始化】仅创建共享子任务运行时，机器人须单独启动。
    ///
    /// 参数:
    /// - `scheduler`: Personal Agent 磁盘仓储与调度协调器
    /// - `hub`: 统一 `SessionHub`
    /// - `llm`: 可选 LLM 客户端覆盖（测试可注入脚本桩模型）
    /// - `launch`: 基础内置内核启动配置（不含 Bot 的 `selfDeny`，确保下派 Worker 权限完整）
    /// - `default_cwd`: 默认工作区目录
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
        debounce_ms: u64,
    ) -> Arc<Self> {
        let worker_bridge = UnifiedWorkerBridge::new(Arc::clone(&hub), launch.clone());
        let (outbound_tx, _) = broadcast::channel::<BotOutboundEvent>(256);
        Arc::new(Self {
            scheduler,
            hub,
            worker_bridge,
            llm: llm.unwrap_or_else(|| Arc::new(HttpLlmClient::new())),
            launch,
            default_cwd,
            debounce_ms,
            closing: RwLock::new(false),
            starts: Mutex::new(HashMap::new()),
            actors: Mutex::new(HashMap::new()),
            outbound_tx,
        })
    }

    /// 【个人助手】【启停互斥】按规范编号 id 返回独立控制锁，不阻塞其他机器人的启停。
    fn lifecycle(&self, id: &str) -> Arc<Mutex<()>> {
        self.starts
            .lock()
            .expect("启停锁中毒")
            .entry(id.to_owned())
            .or_default()
            .clone()
    }

    /// 【个人助手】【显式启动】按 bot_id 加载已启用的机器人，返回其固定会话编号，旧实例未退出时拒绝替换。
    pub fn start_bot(&self, bot_id: &str) -> Result<String> {
        let clean_id = bot_id.trim().to_ascii_lowercase();
        let gate = self.lifecycle(&clean_id);
        let _guard = gate.lock().expect("启停锁中毒");
        let closing = self.closing.read().expect("停机锁中毒");
        if *closing {
            bail!("服务正在停止");
        }
        if let Some(actor) = self.actors.lock().expect("actors 锁中毒").get(&clean_id) {
            if actor.accepting() {
                return Ok(actor.session_id().to_owned());
            }
            if !actor.stopped() {
                bail!("Bot 正在停止，请等待本次停止完成");
            }
        }
        let Some(profile) = self.scheduler.bots.load_bot(&clean_id)? else {
            bail!("未找到 Bot `{clean_id}`");
        };
        if !profile.config.enabled {
            bail!("Bot 已停用，请先在设置中启用");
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

    /// 【个人助手】【显式停止】按 bot_id 通知原实例，返回是否已停止。等待超时仍保留旧实例，禁止并行接管。
    pub async fn stop_bot(&self, bot_id: &str) -> Result<bool> {
        let id = bot_id.trim().to_ascii_lowercase();
        let actor = {
            let gate = self.lifecycle(&id);
            let _guard = gate.lock().expect("启停锁中毒");
            let Some(actor) = self.actors.lock().expect("actors 锁中毒").get(&id).cloned()
            else {
                return Ok(false);
            };
            if actor.stopped() {
                return Ok(false);
            }
            actor.shutdown();
            actor
        };
        // 【个人助手】【代次交接】调用端断开仅中止等待，原实例仍会完成注销
        if tokio::time::timeout(STOP_LIMIT, actor.wait_stopped())
            .await
            .is_err()
        {
            bail!("Bot 仍在停止，尚未确认退出");
        }
        Ok(true)
    }

    /// 暂停或恢复指定在线 Bot 的外部入站消费。
    pub fn set_bot_paused(&self, bot_id: &str, paused: bool) -> bool {
        self.get_actor(bot_id).is_some_and(|a| a.set_paused(paused))
    }

    /// 向指定 Bot 非阻塞投递一条用户入站消息，仅投递已上线 Bot，不隐式启动新内核。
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
        let actor = self
            .get_actor(&clean_id)
            .ok_or_else(|| anyhow::anyhow!("Bot `{clean_id}` 当前未在线，不会自动启动"))?;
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

        // 1. 仅定位已上线目标父 Bot，不在网页请求路径中隐式启动新内核
        let actor = self
            .get_actor(&clean_bot)
            .ok_or_else(|| anyhow::anyhow!("Bot `{clean_bot}` 当前未在线，不会自动启动"))?;

        // 2. 【个人助手】【回报归属】核对当前父会话后再使用规范编号，展示名不能替代任务身份
        let parent = actor.session_id();
        let worker = self
            .worker_bridge
            .list_worker_summaries(Some(parent))
            .into_iter()
            .find(|w| {
                w.worker_id == clean_wid
                    || (!WorkerSummary::is_reserved_id(&clean_wid)
                        && w.session_id.as_deref() == Some(&clean_wid))
            })
            .ok_or_else(|| anyhow::anyhow!("该机器人下没有此任务"))?;
        let clean_wid = worker.worker_id;
        let resolved_name = worker_name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(worker.name);
        let redacted = self.scheduler.secrets.redact_output(trimmed_msg);
        let norm_kind = match kind.trim().to_ascii_lowercase().as_str() {
            "question" | "blocker" | "done" | "error" | "progress" => {
                kind.trim().to_ascii_lowercase()
            }
            _ => "progress".to_owned(),
        };

        // 3. 同步更新已纳管 Worker 的最新中期汇报预览，取出近期人工接管消息并立即非阻塞唤醒父 Bot
        let recent_user_messages = self
            .worker_bridge
            .record_mid_turn_report(parent, &clean_wid, &norm_kind, &redacted);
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
            guard
                .iter()
                .filter(|(_, v)| v.accepting())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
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
            .iter()
            .filter(|(_, v)| v.accepting())
            .map(|(id, _)| id.clone())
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

    /// 【个人助手】【停机通知】不再接受新启动，通知每个已登记的实例，返回需要等待的句柄。
    pub(crate) fn shutdown_all(&self) -> Vec<BotActorHandle> {
        *self.closing.write().expect("停机锁中毒") = true;
        let actors: Vec<_> = self
            .actors
            .lock()
            .expect("actors 锁中毒")
            .values()
            .cloned()
            .collect();
        for actor in &actors {
            actor.shutdown();
        }
        self.worker_bridge.shutdown_all();
        actors
    }

    /// 【个人助手】【服务停机】无参数，同时等待各机器人收尾并回收运行时，避免按机器人数量累加等待期限。
    pub(crate) async fn shutdown_and_wait(&self) {
        let actors = self.shutdown_all();
        let stopped =
            futures_util::future::join_all(actors.iter().map(BotActorHandle::wait_stopped));
        let _ = tokio::time::timeout(STOP_LIMIT, stopped).await;
        self.worker_bridge.runtime().shutdown_and_wait().await;
    }

    /// 【个人助手】【查询实例】按 bot_id 返回仍接受命令的实例，停止中的实例不再接收入站消息。
    fn get_actor(&self, bot_id: &str) -> Option<BotActorHandle> {
        let clean = bot_id.trim().to_ascii_lowercase();
        self.actors
            .lock()
            .expect("actors 锁中毒")
            .get(&clean)
            .filter(|actor| actor.accepting())
            .cloned()
    }
}
