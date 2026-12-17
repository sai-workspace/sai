//! 【微信接入】【App 桥接协调】管理当前 `agy-tui` 实例与共享微信 Broker 的按需接入、
//! TUI 二维码扫码浮层、会话活动状态同步、权限卡/提问卡路由以及回合结束末条正文推送。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::{mpsc, oneshot};

use crate::clipboard::{self, LoadedImage};
use crate::wechat::cards::{ElicitationReply, apply_elicitation_reply, format_elicitation_card};
use crate::wechat::commands::{
    WechatCommand, WechatDialog, is_readonly_command, parse_wechat_command,
};
use crate::wechat::login::{WechatLoginEvent, WechatLoginPhase, spawn_tui_login};
use crate::wechat::store::{clear_account, default_state_dir};
use crate::wechat::{
    InitialSessionMeta, InstanceActivity, OutboundKind, WechatBridgeHandle, WechatBridgeState,
    WechatEvent, spawn_bridge,
};

use super::wechat_commands::{PendingWechatAction, WechatReplyTarget};
use super::{App, ElicitationState, PendingImage, QueuedMessage, QueuedMode};

/// TUI 微信扫码登录模态浮层状态。
pub struct WechatLoginOverlay {
    pub phase: WechatLoginPhase,
    pub qr_url: String,
    pub qr_lines: Vec<String>,
    pub message: String,
    pub verify_input: String,
    verify_tx: Option<mpsc::UnboundedSender<String>>,
    cancel_tx: Option<oneshot::Sender<()>>,
}

impl WechatLoginOverlay {
    /// 取消后台登录轮询并释放通道。
    pub fn cancel(&mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
        self.verify_tx = None;
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        phase: WechatLoginPhase,
        qr_url: String,
        qr_lines: Vec<String>,
        message: String,
    ) -> Self {
        Self {
            phase,
            qr_url,
            qr_lines,
            message,
            verify_input: String::new(),
            verify_tx: None,
            cancel_tx: None,
        }
    }
}

/// 挂载在 `App` 上的微信接入运行时状态容器。
pub struct WechatRuntime {
    /// 当前会话是否已接入微信共享守护（未开启时完全不参与路由与推送）
    pub enabled: bool,
    /// 持久化到 `prefs.json` 的启动默认开关（`--wechat` / `--no-wechat` 仅影响当前会话，不污染全局默认）
    pub persisted_enabled: bool,
    pub state: WechatBridgeState,
    pub bridge: Option<WechatBridgeHandle>,
    pub event_tx: Option<mpsc::UnboundedSender<WechatEvent>>,
    pub login_overlay: Option<WechatLoginOverlay>,
    pub last_pushed_entry_id: Option<u64>,
    /// 当前等待用户在微信文本对话中回复的交互式菜单（模型/思考等级/模式/历史会话/工作区/队列）
    pub dialog: Option<WechatDialog>,
    /// 等待 ACP 后端返回结果后推送回执的异步动作
    pub pending_action: Option<PendingWechatAction>,
    /// 最近一次推送至微信的后台会话/Worker 权限审批槽位键（前台审批为 `None`）
    pub pending_permission_slot: Option<String>,
}

impl Default for WechatRuntime {
    fn default() -> Self {
        Self {
            enabled: false,
            persisted_enabled: false,
            state: WechatBridgeState::Disabled,
            bridge: None,
            event_tx: None,
            login_overlay: None,
            last_pushed_entry_id: None,
            dialog: None,
            pending_action: None,
            pending_permission_slot: None,
        }
    }
}

impl App {
    /// 【微信接入】【初始化会话桥接】绑定主循环事件通道，并按本次启动开关决定是否异步连接共享守护。
    ///
    /// 参数:
    /// - `tx`: 微信事件发送端
    /// - `session_enabled`: 本次会话是否启用微信接入（综合 `--wechat` / `--no-wechat` 与默认配置）
    /// - `persisted_enabled`: 配置文件中的默认自动接入开关
    pub fn init_wechat(
        &mut self,
        tx: mpsc::UnboundedSender<WechatEvent>,
        session_enabled: bool,
        persisted_enabled: bool,
    ) {
        self.wechat.event_tx = Some(tx);
        self.wechat.enabled = session_enabled;
        self.wechat.persisted_enabled = persisted_enabled;
        if session_enabled {
            self.start_wechat_bridge();
        } else {
            self.wechat.state = WechatBridgeState::Disabled;
        }
    }

