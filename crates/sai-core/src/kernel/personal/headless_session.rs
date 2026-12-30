//! 【个人助手】【本地执行】为计划任务和已批准操作创建短生命周期会话，不使用前台工具权限。

use super::{AutomationKind, BotProfile, BotRuntimeScheduler, apply_bot_to_session_with_tools};
use crate::acp::AcpEvent;
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::adapter_host::AdapterHost;
use crate::kernel::adapter_prompt_inspect::build_user_llm_message;
use crate::kernel::adapter_runtime::build_loop_runtime;
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::loop_runner::{LoopRuntime, run_agent_turn};
use crate::kernel::agent::{ActiveTurnHandle, BuiltinSession, QueuedPromptEntry, TurnQueues};
use crate::kernel::ai::{LlmClient, LlmMessage, StopReason};
use crate::kernel::session::{SessionEntryKind, SessionTree};
use anyhow::{Result, ensure};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::{Mutex, mpsc, watch};

pub(super) struct HeadlessSession {
    pub runtime: LoopRuntime,
    pub session: Arc<Mutex<BuiltinSession>>,
    pub sid: String,
    pub(super) events: mpsc::UnboundedReceiver<AcpEvent>,
}

/// 【个人助手】【目录复核】接收调度器、当前档案和显式目录，返回许可范围内的规范工作目录。
pub(super) fn workspace(
    scheduler: &BotRuntimeScheduler,
    profile: &BotProfile,
    cwd: &str,
) -> Result<String> {
    ensure!(profile.config.enabled, "Bot 已停用");
    ensure!(
        profile.config.backend == "builtin",
        "本地执行仅支持内置后端"
    );
    let root = crate::paths::canonicalize_clean(Path::new(cwd))?;
    let guard = scheduler.build_guard_for_run(profile, AutomationKind::Routine, None, true);
    ensure!(
        root.is_dir() && root.parent().is_some() && guard.inside(&root, &root),
        "工作目录不在 Bot 授权工作区内"
    );
    Ok(root.to_string_lossy().into_owned())
}

impl HeadlessSession {
    /// 【个人助手】【装配会话】接收调度器、档案、画像、任务标识、客户端及启动参数，返回无前台依赖的独立运行环境。
    pub fn new(
        scheduler: &BotRuntimeScheduler,
        profile: &BotProfile,
        kind: AutomationKind,
        routine: Option<String>,
        llm: Arc<dyn LlmClient>,
        mut launch: BuiltinLaunchConfig,
        cwd: &str,
    ) -> Result<Self> {
        // 1. 禁止复用交互会话的桥接、输入预测、持久会话和外发通道
        let cwd = workspace(scheduler, profile, cwd)?;
        launch.ephemeral = true;
        launch.input_predictions = false;
        launch.memory_distill =
            Some(crate::kernel::session::memory_distill_config::MemoryDistillConfig::disabled());
        launch.models_path = launch.models_path.or_else(crate::paths::kernel_models_path);
        launch.worker_bridge = None;
        launch.im_runtime = None;
        if let Some(model) = &profile.config.model {
            launch.model = Some(model.clone());
            launch.provider = None;
        }
        let (tx, events) = mpsc::unbounded_channel();
        let (bg, _) = mpsc::unbounded_channel();
        // 无人值守时不等待交互响应，审批只能由守卫写入收件箱
        let (closed, _) = mpsc::unbounded_channel();
        let host = Arc::new(AdapterHost::new(closed));
        let runtime = build_loop_runtime(launch, Vec::new(), llm, None, host, tx, bg);
        let config = &runtime.config;
        // 【个人助手】【配置校验】无人值守时损坏的配置不能降级为默认工具权限
        config.reload_from_disk(false).map_err(anyhow::Error::msg)?;
        let (model, thinking) = config.with_registry(|reg| -> Result<_> {
            let selection = config.launch();
            let (model, level) = reg.select_model(
                selection.provider.as_deref(),
                selection.model.as_deref(),
                selection.thinking,
                None,
            )?;
            let thinking = model.clamp_thinking(level.unwrap_or_else(|| reg.default_thinking()));
            Ok((model, thinking))
        })?;
        let tree = SessionTree::new(cwd.clone(), None);
        let sid = tree.header.id.clone();
        let mut state = BuiltinSession::with_runtime_policy(
            tree,
            None,
            cwd,
            model,
            thinking,
            ExecutionMode::Default,
            &runtime.tools,
            config.agent_shell(),
            config.tool_policy(),
            config.skill_policy(),
            false,
            false,
        );
        // 2. 重新加载真实档案，配置变化时中止而不沿用旧计划
        let bound = apply_bot_to_session_with_tools(
            &mut state,
            scheduler,
            Some(&profile.config.id),
            kind,
            routine,
            true,
            &runtime.tools,
        )?;
        ensure!(
            bound.is_some_and(|p| p.config == profile.config),
            "Bot 配置已变化"
        );
        if let Some(guard) = &mut state.bot_guard {
            Arc::make_mut(guard).task_key = sid.clone();
        }
        state.auto_title_attempted = true;
        Ok(Self {
            runtime,
            session: Arc::new(Mutex::new(state)),
            sid,
            events,
        })
    }

