//! 【执行模式】【斜杠命令与安全确认】处理 `/mode [id]`、`/yolo [on|off|toggle]` 与 `/plan [on|off|toggle]`
//! 命令；所有模式切换自动持久化至 `backend-prefs.json`，切入 `yolo` 全自动免审批模式时强制弹出二次确认。

use crate::acp::AcpCommand;
use crate::kernel::agent::hooks::ExecutionMode;

use super::App;

impl App {
    /// 处理 `/mode [default|accept-edits|yolo|plan]` 命令；无参数时打开模式选择器。
    ///
    /// 参数:
    /// - `arg`: 可选模式名或别名
    pub(super) fn handle_mode_command(&mut self, arg: &str) {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            self.open_mode_picker();
            return;
        }
        self.request_mode_switch(trimmed);
    }

    /// 处理 `/yolo [on|off|toggle]` 快捷命令（缺省在 YOLO 全自动模式与 Default 间切换）。
    ///
    /// 参数:
    /// - `arg`: 可选开关参数
    pub(super) fn handle_yolo_command(&mut self, arg: &str) {
        let sub = arg.trim().to_ascii_lowercase();
        let enable = match sub.as_str() {
            "" | "toggle" => !self.current_mode.eq_ignore_ascii_case("yolo"),
            "on" | "enable" | "true" | "1" => true,
            "off" | "disable" | "false" | "0" => false,
            _ => {
                self.toast(
                    crate::i18n::t(
                        self.tool_labels,
                        "用法: /yolo [on|off|toggle]",
                        "Usage: /yolo [on|off|toggle]",
                    ),
                    true,
                );
                return;
            }
        };
        if enable {
            self.request_mode_switch("yolo");
        } else {
            self.commit_mode_switch("default");
        }
    }

    /// 处理 `/plan [on|off|toggle]` 快捷命令（缺省在 Plan 只读模式与 Default 间切换）。
    ///
    /// 参数:
    /// - `arg`: 可选开关参数
    pub(super) fn handle_plan_command(&mut self, arg: &str) {
        let sub = arg.trim().to_ascii_lowercase();
        let enable = match sub.as_str() {
            "" | "toggle" => !self.current_mode.eq_ignore_ascii_case("plan"),
            "on" | "enable" | "true" | "1" => true,
            "off" | "disable" | "false" | "0" => false,
            _ => {
                self.toast(
                    crate::i18n::t(
                        self.tool_labels,
                        "用法: /plan [on|off|toggle]",
                        "Usage: /plan [on|off|toggle]",
                    ),
                    true,
                );
                return;
            }
        };
        if enable {
            self.commit_mode_switch("plan");
        } else {
            self.commit_mode_switch("default");
        }
    }

    /// 【执行模式】【统一交互切换入口】当从非 YOLO 模式切入 YOLO 时强制弹出二次确认，其余模式即时切换并持久化。
    ///
    /// 参数:
    /// - `mode_id`: 目标模式标识或别名
    pub(super) fn request_mode_switch(&mut self, mode_id: &str) {
        // 【执行模式】【匹配后端】外部后端声明的原始标识优先，避免 ask、auto 等值被内核别名替换
        let declared = self.modes.iter().any(|m| m.id == mode_id)
            || self.config_options.iter().any(|opt| {
                (opt.id == "mode" || opt.category == "mode")
                    && opt.options.iter().any(|o| o.value == mode_id)
            });
        let parsed = ExecutionMode::parse(mode_id);
        let normalized = if declared {
            mode_id
        } else {
            parsed.map(ExecutionMode::as_str).unwrap_or(mode_id)
        };
        if matches!(parsed, Some(ExecutionMode::Yolo))
            && !self.current_mode.eq_ignore_ascii_case(normalized)
        {
            self.open_yolo_confirm_picker(normalized);
            return;
        }
        self.commit_mode_switch(normalized);
    }

    /// 【执行模式】【提交模式切换】真正应用模式到当前会话、持久化至 `backend-prefs.json` 并展示提示。
    ///
    /// 参数:
    /// - `mode_id`: 规范化后的模式标识
    pub(super) fn commit_mode_switch(&mut self, mode_id: &str) {
        self.set_mode(mode_id);
        let lang = self.tool_labels;
        let msg = match mode_id {
            "yolo" => crate::i18n::t(
                lang,
                "已切换为 YOLO 模式（所有文件修改与命令将免审批直接执行，已持久化）",
                "Switched to YOLO mode (all edits and commands auto-approved; saved)",
            )
            .to_string(),
            "plan" => crate::i18n::t(
                lang,
                "已切换为 Plan 只读规划模式（禁止写入与变更命令，已持久化）",
                "Switched to Plan read-only mode (edits and mutating commands blocked; saved)",
            )
            .to_string(),
            "accept-edits" => crate::i18n::t(
                lang,
                "已切换为 Accept Edits 模式（自动放行文件编辑，命令仍需确认，已持久化）",
                "Switched to Accept Edits mode (file edits auto-approved; commands ask; saved)",
            )
            .to_string(),
            "default" => crate::i18n::t(
                lang,
                "已切换为 Default 模式（修改文件与执行命令前请求确认，已持久化）",
                "Switched to Default mode (asks before edits and commands; saved)",
            )
            .to_string(),
            other => {
                if crate::i18n::is_en(lang) {
                    format!("Mode switched to: {other}")
                } else {
                    format!("模式切换为：{other}")
                }
            }
        };
        self.toast(msg, false);
    }

    /// 【执行模式】【自动恢复持久模式】在主后端会话就绪后同步用户持久化的执行模式（同一会话仅尝试一次）。
    pub(super) fn apply_preferred_mode_if_needed(&mut self) {
        if self.active_backend_id != 0 {
            return;
        }
        let Some(pref) = self
            .preferred_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let Some(sid) = self.transcript.session_id.clone() else {
            return;
        };
        if self.last_auto_applied_mode.as_deref() == Some(sid.as_str()) {
            return;
        }
        // 仅当后端声明支持该模式标识时下发同步，避免对不支持的外部后端发送无效配置
        let supported = self
            .config_options
            .iter()
            .find(|c| c.id == "mode" || c.category == "mode")
            .and_then(|c| {
                c.options
                    .iter()
                    .find(|o| o.value.eq_ignore_ascii_case(pref))
                    .map(|o| o.value.clone())
            })
            .or_else(|| {
                self.modes
                    .iter()
                    .find(|m| m.id.eq_ignore_ascii_case(pref))
                    .map(|m| m.id.clone())
            });
        let Some(target) = supported else {
            return;
        };
        self.last_auto_applied_mode = Some(sid.clone());
        if self.current_mode.eq_ignore_ascii_case(pref) {
            return;
        }
        self.current_mode = target.clone();
        if self
            .config_options
            .iter()
            .any(|c| c.id == "mode" || c.category == "mode")
        {
            self.set_config_option("mode", &target);
        } else if let Some(client) = &self.client {
            client.send(AcpCommand::SetMode {
                session_id: sid,
                mode_id: target,
            });
        }
    }

    /// 应用目标执行模式，主后端切换时同步写入 `backend-prefs.json` 与默认启动配置实现跨重启持久化。
    ///
    /// 参数:
    /// - `mode_id`: 目标模式标识
    pub(super) fn set_mode(&mut self, mode_id: &str) {
        self.current_mode = mode_id.to_string();
        if self.active_backend_id == 0 {
            self.preferred_mode = Some(mode_id.to_string());
            self.last_auto_applied_mode = self.transcript.session_id.clone();
            if self.primary_host.is_builtin
                && let Some(parsed) = ExecutionMode::parse(mode_id)
            {
                self.primary_host.builtin_launch.default_mode = Some(parsed);
                self.workers.builtin_launch.default_mode = Some(parsed);
            }
            self.remember_backend_choice(|prefs| prefs.execution_mode = Some(mode_id.into()));
        }
        if self
            .config_options
            .iter()
            .any(|c| c.id == "mode" || c.category == "mode")
        {
            self.set_config_option("mode", mode_id);
        } else if let (Some(client), Some(sid)) =
            (self.active_client(), self.transcript.session_id.clone())
        {
            client.send(AcpCommand::SetMode {
                session_id: sid,
                mode_id: mode_id.to_string(),
            });
        }
    }

    /// 快捷键循环切换执行模式（轮到 `yolo` 时同样触发安全二次确认）。
    pub(super) fn cycle_mode(&mut self) {
        let list: Vec<String> = self
            .config_options
            .iter()
            .find(|c| c.id == "mode" || c.category == "mode")
            .map(|c| c.options.iter().map(|o| o.value.clone()).collect())
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| self.modes.iter().map(|m| m.id.clone()).collect());
        if list.len() < 2 {
            return;
        }
        let pos = list
            .iter()
            .position(|m| m == &self.current_mode)
            .unwrap_or(0);
        let next = list[(pos + 1) % list.len()].clone();
        self.request_mode_switch(&next);
    }
}
