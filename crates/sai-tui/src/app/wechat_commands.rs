//! 【微信接入】【文本对话指令执行器】将微信端解析出的配置/状态/队列/控制指令对接到 `App` 状态机，
//! 统一协调交互菜单回复以及 ACP 异步完成后的微信回执推送。

use crate::transcript::short_id;
use crate::wechat::commands::{
    ChoiceEntry, ChoiceMatch, WechatCommand, WechatDialog, format_choice_menu, format_help_card,
    format_queue_menu, is_dialog_cancel, resolve_choice,
};

use super::{App, QueuedMessage, QueuedMode};

/// 微信即时回复目标（用于异步 ACP 操作完成后将结果精准回推给发起用户）。
#[derive(Debug, Clone)]
pub struct WechatReplyTarget {
    pub to_user_id: String,
    pub context_token: Option<String>,
}

/// 等待 ACP 后端异步返回后向微信补发结果回执的挂起动作。
#[derive(Debug, Clone)]
pub enum PendingWechatAction {
    ListSessions {
        reply_to: WechatReplyTarget,
        filter: String,
        show_all: bool,
    },
    NewSession {
        reply_to: WechatReplyTarget,
    },
    LoadSession {
        reply_to: WechatReplyTarget,
    },
    SwitchConfig {
        reply_to: WechatReplyTarget,
        kind_label: String,
        requested_name: String,
    },
}

impl App {
    /// 【微信接入】【执行文本指令】分发来自微信的会话/模型/工作区/队列/控制指令。
    ///
    /// 参数:
    /// - `cmd`: 已解析的微信指令
    /// - `target`: 回复目标用户与上下文令牌
    pub(super) fn execute_wechat_command(&mut self, cmd: WechatCommand, target: WechatReplyTarget) {
        match cmd {
            WechatCommand::Help => {
                self.reply_wechat_target(&target, format_help_card());
            }
            WechatCommand::Now => {
                self.handle_wechat_now(&target);
            }
            WechatCommand::Status => {
                self.handle_wechat_status(&target);
            }
            WechatCommand::Todo => {
                self.handle_wechat_todo(&target);
            }
            WechatCommand::Tail(n) => {
                self.handle_wechat_tail(n, &target);
            }
            WechatCommand::Diff(arg) => {
                self.handle_wechat_diff(&arg, &target);
            }
            WechatCommand::Bg => {
                self.handle_wechat_bg(&target);
            }
            WechatCommand::Pending => {
                self.handle_wechat_pending(&target);
            }
            WechatCommand::GoalStatus => {
                self.handle_wechat_goal_status(&target);
            }
            WechatCommand::Last(n) => {
                let msg = match self.transcript.nth_assistant_text(n) {
                    Some(text) => format!("[最近第 {n} 条回复]\n{}", text.trim()),
                    None => format!("暂无第 {n} 条历史助手回复。"),
                };
                self.reply_wechat_target(&target, msg);
            }
            WechatCommand::Stop => {
                self.handle_wechat_stop(&target);
            }
            WechatCommand::Cancel => {
                self.handle_wechat_cancel(&target);
            }
            WechatCommand::Model(arg) => {
                self.handle_wechat_choice_cmd("model", "切换模型", "模型名", &arg, target);
            }
            WechatCommand::Effort(arg) => {
                self.handle_wechat_choice_cmd(
                    "thought_level",
                    "切换思考等级",
                    "等级名",
                    &arg,
                    target,
                );
            }
            WechatCommand::Mode(arg) => {
                self.handle_wechat_mode_cmd(&arg, target);
            }
            WechatCommand::NewSession(arg) => {
                self.handle_wechat_new_session_cmd(&arg, target);
            }
            WechatCommand::Workspace(arg) => {
                self.handle_wechat_workspace_cmd(&arg, target);
            }
            WechatCommand::Resume(arg) => {
                self.handle_wechat_resume_cmd(&arg, target);
            }
            WechatCommand::Queue(arg) => {
                self.handle_wechat_queue_cmd(&arg, target);
            }
        }
    }

    /// 【微信接入】【消费交互菜单回复】在 `WechatDialog` 激活期间解析用户的序号、关键词或路径回复。
    ///
    /// 参数:
    /// - `reply`: 用户发送的原始文本
    /// - `target`: 回复目标用户与上下文令牌
    pub(super) fn handle_wechat_dialog_reply(&mut self, reply: &str, target: WechatReplyTarget) {
        if is_dialog_cancel(reply) {
            self.wechat.dialog = None;
            self.sync_wechat_state();
            self.reply_wechat_target(&target, "已取消当前选择。".into());
            return;
        }
        let Some(dialog) = self.wechat.dialog.take() else {
            return;
        };
        match dialog {
            WechatDialog::Model { items } => {
                self.consume_choice_dialog("model", "切换模型", "模型名", items, reply, target);
            }
            WechatDialog::Effort { items } => {
                self.consume_choice_dialog(
                    "thought_level",
                    "切换思考等级",
                    "等级名",
                    items,
                    reply,
                    target,
                );
            }
            WechatDialog::Mode { items } => {
                self.consume_mode_dialog(items, reply, target);
            }
            WechatDialog::Workspace { items } => {
                self.consume_workspace_dialog(items, reply, target);
            }
            WechatDialog::Resume {
                items,
                show_all,
                page,
                filter,
            } => {
                self.consume_resume_dialog(items, show_all, page, filter, reply, target);
            }
            WechatDialog::Queue => {
                self.consume_queue_dialog(reply, target);
            }
        }
    }

