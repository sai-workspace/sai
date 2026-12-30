//! 【输入预测】【终端交互】选择独立模型、接收临时预览并将建议写入可编辑草稿。

use crate::i18n::t;
use crate::kernel::prediction::PredictionMenu;
use crate::ui::overlay::{PickerItem, PickerKind, PickerState};

use super::App;

impl App {
    /// 【输入预测】【检查草稿】无参数，返回当前主会话能否显示和接收建议。
    fn prediction_available(&self) -> bool {
        self.active_backend_id == 0
            && self.primary_host.is_builtin
            && self.active_worker.is_none()
            && self.active_bot.is_none()
            && !self.connecting
            && !self.is_generating()
            && self.transcript.session_id.is_some()
            && self.editor.is_empty()
            && self.pending_images.is_empty()
            && self.queued_messages.is_empty()
    }

    /// 【输入预测】【接收预览】按当前草稿和 prompt_id 核对 text，不改变编辑器或历史，无返回值。
    pub(super) fn receive_prediction(&mut self, prompt_id: u64, text: String) {
        if self.prediction_available() {
            self.transcript.receive_prediction(prompt_id, text);
        }
    }

    /// 【输入预测】【可见候选】无参数，返回是否可在主输入框预览和接受建议。
    pub(super) fn can_preview_prediction(&self) -> bool {
        self.child_tabs.active.is_none() && self.prediction_available()
    }

    /// 【输入预测】【接受候选】无参数，将当前预览一次性写入草稿并把光标移至末尾，不提交。
    pub(super) fn accept_prediction(&mut self) {
        if self.can_preview_prediction()
            && let Some(text) = self.transcript.input_prediction()
        {
            self.editor.set_text(text);
            self.transcript.dismiss_prediction();
        }
    }

    /// 【输入预测】【配置命令】处理 /predict 后的参数 arg，打开可搜索的选择器或保存并通知内核，无返回值。
    pub(super) fn handle_prediction_command(&mut self, arg: &str) {
        let lang = self.tool_labels;
        if !self.primary_host.is_builtin
            || self.active_backend_id != 0
            || self.active_worker.is_some()
            || self.active_bot.is_some()
        {
            self.toast(
                t(
                    lang,
                    "输入预测仅用于内置主会话",
                    "Suggestions require built-in chat",
                ),
                true,
            );
            return;
        }
        let Some(path) = self.connect_models_path() else {
            self.toast(
                t(lang, "无法定位 agent.json", "Cannot locate agent.json"),
                true,
            );
            return;
        };
        let launch = &self.primary_host.builtin_launch;
        let arg = arg.trim();
        // 1. 【输入预测】【模型目录】跟随、关闭和已配置的模型共用一个选择器
        if matches!(arg, "" | "model") {
            match PredictionMenu::load(&path, launch) {
                Ok(menu) => self.open_prediction_picker(menu),
                Err(err) => self.toast(format!("/predict · {err:#}"), true),
            }
            return;
        }
        // 2. 【输入预测】【保存设置】清除旧候选并只更新内置内核，不切换主模型
        match PredictionMenu::save(&path, launch, arg) {
            Ok(config) => {
                self.transcript.dismiss_prediction();
                for slot in self.parallel_sessions.values_mut() {
                    slot.transcript.invalidate_prediction();
                }
                self.set_config_option("__reload_prediction__", "");
                let value = match config.selected() {
                    "off" => t(lang, "已关闭", "Off"),
                    "auto" => t(lang, "跟随正文模型", "Follow reply model"),
                    id => id,
                };
                self.toast(
                    format!("{} · {value}", t(lang, "输入预测", "Input suggestions")),
                    false,
                );
            }
            Err(err) => self.toast(
                format!(
                    "{} · {err:#}",
                    t(
                        lang,
                        "无法保存预测设置",
                        "Could not save prediction settings"
                    )
                ),
                true,
            ),
        }
    }

    /// 【输入预测】【打开选择器】将 menu 中的可用模型转换为本地化选项，定位当前设置，无返回值。
    fn open_prediction_picker(&mut self, menu: PredictionMenu) {
        let lang = self.tool_labels;
        let current = menu.config.selected();
        let mut items = vec![
            PickerItem::simple(
                "auto",
                t(lang, "跟随正文模型", "Follow reply model"),
                t(
                    lang,
                    "每次回复后额外请求一次 · Tab 接受",
                    "One extra request per reply · Tab to accept",
                ),
                current == "auto",
            ),
            PickerItem::simple(
                "off",
                t(lang, "关闭输入预测", "Disable suggestions"),
                t(lang, "停止发送预测请求", "Skip prediction requests"),
                current == "off",
            ),
        ];
        for (id, name) in menu.models {
            let active = id.eq_ignore_ascii_case(current);
            items.push(PickerItem::simple(id.clone(), name, id, active));
        }
        let selected = items.iter().position(|item| item.active).unwrap_or(0);
        self.picker = Some(PickerState::new(
            PickerKind::Prediction,
            t(
                lang,
                "输入预测模型 (/predict)",
                "Suggestion model (/predict)",
            ),
            items,
            selected,
        ));
    }
}

#[cfg(test)]
mod tests;
