//! 【Personal Agent】【TUI 与微信 Bot 专属对话】提供：
//! - `sai --bot <id>`、`/bot <id>` / `/bot off` 以及 `/bots` 面板按回车一键进入指定 Bot 对话；
//! - 向内置内核下发 `SetConfigOption("__bind_bot__", bot_id)`，实时载入该 Bot 的 `SOUL.md`、`MEMORY.md`、
//!   `skills/*.md` 与 `BotExecutionGuard`；
//! - 解析微信端 `/bot <id>`、`/bot off` 与 `@<bot_id> <任务>` 定向派活指令。

use sai_core::acp::AcpCommand;
use sai_core::kernel::personal::BotStore;

use crate::app::App;

/// 从微信入站消息解析出的 Bot 对话路由指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WechatBotDirective {
    /// 切换当前会话至指定 Bot（后续普通消息持续发给该 Bot）
    SwitchBot(String),
    /// 退出 Bot 绑定，恢复普通会话模式
    ClearBot,
    /// 单条 `@<bot_id> <任务>` 定向派活：先切至该 Bot 再直接发送正文
    DirectChat { bot_id: String, prompt: String },
}

/// 解析微信端 Bot 切换或 `@<bot_id> <消息>` 定向对话指令。
///
/// 参数:
/// - `raw`: 用户发送的原始文本
/// - `store`: 用于核验 `@<id>` 是否确实为已注册 Bot（避免误拦截普通 `@路径` 或普通提及）
///
/// 返回:
/// - 命中时返回 `Some(WechatBotDirective)`，未命中返回 `None`
pub fn parse_wechat_bot_directive(raw: &str, store: &BotStore) -> Option<WechatBotDirective> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. 解析 `/bot <id>`、`/bot use <id>`、`/bot off` / `/bot clear`
    if let Some(rest) = trimmed
        .strip_prefix("/bot ")
        .or_else(|| trimmed.strip_prefix("/BOT "))
    {
        let arg = rest.trim();
        let lower = arg.to_ascii_lowercase();
        if matches!(lower.as_str(), "off" | "clear" | "none" | "reset") {
            return Some(WechatBotDirective::ClearBot);
        }
        let target = arg
            .strip_prefix("use ")
            .or_else(|| arg.strip_prefix("USE "))
            .unwrap_or(arg)
            .trim();
        if !target.is_empty() {
            return Some(WechatBotDirective::SwitchBot(target.to_owned()));
        }
    }

    // 2. 解析 `@<bot_id> <任务>`（仅当 `<bot_id>` 在本地 BotStore 真实存在时才触发路由）
    if let Some(after_at) = trimmed.strip_prefix('@') {
        let mut parts = after_at.splitn(2, char::is_whitespace);
        let candidate = parts.next()?.trim();
        let prompt = parts.next().map(str::trim).unwrap_or("");
        if !candidate.is_empty()
            && !prompt.is_empty()
            && store.load_bot(candidate).ok().flatten().is_some()
        {
            return Some(WechatBotDirective::DirectChat {
                bot_id: candidate.to_owned(),
                prompt: prompt.to_owned(),
            });
        }
    }
    None
}

impl App {
    /// 预设启动时待绑定的 Bot ID（来自 `sai --bot <id>`），待 `SessionReady` 后自动下发并刷新标题。
    pub fn set_initial_bot(&mut self, bot_id: Option<String>) {
        let Some(raw) = bot_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        if let Ok(Some(profile)) = BotStore::default_store().load_bot(&raw) {
            self.active_bot = Some((profile.config.id.clone(), profile.config.name.clone()));
            self.pending_bot_bind = Some(profile.config.id);
        } else {
            self.toast(
                format!("启动指定的 Bot `{raw}` 不存在，已以普通会话启动"),
                true,
            );
        }
    }

    /// 在 `SessionReady` 到达后补发待绑定的 `__bind_bot__` 配置命令。
    pub(crate) fn flush_pending_bot_bind(&mut self) {
        let Some(bot_id) = self.pending_bot_bind.take() else {
            return;
        };
        if let (Some(client), Some(sid)) = (&self.client, self.transcript.session_id.as_deref()) {
            client.send(AcpCommand::SetConfigOption {
                session_id: sid.to_owned(),
                config_id: "__bind_bot__".into(),
                value: bot_id,
            });
        }
    }