    /// 【微信接入】【会话就绪回调】新建或切换历史会话完成后向微信推送确认摘要。
    ///
    /// 参数:
    /// - `session_id`: 刚就绪的 ACP 会话 ID
    /// - `is_load`: `true` 表示历史会话恢复，`false` 表示新建会话
    pub(super) fn on_wechat_session_ready(&mut self, session_id: &str, is_load: bool) {
        let Some(action) = self.wechat.pending_action.take() else {
            return;
        };
        match action {
            PendingWechatAction::NewSession { reply_to } if !is_load => {
                let msg = format!(
                    "已创建新会话 #{}\n工作区: {}\n模型: {}",
                    short_id(session_id),
                    self.cwd,
                    self.model_label()
                );
                self.reply_wechat_target(&reply_to, msg);
            }
            PendingWechatAction::LoadSession { reply_to } if is_load => {
                let title = self
                    .transcript
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("未命名会话");
                let mut msg = format!(
                    "已切换会话 #{}\n标题: {title}\n工作区: {}\n模型: {}",
                    short_id(session_id),
                    self.cwd,
                    self.model_label()
                );
                if let Some(last) = self.transcript.nth_assistant_text(1) {
                    let preview: String = last.trim().chars().take(120).collect();
                    if !preview.is_empty() {
                        msg.push_str(&format!("\n最近回复预览: {preview}"));
                    }
                }
                self.reply_wechat_target(&reply_to, msg);
            }
            other => {
                self.wechat.pending_action = Some(other);
            }
        }
    }

    /// 【微信接入】【会话列表返回回调】收到 `SessionsListed` 后渲染最新历史会话菜单并推送给微信。
    pub(super) fn on_wechat_sessions_listed(&mut self) {
        let Some(PendingWechatAction::ListSessions {
            reply_to,
            filter,
            show_all,
        }) = self
            .wechat
            .pending_action
            .take_if(|action| matches!(action, PendingWechatAction::ListSessions { .. }))
        else {
            return;
        };
        self.present_wechat_resume_list(reply_to, filter, show_all);
    }

    /// 【微信接入】【配置更新回调】模型或思考等级切换生效后向微信返回最终生效值。
    pub(super) fn on_wechat_config_updated(&mut self) {
        let Some(PendingWechatAction::SwitchConfig {
            reply_to,
            kind_label,
            requested_name,
        }) = self
            .wechat
            .pending_action
            .take_if(|action| matches!(action, PendingWechatAction::SwitchConfig { .. }))
        else {
            return;
        };
        let current = if kind_label.contains("模型") {
            self.model_label()
        } else if kind_label.contains("思考") {
            let eff = self.effort_label();
            if eff.is_empty() { requested_name } else { eff }
        } else {
            self.mode_label()
        };
        self.reply_wechat_target(&reply_to, format!("已{kind_label}：{current}"));
    }

    /// 【微信接入】【ACP 错误回调】挂起微信操作遇到后端报错时及时反馈给微信用户。
    ///
    /// 参数:
    /// - `err`: ACP 返回的错误文案
    pub(super) fn on_wechat_acp_error(&mut self, err: &str) {
        if let Some(action) = self.wechat.pending_action.take() {
            let reply_to = match action {
                PendingWechatAction::ListSessions { reply_to, .. }
                | PendingWechatAction::NewSession { reply_to }
                | PendingWechatAction::LoadSession { reply_to }
                | PendingWechatAction::SwitchConfig { reply_to, .. } => reply_to,
            };
            self.reply_wechat_target(&reply_to, format!("操作失败：{err}"));
        }
    }

    fn handle_wechat_stop(&mut self, target: &WechatReplyTarget) {
        if self.permission.is_some() {
            self.answer_permission(None);
            self.cancel_turn();
            self.reply_wechat_target(target, "已取消权限等待并发送中断请求。".into());
            return;
        }
        if self.is_generating() || self.elicitation.is_some() {
            self.cancel_turn();
            self.reply_wechat_target(target, "已发送中断请求。".into());
        } else {
            self.reply_wechat_target(target, "当前处于空闲状态，无需中断。".into());
        }
    }

