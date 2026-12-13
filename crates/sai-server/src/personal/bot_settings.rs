//! 【个人助手】【在线设置】集中处理 Bot 档案权限、会话执行模式与多端配置广播。

use super::bot_actor_loop::BotActorLoopState;
use anyhow::{Result, ensure};
use sai_core::acp::{AcpEvent, ConfigOption, SessionUpdate};
use sai_core::kernel::agent::BuiltinSession;
use sai_core::kernel::agent::hooks::ExecutionMode;
use sai_core::kernel::agent::loop_runner::LoopRuntime;
use sai_core::kernel::ai::ThinkingLevel;
use sai_core::kernel::personal::session_binding::sync_bot_permission;
use sai_core::kernel::personal::{BotPermissionMode, build_bot_persona_prompt};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// 【个人助手】【模式映射】接收客户端模式名，返回对应的 Bot 档案权限，拒绝未知选项。
fn permission(value: &str) -> Option<BotPermissionMode> {
    match value.trim().to_ascii_lowercase().as_str() {
        "plan" | "read_only" | "read-only" | "readonly" => Some(BotPermissionMode::ReadOnly),
        "ask" | "default" => Some(BotPermissionMode::Ask),
        "accept-edits" | "accept_edits" | "auto-edit" => Some(BotPermissionMode::AcceptEdits),
        "full" | "full_access" | "full-access" | "yolo" => Some(BotPermissionMode::FullAccess),
        _ => None,
    }
}

/// 【个人助手】【配置选项】接收运行环境和会话，返回与实际权限匹配的选项，保留客户端通用模式编号。
pub(super) fn options(runtime: &LoopRuntime, session: &BuiltinSession) -> Vec<ConfigOption> {
    let mut options = runtime.config.with_registry(|reg| {
        reg.build_config_options(&session.model, session.thinking, session.mode.as_str())
    });
    if let Some(mode) = options.iter_mut().find(|o| o.id == "mode") {
        mode.name = "权限模式".into();
        for choice in &mut mode.options {
            let (name, detail) = match ExecutionMode::parse(&choice.value) {
                Some(ExecutionMode::Default) => ("Ask", "修改文件和执行本机命令前询问"),
                Some(ExecutionMode::AcceptEdits) => ("Workspace", "允许项目编辑和所有者的常规命令"),
                Some(ExecutionMode::Yolo) => ("Full", "开放常规工具，高风险操作仍需确认"),
                Some(ExecutionMode::Plan) => ("Read only", "只读分析，禁止写入和执行命令"),
                None => continue,
            };
            choice.name = name.into();
            choice.description = detail.into();
        }
    }
    options
}

/// 【个人助手】【跨端同步】传入档案路径，返回变更通知；只发送失效信号，避免用旧通知覆盖新选择。
pub(super) fn watch_mode(path: PathBuf) -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        let mut stamp = None;
        let mut timer = tokio::time::interval(Duration::from_secs(1));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = tx.closed() => break,
                _ = timer.tick() => {
                    let Some(home) = path.parent() else { break };
                    let mut files = Vec::new();
                    for file in ["bot.json", "SOUL.md", "MEMORY.md", "skills"] {
                        files.push(tokio::fs::metadata(home.join(file)).await.ok().map(|m| (m.modified().ok(), m.len())));
                    }
                    let current = Some(files);
                    if current != stamp {
                        stamp = current;
                        let _ = tx.try_send(());
                    }
                }
            }
        }
    });
    rx
}