    /// 绑定、切换或解绑当前 TUI 会话的活跃 Personal Bot。
    ///
    /// 参数:
    /// - `bot_id`: `Some(id)` 绑定并载入指定 Bot 的 SOUL/MEMORY/安全守卫；`None` 解绑恢复普通模式
    ///
    /// 返回:
    /// - 绑定成功返回 `Ok(Some((id, name)))`，解绑返回 `Ok(None)`，Bot 不存在时返回 `Err`
    pub fn bind_active_bot(
        &mut self,
        bot_id: Option<&str>,
    ) -> Result<Option<(String, String)>, String> {
        self.bind_active_bot_with_store(bot_id, &BotStore::default_store())
    }

    /// 使用指定 `BotStore` 绑定或解绑当前会话 Bot（供单测使用隔离路径验证）。
    pub fn bind_active_bot_with_store(
        &mut self,
        bot_id: Option<&str>,
        store: &BotStore,
    ) -> Result<Option<(String, String)>, String> {
        let target = bot_id.map(str::trim).filter(|s| !s.is_empty());
        let Some(id) = target else {
            self.active_bot = None;
            self.pending_bot_bind = None;
            if let (Some(client), Some(sid)) = (&self.client, self.transcript.session_id.as_deref())
            {
                client.send(AcpCommand::SetConfigOption {
                    session_id: sid.to_owned(),
                    config_id: "__bind_bot__".into(),
                    value: String::new(),
                });
            }
            self.sync_wechat_state();
            self.toast("已退出 Bot 绑定，恢复普通会话模式", false);
            return Ok(None);
        };

        let profile = store
            .load_bot(id)
            .map_err(|e| format!("读取 Bot `{id}` 失败：{e}"))?
            .ok_or_else(|| {
                format!("未找到 Bot `{id}`（可先执行 /bots 或 `sai bot create {id}` 创建）")
            })?;

        let pair = (profile.config.id.clone(), profile.config.name.clone());
        self.active_bot = Some(pair.clone());
        if let (Some(client), Some(sid)) = (&self.client, self.transcript.session_id.as_deref()) {
            client.send(AcpCommand::SetConfigOption {
                session_id: sid.to_owned(),
                config_id: "__bind_bot__".into(),
                value: profile.config.id.clone(),
            });
            self.pending_bot_bind = None;
        } else {
            self.pending_bot_bind = Some(profile.config.id.clone());
        }
        self.sync_wechat_state();
        self.toast(
            format!(
                "已切入 Bot「{}」({}) · 权限 {:?}，现在可直接输入消息对话",
                profile.config.name, profile.config.id, profile.config.permission_mode
            ),
            false,
        );
        Ok(Some(pair))
    }

    /// 处理 TUI 斜杠命令 `/bots` 与 `/bot [use <id>|<id>|off]`。
    pub(crate) fn handle_bot_slash_command(&mut self, arg: &str) {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            self.show_personal_tab(super::PersonalTab::Bots);
            return;
        }
        let lower = trimmed.to_ascii_lowercase();
        if matches!(lower.as_str(), "off" | "clear" | "none" | "reset") {
            let _ = self.bind_active_bot(None);
            return;
        }
        let target = trimmed
            .strip_prefix("use ")
            .or_else(|| trimmed.strip_prefix("USE "))
            .unwrap_or(trimmed)
            .trim();
        self.enter_bot_session(target);
    }

    /// 在当前 TUI 会话中绑定并进入指定 Personal Bot（本地模式，无需守护进程）。
    pub fn enter_bot_session(&mut self, bot_id: &str) {
        let id = bot_id.trim();
        if id.is_empty() {
            return;
        }
        self.select_child_tab(None);
        if let Err(err) = self.bind_active_bot(Some(id)) {
            self.toast(err, true);
        }
        self.refresh_local_bots();
    }
}