    /// 【微信接入】【当前会话接入开关】仅控制当前 `agy-tui` 实例接入或断开共享微信守护，不改写全局默认配置。
    ///
    /// 参数:
    /// - `enable`: `true` 接入共享守护（按需异步拉起），`false` 立即注销断开
    pub fn set_wechat_session_enabled(&mut self, enable: bool) {
        self.wechat.enabled = enable;
        if enable {
            self.start_wechat_bridge();
            match &self.wechat.state {
                WechatBridgeState::NotLoggedIn => {
                    self.toast("本会话已开启微信接入，尚未登录，正在打开扫码窗口…", false);
                    self.open_wechat_login_overlay();
                }
                WechatBridgeState::Error(err) => {
                    self.toast(format!("微信接入启动失败：{err}"), true);
                }
                _ => {
                    self.toast("本会话正在后台异步接入微信守护…", false);
                }
            }
        } else {
            self.stop_wechat_bridge();
            self.wechat.state = WechatBridgeState::Disabled;
            self.toast("本会话已断开微信接入（不参与微信路由）", false);
        }
    }

    /// 【微信接入】【全局默认开关】更新启动时默认是否自动接入微信守护，并持久化到 `prefs.json`。
    ///
    /// 参数:
    /// - `auto_enable`: `true` 后续启动默认接入并立即接入当前会话，`false` 后续启动默认不接入
    pub fn set_wechat_default_enabled(&mut self, auto_enable: bool) {
        self.wechat.persisted_enabled = auto_enable;
        self.save_prefs();
        if auto_enable {
            if !self.wechat.enabled {
                self.set_wechat_session_enabled(true);
            } else {
                self.toast("已开启启动默认自动接入微信守护", false);
            }
        } else {
            self.toast(
                "已关闭启动默认自动接入（今后需通过 --wechat 或 /wechat on 接入）",
                false,
            );
        }
    }

    /// 【微信接入】【异步连接守护】若本地存在登录凭证，则异步连接已有 Broker 或拉起独立守护进程。
    pub(super) fn start_wechat_bridge(&mut self) {
        self.stop_wechat_bridge();
        let Some(tx) = self.wechat.event_tx.clone() else {
            return;
        };
        let meta = InitialSessionMeta {
            cwd: self.cwd.clone(),
            session_id: self.transcript.session_id.clone(),
            title: self.transcript.title.clone(),
            model: Some(self.model_label()),
            activity: self.current_wechat_activity(),
        };
        let (handle, state) = spawn_bridge(meta, tx);
        self.wechat.bridge = handle;
        self.wechat.state = state;
    }

    /// 【微信接入】【断开守护】向 Broker 注销当前实例并关闭本地桥接协程。
    pub(super) fn stop_wechat_bridge(&mut self) {
        if let Some(handle) = self.wechat.bridge.take() {
            handle.stop();
        }
    }

    /// 【微信接入】【退出清理】程序退出时注销实例连接并取消扫码轮询任务（最后一个实例断开后守护自动退出）。
    pub fn shutdown_wechat(&mut self) {
        if let Some(mut overlay) = self.wechat.login_overlay.take() {
            overlay.cancel();
        }
        self.stop_wechat_bridge();
    }

    /// 计算当前会话在微信路由器中展示的实时活动状态（权限卡 > 提问卡 > 运行中 > 交互菜单 > 空闲）。
    ///
    /// 返回:
    /// - 当前 `InstanceActivity`
    pub(super) fn current_wechat_activity(&self) -> InstanceActivity {
        if self.has_pending_wechat_permission() {
            InstanceActivity::WaitingPermission
        } else if self.elicitation.is_some() {
            InstanceActivity::WaitingElicitation
        } else if self.is_generating() {
            InstanceActivity::Busy
        } else if self.wechat.dialog.is_some() {
            InstanceActivity::WaitingDialog
        } else {
            InstanceActivity::Idle
        }
    }

