//! 【终端】【退出确认】区分随终端结束的本地会话和驻留界面的 Bot/子会话。

use super::{App, SessionLiveStatus};
use crate::i18n::{is_en, t};
use crate::ui::overlay::{PickerItem, PickerKind, PickerState};

impl App {
    /// 【终端】【退出范围】无参数，返回是否存在占用界面或运行中的本地会话。
    fn exit_work(&self) -> (bool, usize) {
        let mut local = 0;
        for (backend, bot, status, shell) in self
            .parallel_sessions
            .values()
            .map(|slot| {
                (
                    slot.backend_id,
                    &slot.active_bot,
                    slot.live_status(),
                    &slot.shell,
                )
            })
            .chain(std::iter::once((
                self.active_backend_id,
                &self.active_bot,
                self.current_session_live_status(),
                &self.shell,
            )))
        {
            if backend == 0
                && matches!(
                    status,
                    SessionLiveStatus::Running | SessionLiveStatus::WaitingInput
                )
            {
                local += 1;
            } else if bot.is_some() || shell.as_ref().is_some_and(|sh| !sh.exited()) {
                // 【终端】【退出范围】隐藏的 Shell 与本地绑定的 Bot 也会随终端退出
                local += 1;
            }
        }
        (self.personal_hub.is_some(), local)
    }

    /// 【终端】【请求退出】无参数，有在途任务或停留在 Bot 页面时打开选择器，否则结束主循环。
    pub(super) fn request_quit(&mut self) {
        self.last_ctrl_c = None;
        let (has_hub, local) = self.exit_work();
        if !has_hub
            && local == 0
            && self.current_bot_id().is_none()
            && self.child_tabs.active.is_none()
        {
            self.should_quit = true;
            return;
        }

        // 1. 【终端】【退出提示】本地工作无法脱离终端，明确告知退出影响
        let lang = self.tool_labels;
        let en = is_en(lang);
        let title = if local > 0 {
            if en {
                format!("Quit sai? {local} local session(s) will stop")
            } else {
                format!("退出 sai 将中断 {local} 个本地会话")
            }
        } else {
            t(lang, "退出 sai？", "Quit sai?").to_owned()
        };
        let items = vec![
            PickerItem::simple("cancel", t(lang, "取消退出", "Cancel"), "", false),
            PickerItem::simple(
                "leave",
                if local > 0 {
                    t(lang, "停止本地会话并退出", "Stop local sessions and quit")
                } else {
                    t(lang, "退出 sai", "Quit sai")
                },
                "",
                false,
            ),
        ];
        self.picker = Some(PickerState::new(
            PickerKind::Quit,
            title,
            items,
            usize::from(local == 0),
        ));
    }

    /// 【终端】【确认退出】接收选项标识 choice，无返回值。
    pub(super) fn confirm_quit(&mut self, choice: &str) {
        if choice == "leave" {
            self.should_quit = true;
        }
    }
}