    fn handle_wechat_cancel(&mut self, target: &WechatReplyTarget) {
        if self.wechat.dialog.take().is_some() {
            self.sync_wechat_state();
            self.reply_wechat_target(target, "已取消当前选择。".into());
            return;
        }
        if self.is_generating() {
            self.cancel_turn();
            self.reply_wechat_target(target, "已发送中断请求。".into());
        } else {
            self.reply_wechat_target(target, "当前没有待取消的菜单或运行中任务。".into());
        }
    }

    fn handle_wechat_choice_cmd(
        &mut self,
        config_id: &str,
        heading: &str,
        noun: &str,
        arg: &str,
        target: WechatReplyTarget,
    ) {
        let items = self.build_config_choices(config_id);
        let current = if config_id == "model" {
            self.model_label()
        } else {
            let eff = self.effort_label();
            if eff.is_empty() { "默认".into() } else { eff }
        };
        if items.is_empty() {
            self.reply_wechat_target(
                &target,
                format!("当前后端未提供{heading}选项（当前：{current}）。"),
            );
            return;
        }
        if arg.trim().is_empty() {
            let text = format_choice_menu(heading, &current, &items, noun);
            self.open_wechat_dialog(if config_id == "model" {
                WechatDialog::Model { items }
            } else {
                WechatDialog::Effort { items }
            });
            self.reply_wechat_target(&target, text);
            return;
        }
        self.consume_choice_dialog(config_id, heading, noun, items, arg, target);
    }

    fn consume_choice_dialog(
        &mut self,
        config_id: &str,
        heading: &str,
        noun: &str,
        items: Vec<ChoiceEntry>,
        reply: &str,
        target: WechatReplyTarget,
    ) {
        match resolve_choice(&items, reply) {
            ChoiceMatch::Found(chosen) => {
                let value = chosen.value.clone();
                let name = chosen.name.clone();
                self.set_config_option(config_id, &value);
                self.toast(format!("已{heading}：{name}"), false);
                if self.client.is_some() {
                    self.wechat.pending_action = Some(PendingWechatAction::SwitchConfig {
                        reply_to: target,
                        kind_label: heading.to_string(),
                        requested_name: name,
                    });
                } else {
                    self.update_local_config_value(config_id, &value);
                    self.reply_wechat_target(&target, format!("已{heading}：{name}"));
                }
                self.sync_wechat_state();
            }
            ChoiceMatch::Ambiguous(cands) => {
                let narrowed: Vec<ChoiceEntry> = cands.into_iter().cloned().collect();
                let current = if config_id == "model" {
                    self.model_label()
                } else {
                    self.effort_label()
                };
                let text = format!(
                    "匹配到多个{noun}，请回复序号精确选择：\n\n{}",
                    format_choice_menu(heading, &current, &narrowed, noun)
                );
                self.open_wechat_dialog(if config_id == "model" {
                    WechatDialog::Model { items: narrowed }
                } else {
                    WechatDialog::Effort { items: narrowed }
                });
                self.reply_wechat_target(&target, text);
            }
            ChoiceMatch::NotFound => {
                let max = items.len();
                self.open_wechat_dialog(if config_id == "model" {
                    WechatDialog::Model { items }
                } else {
                    WechatDialog::Effort { items }
                });
                self.reply_wechat_target(
                    &target,
                    format!(
                        "未识别「{}」，请回复 1~{max} 或{noun}，回复 0 / /cancel 取消。",
                        reply.trim()
                    ),
                );
            }
        }
    }

    fn handle_wechat_mode_cmd(&mut self, arg: &str, target: WechatReplyTarget) {
        let items = self.build_mode_choices();
        let current = self.mode_label();
        if items.is_empty() {
            self.reply_wechat_target(
                &target,
                format!("当前后端未提供可切换的执行模式（当前：{current}）。"),
            );
            return;
        }
        if arg.trim().is_empty() {
            let text = format_choice_menu("切换执行模式", &current, &items, "模式名");
            self.open_wechat_dialog(WechatDialog::Mode { items });
            self.reply_wechat_target(&target, text);
            return;
        }
        self.consume_mode_dialog(items, arg, target);
    }

