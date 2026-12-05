//! 【执行模式】【斜杠命令处理】处理 `/mode [id]`、`/yolo [on|off|toggle]` 与 `/plan [on|off|toggle]`
//! 命令，支持内置内核与外部 ACP 后端的模式快速切换。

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
        let target = ExecutionMode::parse(trimmed)
            .map(|m| m.as_str().to_string())
            .unwrap_or_else(|| trimmed.to_string());
        self.apply_mode_switch(&target);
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
                self.toast("用法: /yolo [on|off|toggle]", true);
                return;
            }
        };
        if enable {
            self.apply_mode_switch("yolo");
        } else {
            self.apply_mode_switch("default");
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
                self.toast("用法: /plan [on|off|toggle]", true);
                return;
            }
        };
        if enable {
            self.apply_mode_switch("plan");
        } else {
            self.apply_mode_switch("default");
        }
    }

    fn apply_mode_switch(&mut self, mode_id: &str) {
        self.set_mode(mode_id);
        let msg = match mode_id {
            "yolo" => "已切换为 YOLO 模式（所有文件修改与命令将免审批直接执行）".to_string(),
            "plan" => "已切换为 Plan 只读规划模式（禁止写入与变更命令）".to_string(),
            "accept-edits" => "已切换为 Accept Edits 模式（自动放行文件编辑，命令仍需确认）".to_string(),
            "default" => "已切换为 Default 模式（修改文件与执行命令前请求确认）".to_string(),
            other => format!("模式切换为：{other}"),
        };
        self.toast(msg, false);
    }
}