    /// 【微信接入】【同步实例状态】仅在当前会话已接入微信时，将最新工作区、模型、会话 ID、标题与活动状态同步给 Broker。
    pub(crate) fn sync_wechat_state(&self) {
        if !self.wechat.enabled {
            return;
        }
        if let Some(bridge) = &self.wechat.bridge {
            bridge.update_state(
                self.cwd.clone(),
                self.transcript.session_id.clone(),
                self.transcript.title.clone(),
                Some(self.model_label()),
                self.current_wechat_activity(),
            );
        }
    }

    /// 【微信接入】【打开扫码登录浮层】异步拉取登录二维码并在 TUI 内展示高对比度二维码矩阵。
    pub(super) fn open_wechat_login_overlay(&mut self) {
        if let Some(mut old) = self.wechat.login_overlay.take() {
            old.cancel();
        }
        let Some(event_tx) = self.wechat.event_tx.clone() else {
            self.toast("当前模式不支持微信扫码登录", true);
            return;
        };
        let state_dir = match default_state_dir() {
            Ok(dir) => dir,
            Err(err) => {
                self.toast(format!("无法定位微信配置目录：{err}"), true);
                return;
            }
        };
        let (verify_tx, verify_rx) = mpsc::unbounded_channel();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (login_tx, mut login_rx) = mpsc::unbounded_channel();

        // 1. 将登录任务事件转发至统一微信事件通道
        tokio::spawn(async move {
            while let Some(ev) = login_rx.recv().await {
                if event_tx.send(WechatEvent::Login(ev)).is_err() {
                    break;
                }
            }
        });
        spawn_tui_login(state_dir, login_tx, verify_rx, cancel_rx);

        self.picker = None;
        self.wechat.login_overlay = Some(WechatLoginOverlay {
            phase: WechatLoginPhase::Loading,
            qr_url: String::new(),
            qr_lines: Vec::new(),
            message: "正在向微信 iLink 请求登录二维码…".into(),
            verify_input: String::new(),
            verify_tx: Some(verify_tx),
            cancel_tx: Some(cancel_tx),
        });
    }

    /// 【微信接入】【注销账号】断开当前会话连接、清除本地凭证并关闭全局默认接入。
    pub(super) fn logout_wechat(&mut self) {
        self.stop_wechat_bridge();
        if let Ok(dir) = default_state_dir() {
            clear_account(&dir);
        }
        self.wechat.enabled = false;
        self.wechat.persisted_enabled = false;
        self.wechat.state = WechatBridgeState::Disabled;
        self.save_prefs();
        self.toast("已清除微信登录凭证并断开接入", false);
    }

    /// 【微信接入】【扫码弹窗按键处理】处理关闭、刷新二维码、复制链接与验证码输入。
    ///
    /// 参数:
    /// - `key`: crossterm 键盘事件
    pub(super) fn handle_wechat_login_key(&mut self, key: KeyEvent) {
        let Some(overlay) = self.wechat.login_overlay.as_mut() else {
            return;
        };
        if key.code == KeyCode::Esc
            || (key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL)
        {
            overlay.cancel();
            self.wechat.login_overlay = None;
            return;
        }
        // 1. 验证码输入态优先消费字符、退格与回车提交
        if overlay.phase == WechatLoginPhase::NeedVerifyCode {
            match key.code {
                KeyCode::Backspace => {
                    overlay.verify_input.pop();
                }
                KeyCode::Enter => {
                    let code = overlay.verify_input.trim().to_string();
                    if !code.is_empty()
                        && let Some(tx) = &overlay.verify_tx
                    {
                        let _ = tx.send(code);
                        overlay.verify_input.clear();
                    }
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    overlay.verify_input.push(c);
                }
                _ => {}
            }
            return;
        }
        // 2. 常态支持 R 刷新二维码、C 复制备用扫码链接
        match key.code {
            KeyCode::Char('r' | 'R') => {
                self.open_wechat_login_overlay();
            }
            KeyCode::Char('c' | 'C') if !overlay.qr_url.is_empty() => {
                let url = overlay.qr_url.clone();
                clipboard::copy_text(&url);
                self.toast("已复制微信扫码登录链接到剪贴板", false);
            }
            _ => {}
        }
    }