    fn consume_mode_dialog(
        &mut self,
        items: Vec<ChoiceEntry>,
        reply: &str,
        target: WechatReplyTarget,
    ) {
        match resolve_choice(&items, reply) {
            ChoiceMatch::Found(chosen) => {
                let value = chosen.value.clone();
                let name = chosen.name.clone();
                self.set_mode(&value);
                self.toast(format!("已切换模式：{name}"), false);
                self.sync_wechat_state();
                self.reply_wechat_target(&target, format!("已切换执行模式：{name}"));
            }
            ChoiceMatch::Ambiguous(cands) => {
                let narrowed: Vec<ChoiceEntry> = cands.into_iter().cloned().collect();
                let text = format!(
                    "匹配到多个模式，请回复序号选择：\n\n{}",
                    format_choice_menu("切换执行模式", &self.mode_label(), &narrowed, "模式名")
                );
                self.open_wechat_dialog(WechatDialog::Mode { items: narrowed });
                self.reply_wechat_target(&target, text);
            }
            ChoiceMatch::NotFound => {
                let max = items.len();
                self.open_wechat_dialog(WechatDialog::Mode { items });
                self.reply_wechat_target(
                    &target,
                    format!(
                        "未识别模式「{}」，请回复 1~{max} 或模式名，回复 0 / /cancel 取消。",
                        reply.trim()
                    ),
                );
            }
        }
    }

    fn handle_wechat_queue_cmd(&mut self, arg: &str, target: WechatReplyTarget) {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            let previews: Vec<String> = self
                .queued_messages
                .iter()
                .map(QueuedMessage::preview)
                .collect();
            let text = format_queue_menu(self.queued_mode.label(), &previews);
            self.open_wechat_dialog(WechatDialog::Queue);
            self.reply_wechat_target(&target, text);
            return;
        }
        self.apply_wechat_queue_action(trimmed, &target);
    }

    fn consume_queue_dialog(&mut self, reply: &str, target: WechatReplyTarget) {
        let mapped = match reply.trim() {
            "1" => "queue",
            "2" => "steer",
            "3" => "send",
            "4" => "clear",
            other => other,
        };
        if !self.apply_wechat_queue_action(mapped, &target) {
            self.open_wechat_dialog(WechatDialog::Queue);
        } else {
            self.sync_wechat_state();
        }
    }

    fn apply_wechat_queue_action(&mut self, action: &str, target: &WechatReplyTarget) -> bool {
        if action.eq_ignore_ascii_case("toggle") {
            let next = match self.queued_mode {
                QueuedMode::Queue => QueuedMode::SendImmediately,
                QueuedMode::SendImmediately => QueuedMode::Queue,
            };
            self.set_queued_mode(next);
            self.reply_wechat_target(target, format!("队列策略已切换为：{}", next.label()));
            return true;
        }
        if action.eq_ignore_ascii_case("send") {
            if self.send_queued_head_immediately() {
                self.reply_wechat_target(target, "已立即发送队首待发消息。".into());
            } else {
                self.reply_wechat_target(target, "当前待发队列为空。".into());
            }
            return true;
        }
        if action.eq_ignore_ascii_case("clear") {
            let cleared = self.clear_queued_messages();
            self.reply_wechat_target(target, format!("已清空 {cleared} 条待发队列消息。"));
            return true;
        }
        if let Some(mode) = QueuedMode::parse(action) {
            self.set_queued_mode(mode);
            self.reply_wechat_target(target, format!("队列策略已切换为：{}", mode.label()));
            return true;
        }
        self.reply_wechat_target(
            target,
            "未识别队列操作，请回复 1(排队)/2(插话)/3(发送队首)/4(清空)，或回复 0 取消。".into(),
        );
        false
    }

    fn build_config_choices(&self, config_id: &str) -> Vec<ChoiceEntry> {
        let Some(opt) = self
            .config_options
            .iter()
            .find(|c| c.id == config_id || c.category == config_id)
        else {
            return Vec::new();
        };
        opt.options
            .iter()
            .map(|o| ChoiceEntry {
                value: o.value.clone(),
                name: if o.name.trim().is_empty() {
                    o.value.clone()
                } else {
                    o.name.clone()
                },
                description: o.description.clone(),
                active: o.value == opt.current_value,
            })
            .collect()
    }

    fn build_mode_choices(&self) -> Vec<ChoiceEntry> {
        let from_cfg = self.build_config_choices("mode");
        if !from_cfg.is_empty() {
            return from_cfg;
        }
        self.modes
            .iter()
            .map(|m| ChoiceEntry {
                value: m.id.clone(),
                name: if m.name.trim().is_empty() {
                    m.id.clone()
                } else {
                    m.name.clone()
                },
                description: m.description.clone(),
                active: m.id == self.current_mode,
            })
            .collect()
    }

    fn update_local_config_value(&mut self, config_id: &str, value: &str) {
        if let Some(opt) = self
            .config_options
            .iter_mut()
            .find(|c| c.id == config_id || c.category == config_id)
        {
            opt.current_value = value.to_string();
        }
    }

    pub(super) fn open_wechat_dialog(&mut self, dialog: WechatDialog) {
        self.wechat.dialog = Some(dialog);
        self.sync_wechat_state();
    }

    pub(super) fn reply_wechat_target(&self, target: &WechatReplyTarget, text: String) {
        self.send_wechat_direct(&target.to_user_id, target.context_token.as_deref(), text);
    }
}