    /// 【个人助手】【单轮执行】接收任务正文，返回最后一条完整回复；错误、截断、超时及未完成工具均不作为成功。
    pub async fn prompt(mut self, prompt: String) -> Result<String> {
        let entry = QueuedPromptEntry::new(1, build_user_llm_message(prompt, Vec::new()));
        let queues = Arc::new(TurnQueues::default());
        let (cancel_tx, cancel) = watch::channel(false);
        self.session.lock().await.active_turn = Some(ActiveTurnHandle {
            cancel_tx: cancel_tx.clone(),
            queues: queues.clone(),
        });
        // 1. 及时释放流式事件，只接受真实结束事件，不拼接工具调用前的中间说明
        let turn = run_agent_turn(
            self.runtime.clone(),
            self.session.clone(),
            entry,
            queues,
            cancel,
        );
        let mut finished = None;
        let deadline = tokio::time::sleep(Duration::from_secs(600));
        tokio::pin!(turn, deadline);
        loop {
            tokio::select! {
                () = &mut turn => break,
                () = &mut deadline, if !*cancel_tx.borrow() => { let _ = cancel_tx.send(true); }
                Some(ev) = self.events.recv() => {
                    if let AcpEvent::PromptFinished{prompt_id:1,stop_reason,..} = ev { finished=Some(stop_reason); }
                }
            }
        }
        while let Ok(ev) = self.events.try_recv() {
            if let AcpEvent::PromptFinished {
                prompt_id: 1,
                stop_reason,
                ..
            } = ev
            {
                finished = Some(stop_reason);
            }
        }
        // 2. 不让短会话遗留托管进程或代码执行环境
        self.runtime.background_tasks.stop_all().await;
        let service = self.session.lock().await.code_mode.clone();
        service.shutdown_all().await;
        let state = self.session.lock().await;
        ensure!(
            finished.as_deref() == Some("end_turn") && !*cancel_tx.borrow(),
            "任务未正常结束：{}",
            finished.as_deref().unwrap_or("未收到结束事件")
        );
        let path = state.tree.path_to_leaf();
        // 【个人助手】【工具结算】不得以模型的成功描述覆盖内核拒绝、失败或取消的操作
        ensure!(
            !path.iter().any(|entry| matches!(
                &entry.kind,
                SessionEntryKind::Message {
                    message: LlmMessage::ToolResult { is_error: true, .. }
                }
            )),
            "计划包含失败或未获准的工具调用"
        );
        let last = path.into_iter().rev().find_map(|entry| match &entry.kind {
            SessionEntryKind::Message { message } => Some(message),
            _ => None,
        });
        let Some(LlmMessage::Assistant(message)) = last else {
            anyhow::bail!("缺少最终回复")
        };
        let reply = message.joined_text();
        ensure!(
            message.stop_reason == StopReason::Stop
                && message.tool_calls().is_empty()
                && !reply.trim().is_empty(),
            "未收到完整的任务结果"
        );
        Ok(reply.trim().to_owned())
    }
}