    /// 【微信接入】【处理异步事件】消费本地桥接与扫码登录回传的事件并驱动 App 状态机。
    ///
    /// 参数:
    /// - `ev`: 微信后台事件
    pub fn handle_wechat_event(&mut self, ev: WechatEvent) {
        match ev {
            WechatEvent::StatusChanged(state) => {
                if self.wechat.state == state {
                    return;
                }
                let was_unhealthy = matches!(
                    self.wechat.state,
                    WechatBridgeState::SessionExpired { .. } | WechatBridgeState::Error(_)
                );
                let notice = match &state {
                    WechatBridgeState::Running {
                        instance_id,
                        account_id,
                    } => Some((
                        if was_unhealthy {
                            format!("微信守护连接已自动恢复 #{instance_id}（{account_id}）")
                        } else {
                            format!("本会话已接入微信守护 #{instance_id}（{account_id}）")
                        },
                        false,
                    )),
                    WechatBridgeState::SessionExpired { .. } => Some((
                        "微信登录会话已过期，请执行 /wechat login 重新扫码".into(),
                        true,
                    )),
                    WechatBridgeState::Error(err) => Some((format!("微信接入异常：{err}"), true)),
                    _ => None,
                };
                self.wechat.state = state;
                if let Some((msg, is_err)) = notice {
                    self.toast(msg, is_err);
                }
            }
            WechatEvent::OutboundError(err) => {
                self.toast(format!("微信回复发送失败：{err}"), true);
            }
            WechatEvent::Login(login_ev) => self.handle_wechat_login_event(login_ev),
            WechatEvent::Inbound {
                from_user_id,
                context_token,
                text,
                images,
            } => {
                self.handle_wechat_inbound(from_user_id, context_token, text, images);
            }
        }
    }

    fn handle_wechat_login_event(&mut self, ev: WechatLoginEvent) {
        match ev {
            WechatLoginEvent::QrReady { qr_url, qr_lines } => {
                if let Some(overlay) = self.wechat.login_overlay.as_mut() {
                    overlay.phase = WechatLoginPhase::Waiting;
                    overlay.qr_url = qr_url;
                    overlay.qr_lines = qr_lines;
                    overlay.message = "请使用手机微信扫描二维码并确认登录".into();
                }
            }
            WechatLoginEvent::Phase { phase, message } => {
                if let Some(overlay) = self.wechat.login_overlay.as_mut() {
                    overlay.phase = phase;
                    overlay.message = message;
                }
            }
            WechatLoginEvent::Confirmed(account) => {
                self.wechat.login_overlay = None;
                self.wechat.enabled = true;
                if let Some(bridge) = &self.wechat.bridge {
                    if bridge.reload_account() {
                        self.toast(
                            format!(
                                "微信登录成功（{}），已热更新共享守护凭证",
                                account.account_id
                            ),
                            false,
                        );
                    } else {
                        self.start_wechat_bridge();
                        self.toast(
                            format!(
                                "微信登录成功（{}），本会话正在接入共享守护",
                                account.account_id
                            ),
                            false,
                        );
                    }
                } else {
                    self.start_wechat_bridge();
                    self.toast(
                        format!(
                            "微信登录成功（{}），本会话正在接入共享守护",
                            account.account_id
                        ),
                        false,
                    );
                }
            }
            WechatLoginEvent::Failed(err) => {
                if let Some(overlay) = self.wechat.login_overlay.as_mut() {
                    overlay.phase = WechatLoginPhase::Failed;
                    overlay.message = err.clone();
                }
                self.toast(err, true);
            }
        }
    }

