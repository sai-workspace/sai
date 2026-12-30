//! 【Worker 编排】【会话就绪与配置】处理 Worker 独立后端的就绪握手与配置回执，
//! 共享服务接管时不重复下发模型/思考等级/模式重置命令。

use crate::acp::{AcpCommand, ConfigOption, ModeInfo};

use super::super::App;
use super::super::worker_config_match::{resolve_config_value, resolve_mode_id};

impl App {
    /// 【Worker 编排】【会话就绪】写入 Worker 会话能力并匹配请求的配置；共享服务接管时不重发模型/模式重置。
    ///
    /// 参数:
    /// - `backend_id`: Worker ACP 后端编号
    /// - `slot_key`: Worker 槽位键
    /// - `is_fg`: 是否位于当前前台
    /// - `session_id`: 就绪会话编号
    /// - `config_options`: 服务端当前配置选项
    /// - `modes`: 服务端当前模式列表
    /// - `current_mode`: 服务端当前模式
    /// - `current_model_name`: 服务端当前模型名称
    /// - `is_load`: 是否为服务端接管或历史恢复快照
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_worker_session_ready(
        &mut self,
        backend_id: u64,
        slot_key: &str,
        is_fg: bool,
        session_id: String,
        config_options: Vec<ConfigOption>,
        modes: Vec<ModeInfo>,
        current_mode: Option<String>,
        current_model_name: Option<String>,
        is_load: bool,
    ) {
        // 1. 将会话 ID 与能力列表写入前台或后台 Worker/独立后端槽位
        let (req_model, req_effort, req_mode, opts_ref, modes_ref) = if is_fg {
            self.connecting = false;
            self.pending_resume = None;
            self.transcript.session_id = Some(session_id.clone());
            self.config_options = config_options;
            self.modes = modes;
            self.current_mode = current_mode.unwrap_or_else(|| "default".into());
            self.fallback_model_name = current_model_name.unwrap_or_else(|| "—".into());
            if is_load {
                self.transcript.collapse_completed_turns();
                self.auto_follow = true;
            }
            if self.active_bot.is_some()
                && let Some(client) = self.client_for_backend(backend_id)
            {
                client.send(AcpCommand::ListSessions { cwd: None });
            }
            let w = self.active_worker.as_ref();
            (
                w.and_then(|x| x.requested_model.clone()),
                w.and_then(|x| x.requested_effort.clone()),
                w.and_then(|x| x.requested_mode.clone()),
                self.config_options.clone(),
                self.modes.clone(),
            )
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
            slot.connecting = false;
            slot.pending_resume = None;
            slot.session_id = session_id.clone();
            slot.transcript.session_id = Some(session_id.clone());
            slot.config_options = config_options;
            slot.modes = modes;
            slot.current_mode = current_mode.unwrap_or_else(|| "default".into());
            slot.fallback_model_name = current_model_name.unwrap_or_else(|| "—".into());
            if is_load {
                slot.transcript.collapse_completed_turns();
            }
            let w = slot.worker.as_ref();
            (
                w.and_then(|x| x.requested_model.clone()),
                w.and_then(|x| x.requested_effort.clone()),
                w.and_then(|x| x.requested_mode.clone()),
                slot.config_options.clone(),
                slot.modes.clone(),
            )
        } else {
            return;
        };

        // 2. 匹配并下发 `--model` / `--effort` / `--mode` 配置；共享后端只接受服务端当前值，禁止重置共享模式/模型
        let shared_backend = self
            .client_for_backend(backend_id)
            .is_some_and(|client| client.is_shared());
        let mut acks: usize = 0;
        let mut config_error: Option<String> = None;

        if !shared_backend && let Some(query) = req_model.as_deref() {
            match resolve_config_value(&opts_ref, "model", query) {
                Ok((config_id, value, already_set)) => {
                    if !already_set && let Some(client) = self.client_for_backend(backend_id) {
                        client.send(AcpCommand::SetConfigOption {
                            session_id: session_id.clone(),
                            config_id,
                            value,
                        });
                        acks += 1;
                    }
                }
                Err(err) => {
                    config_error = Some(err);
                }
            }
        }

        if !shared_backend
            && config_error.is_none()
            && let Some(query) = req_effort.as_deref()
        {
            match resolve_config_value(&opts_ref, "thought_level", query) {
                Ok((config_id, value, already_set)) => {
                    if !already_set && let Some(client) = self.client_for_backend(backend_id) {
                        client.send(AcpCommand::SetConfigOption {
                            session_id: session_id.clone(),
                            config_id,
                            value,
                        });
                        acks += 1;
                    }
                }
                Err(err) => {
                    config_error = Some(err);
                }
            }
        }

        if !shared_backend
            && config_error.is_none()
            && let Some(query) = req_mode.as_deref()
            && let Some(mode_id) = resolve_mode_id(&modes_ref, query)
            && let Some(client) = self.client_for_backend(backend_id)
        {
            client.send(AcpCommand::SetMode {
                session_id: session_id.clone(),
                mode_id,
            });
        }

        // 3. 若模型/思考等级匹配失败，明确报错并通知等待者或创建者，避免用错模型静默执行
        if let Some(err) = config_error {
            self.record_worker_notice(slot_key, is_fg, err.clone(), true);
            if is_fg {
                self.queued_messages.clear();
            } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
                slot.queued_messages.clear();
            }
            self.on_worker_turn_finished(slot_key, "config_error", Some(&err));
            return;
        }

        if is_fg {
            if let Some(w) = &mut self.active_worker {
                w.pending_config_acks = acks;
            }
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key)
            && let Some(w) = &mut slot.worker
        {
            w.pending_config_acks = acks;
        }

        // 4. 无需等待配置回执时立即派发排队中的首条任务；共享接管快照在 TurnJoined 前不得抢跑发送
        if acks == 0 && !(shared_backend && is_load) {
            self.dispatch_worker_queued_if_ready(slot_key, is_fg);
        }
    }

    /// 【Worker 编排】【配置回执】更新 Worker 槽位的能力列表并按回执计数决定是否派发排队任务。
    ///
    /// 参数:
    /// - `slot_key`: Worker 槽位键
    /// - `is_fg`: 是否位于当前前台
    /// - `opts`: 服务端最新配置选项列表
    pub(super) fn on_worker_config_updated(
        &mut self,
        slot_key: &str,
        is_fg: bool,
        opts: Vec<ConfigOption>,
    ) {
        let ready_now = if is_fg {
            let had_opts = !opts.is_empty();
            if had_opts {
                self.config_options = opts;
            }
            if had_opts && let Some(followup) = self.pending_model_config_followup.take() {
                let label = if followup.model_label.trim().is_empty() {
                    followup.target_model
                } else {
                    followup.model_label
                };
                self.open_post_model_config(&label);
            }
            if let Some(w) = &mut self.active_worker {
                w.pending_config_acks = w.pending_config_acks.saturating_sub(1);
                w.pending_config_acks == 0
            } else {
                false
            }
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
            if !opts.is_empty() {
                slot.config_options = opts;
            }
            if let Some(w) = &mut slot.worker {
                w.pending_config_acks = w.pending_config_acks.saturating_sub(1);
                w.pending_config_acks == 0
            } else {
                false
            }
        } else {
            false
        };
        if ready_now {
            self.dispatch_worker_queued_if_ready(slot_key, is_fg);
        }
    }
}