impl BotActorLoopState {
    /// 【个人助手】【更新权限】接收可选的新权限，保存或重新读取最新档案，返回是否发生实际变更。
    async fn sync_mode(&mut self, requested: Option<BotPermissionMode>) -> Result<bool> {
        // 1. 基于磁盘最新配置修改单个字段，写入失败时不向客户端发布新状态
        let bots = self.bots.clone();
        let id = self.profile.config.id.clone();
        let previous = self.profile.config.clone();
        let secrets = self
            .session
            .lock()
            .await
            .bot_guard
            .as_ref()
            .map(|g| g.secrets.clone());
        let (profile, persona) = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut profile = bots
                .load_bot(&id)?
                .ok_or_else(|| anyhow::anyhow!("Bot 已移除"))?;
            ensure!(profile.config.id == id, "Bot 档案标识不匹配");
            if let Some(mode) = requested
                && profile.config.permission_mode != mode
            {
                profile.config.permission_mode = mode;
                bots.save_config(&mut profile.config)?;
            }
            let mut persona = build_bot_persona_prompt(&profile);
            if let Some(broker) = secrets {
                persona = broker.redact_output(&persona);
            }
            Ok((profile, persona))
        })
        .await??;
        // 2. 【个人助手】【在线档案】保持当前会话工作目录和任务身份，更新后续消息的策略
        let cfg = &profile.config;
        let renamed = previous.name != cfg.name;
        let mut session = self.session.lock().await;
        if previous == *cfg && session.bot_persona_prompt.as_ref() == Some(&persona) {
            return Ok(false);
        }
        self.hub
            .push
            .configure_bot(&self.session_id, Some(cfg.preferences.notifications));
        if let Some(guard) = session.bot_guard.as_mut() {
            let guard = Arc::make_mut(guard);
            guard.bot_name.clone_from(&cfg.name);
            guard.max_concurrent_workers = cfg.max_concurrent_workers;
            guard.max_daily_worker_spawns = cfg.max_daily_worker_spawns;
            guard.workspaces.clone_from(&cfg.workspaces);
        }
        if previous.permission_mode != cfg.permission_mode
            || previous.role_mode != cfg.role_mode
            || previous.coordinator_self_deny != cfg.coordinator_self_deny
        {
            sync_bot_permission(&mut session, &profile, &self.runtime.tools);
        }
        if session.bot_persona_prompt.as_ref() != Some(&persona) {
            session.bot_persona_prompt = Some(persona);
            session.frozen_system_prompt = None;
        }
        drop(session);
        // 3. 【个人助手】【名称广播】沿用创建会话时的标题格式，不更改路由和历史记录
        if renamed {
            self.hub.ingest_bot_event(
                &self.session_id,
                &AcpEvent::Update {
                    session_id: self.session_id.clone(),
                    update: SessionUpdate::SessionTitle(format!("Bot: {}", cfg.name)),
                },
            );
        }
        self.profile = profile;
        Ok(true)
    }

    /// 【个人助手】【提问授权】无参数，按当前档案更新授权，读取失败时拒绝外部输入。
    pub(super) async fn refresh_access(&mut self) -> bool {
        match self.sync_mode(None).await {
            Ok(changed) => {
                if changed {
                    self.broadcast_settings().await;
                }
                true
            }
            Err(_) => false,
        }
    }

    /// 【个人助手】【跨端刷新】无参数，TUI、Winc 或命令行更改权限时同步到在线会话。
    pub(super) async fn refresh_permission(&mut self) {
        let _ = self.refresh_access().await;
    }

    /// 【个人助手】【切换设置】接收设置名和选择值，保存有效选择并通知所有已连接的客户端。
    pub(super) async fn change_setting(&mut self, key: &str, value: &str) {
        if key == "mode" {
            let Some(mode) = permission(value) else {
                self.hub.ingest_bot_event(
                    &self.session_id,
                    &AcpEvent::Error("未知的 Bot 权限模式".into()),
                );
                return;
            };
            if let Err(err) = self.sync_mode(Some(mode)).await {
                self.hub.ingest_bot_event(
                    &self.session_id,
                    &AcpEvent::Error(format!("切换权限失败：{err}")),
                );
                return;
            }
        } else {
            let mut session = self.session.lock().await;
            match key {
                "thought_level" | "reasoning_effort" | "thinking" => {
                    let Some(level) = ThinkingLevel::parse(value) else {
                        return;
                    };
                    session.thinking = session.model.clamp_thinking(level);
                }
                "model" => {
                    let Some(model) = self
                        .runtime
                        .config
                        .with_registry(|reg| reg.find_or_derive(value))
                    else {
                        return;
                    };
                    session.thinking = model.clamp_thinking(session.thinking);
                    session.model = model;
                }
                _ => return,
            }
        }
        self.broadcast_settings().await;
    }

    /// 【个人助手】【配置广播】无参数，统一更新重连快照和在线客户端显示。
    async fn broadcast_settings(&self) {
        let (opts, mode, model) = {
            let session = self.session.lock().await;
            (
                options(&self.runtime, &session),
                session.mode.as_str().to_owned(),
                session.model.name.clone(),
            )
        };
        self.hub.hydrate_bot_session_state(
            &self.session_id,
            &[],
            opts.clone(),
            Some(mode.clone()),
            Some(model),
            0,
            0,
        );
        self.hub
            .ingest_bot_event(&self.session_id, &AcpEvent::ConfigUpdated(opts));
        self.hub.ingest_bot_event(
            &self.session_id,
            &AcpEvent::Update {
                session_id: self.session_id.clone(),
                update: SessionUpdate::CurrentMode(mode),
            },
        );
    }
}