    /// 【微信接入】【处理入站消息】依次路由中断指令、权限卡、提问卡、微信文本指令/交互菜单与原样 ACP Prompt 回输。
    fn handle_wechat_inbound(
        &mut self,
        from_user_id: String,
        context_token: Option<String>,
        text: String,
        images: Vec<LoadedImage>,
    ) {
        if !self.wechat.enabled {
            return;
        }
        let target = WechatReplyTarget {
            to_user_id: from_user_id.clone(),
            context_token: context_token.clone(),
        };
        let parsed_cmd = if images.is_empty() {
            parse_wechat_command(&text)
        } else {
            None
        };

        // 0.0 优先处理 Personal Agent 外部通道控制指令（/inbox、/bots、/schedule、/approve、/deny、/answer、/accept、/dismiss）
        if images.is_empty()
            && let Some(action) = sai_core::kernel::personal::parse_channel_inbox_command(&text)
        {
            let scheduler = self.personal_scheduler_for_wechat();
            let reply = match sai_core::kernel::personal::execute_channel_action(
                &scheduler, action, "wechat",
            ) {
                Ok(msg) => msg,
                Err(err) => format!("执行 Personal Agent 指令失败: {err}"),
            };
            self.send_wechat_direct(&from_user_id, context_token.as_deref(), reply);
            return;
        }

        // 0.05 处理微信端 `/bot <id>`、`/bot off` 与 `@<bot_id> <任务>` 定向 Bot 对话指令
        if images.is_empty()
            && let Some(directive) = crate::personal::parse_wechat_bot_directive(
                &text,
                &sai_core::kernel::personal::BotStore::default_store(),
            )
        {
            match directive {
                crate::personal::WechatBotDirective::SwitchBot(bot_id) => {
                    let msg = match self.bind_active_bot(Some(&bot_id)) {
                        Ok(Some((id, name))) => format!(
                            "已切换当前会话至 Bot「{name}」({id})，后续微信消息将直接按其 SOUL/MEMORY 与策略对话。"
                        ),
                        Ok(None) => "已恢复普通会话模式。".into(),
                        Err(err) => err,
                    };
                    self.send_wechat_direct(&from_user_id, context_token.as_deref(), msg);
                    return;
                }
                crate::personal::WechatBotDirective::ClearBot => {
                    let _ = self.bind_active_bot(None);
                    self.send_wechat_direct(
                        &from_user_id,
                        context_token.as_deref(),
                        "已退出 Bot 绑定，恢复普通会话模式。".into(),
                    );
                    return;
                }
                crate::personal::WechatBotDirective::DirectChat { bot_id, prompt } => {
                    if let Err(err) = self.bind_active_bot(Some(&bot_id)) {
                        self.send_wechat_direct(&from_user_id, context_token.as_deref(), err);
                        return;
                    }
                    self.submit_wechat_prompt(from_user_id, context_token, prompt, images);
                    return;
                }
            }
        }

        // 0. `/stop` 随时优先中断当前生成或权限/提问等待；只读查询指令在等待卡片期间也可安全响应
        if let Some(ref cmd) = parsed_cmd
            && (*cmd == WechatCommand::Stop
                || (is_readonly_command(cmd)
                    && (self.has_pending_wechat_permission() || self.elicitation.is_some())))
        {
            self.execute_wechat_command(cmd.clone(), target);
            return;
        }

        // 1. 活跃权限卡（含前台、后台并行会话与 Worker）优先消费纯文本审批回复
        if images.is_empty()
            && !text.trim().is_empty()
            && self.try_handle_wechat_permission_reply(
                &from_user_id,
                context_token.as_deref(),
                &text,
            )
        {
            return;
        }

        // 2. 活跃提问卡优先消费纯文本表单回复
        if images.is_empty()
            && !text.trim().is_empty()
            && let Some(mut state) = self.elicitation.take()
        {
            match apply_elicitation_reply(&mut state, &text) {
                ElicitationReply::Submit { content, summary } => {
                    self.elicitation = Some(state);
                    self.answer_elicitation("accept", Some(content));
                    self.send_wechat_direct(&from_user_id, context_token.as_deref(), summary);
                }
                ElicitationReply::Cancel => {
                    self.elicitation = Some(state);
                    self.answer_elicitation("cancel", None);
                    self.send_wechat_direct(
                        &from_user_id,
                        context_token.as_deref(),
                        "已取消本次提问。".into(),
                    );
                }
                ElicitationReply::NextPrompt(next_msg) => {
                    self.elicitation = Some(state);
                    self.send_wechat_direct(&from_user_id, context_token.as_deref(), next_msg);
                }
                ElicitationReply::Invalid(err) => {
                    self.elicitation = Some(state);
                    self.send_wechat_direct(&from_user_id, context_token.as_deref(), err);
                }
            }
            return;
        }

        // 3. 微信文本控制指令（/model、/effort、/mode、/new、/ws、/resume、/status、/queue、/todo、/last、/help 等）
        if let Some(cmd) = parsed_cmd {
            self.execute_wechat_command(cmd, target);
            return;
        }

        // 4. 活跃文本交互菜单（模型/思考等级/模式/历史会话/工作区/队列）消费用户的纯文本回复
        if images.is_empty() && !text.trim().is_empty() && self.wechat.dialog.is_some() {
            self.handle_wechat_dialog_reply(&text, target);
            return;
        }

        // 5. 其余内容（含已在 Broker 经 `/end` 合并的图片与文本）零修改送入标准 ACP Prompt
        self.submit_wechat_prompt(from_user_id, context_token, text, images);
    }

    /// 【微信接入】【原样回输 ACP】保持用户文本零修改，通过标准 ACP `Prompt` 将文本与图片送入 `agy-cli`。
    fn submit_wechat_prompt(
        &mut self,
        from_user_id: String,
        context_token: Option<String>,
        text: String,
        images: Vec<LoadedImage>,
    ) {
        if text.trim().is_empty() && images.is_empty() {
            return;
        }
        if self.connecting || self.transcript.session_id.is_none() {
            self.send_wechat_direct(
                &from_user_id,
                context_token.as_deref(),
                "当前 agy 会话尚未就绪，请稍后重试。".into(),
            );
            return;
        }
        let mut attached = Vec::with_capacity(images.len());
        for img in images {
            self.image_seq += 1;
            attached.push(PendingImage {
                label: format!("[图片 {}]", self.image_seq),
                image: img,
            });
        }
        let msg = QueuedMessage {
            text,
            images: attached,
            already_displayed: false,
            from_user: true,
        };
        if self.is_generating() {
            if self.queued_mode == QueuedMode::SendImmediately {
                self.dispatch_prompt(msg);
            } else {
                self.enqueue_message(msg);
                self.send_wechat_direct(
                    &from_user_id,
                    context_token.as_deref(),
                    format!(
                        "当前正在处理上一轮请求，消息已进入待发队列（第 {} 条）。",
                        self.queued_messages.len()
                    ),
                );
            }
        } else {
            self.dispatch_prompt(msg);
        }
    }

    /// 【微信接入】【回合末条正文推送】回合结束时仅向 Broker 推送本轮最后一条非空助手正文（去重防重复发送）。
    pub(super) fn notify_wechat_turn_finished(&mut self) {
        if !self.wechat.enabled {
            return;
        }
        let Some((entry_id, final_text)) = self.transcript.last_turn_final_assistant_text() else {
            return;
        };
        if self.wechat.last_pushed_entry_id == Some(entry_id) {
            return;
        }
        if let Some(bridge) = &self.wechat.bridge
            && bridge.send_outbound(OutboundKind::TurnReply, final_text)
        {
            self.wechat.last_pushed_entry_id = Some(entry_id);
        }
    }

    /// 【微信接入】【推送提问卡】收到 ACP `elicitation/create` 提问请求时同步经 Broker 发送给微信用户。
    ///
    /// 参数:
    /// - `state`: 提问表单状态
    pub(super) fn notify_wechat_elicitation(&self, state: &ElicitationState) {
        if !self.wechat.enabled {
            return;
        }
        if let Some(bridge) = &self.wechat.bridge {
            let card = format_elicitation_card(state);
            let _ = bridge.send_outbound(OutboundKind::ElicitationCard, card);
        }
    }

    pub(super) fn send_wechat_direct(
        &self,
        to_user_id: &str,
        context_token: Option<&str>,
        text: String,
    ) {
        if !self.wechat.enabled {
            return;
        }
        if let Some(bridge) = &self.wechat.bridge {
            let _ = bridge.send_direct(
                to_user_id.to_string(),
                context_token.map(ToOwned::to_owned),
                text,
            );
        }
    }
}
