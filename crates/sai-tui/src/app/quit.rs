//! 【终端】【退出确认】区分随终端结束的本地会话和由守护进程托管的 Bot。

use std::collections::BTreeSet;
use std::time::Duration;

use sai_server::ipc::attach::AttachClient;

use super::{App, SessionLiveStatus};
use crate::i18n::{is_en, t};
use crate::personal::daemon_attach::DaemonAttachEvent;
use crate::ui::overlay::{PickerItem, PickerKind, PickerState};

impl App {
    /// 【终端】【退出范围】无参数，返回在线或正在附着的常驻 Bot 标识，以及退出会中断的本地会话数。
    fn exit_work(&self) -> (BTreeSet<String>, usize) {
        // 1. 【终端】【识别常驻会话】补充侧栏尚未刷新的附着槽位，排除本地绑定
        let mut bots: BTreeSet<_> = self
            .personal_live
            .cached_bots
            .iter()
            .filter(|bot| bot.online)
            .map(|bot| bot.bot_id.clone())
            .collect();
        let mut local = 0;
        for (backend, bot, status) in self
            .parallel_sessions
            .values()
            .map(|slot| (slot.backend_id, &slot.active_bot, slot.live_status()))
            .chain(std::iter::once((
                self.active_backend_id,
                &self.active_bot,
                self.current_session_live_status(),
            )))
        {
            if backend != 0
                && let Some((id, _)) = bot
            {
                bots.insert(id.clone());
            } else if matches!(
                status,
                SessionLiveStatus::Running | SessionLiveStatus::WaitingInput
            ) {
                local += 1;
            }
        }
        (bots, local)
    }

    /// 【终端】【请求退出】无参数，有在途任务或停留在 Bot 页面时打开选择器，否则结束主循环。
    pub(super) fn request_quit(&mut self) {
        self.last_ctrl_c = None;
        let (bots, local) = self.exit_work();
        if bots.is_empty()
            && local == 0
            && self.personal_hub.is_none()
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
        let mut items = vec![PickerItem::simple(
            "cancel",
            t(lang, "取消退出", "Cancel"),
            "",
            false,
        )];
        if bots.is_empty() {
            let label = if local > 0 {
                t(lang, "停止本地会话并退出", "Stop local sessions and quit")
            } else {
                t(lang, "退出 sai", "Quit sai")
            };
            items.push(PickerItem::simple("leave", label, "", false));
        } else {
            // 2. 【终端】【停止范围】每个停止操作只指向确认时显示的一个 Bot
            let count = bots.len();
            let keep = if en {
                format!("Quit and keep {count} bot(s) running in the background")
            } else {
                format!("退出，保留 {count} 个 Bot 在后台运行")
            };
            items.push(PickerItem::simple("leave", keep, "", false));
            for id in bots {
                let label = if en {
                    format!("Stop bot {id} and quit")
                } else {
                    format!("停止 Bot {id} 并退出")
                };
                let detail = if count > 1 {
                    t(lang, "其他 Bot 继续运行", "Other bots keep running")
                } else {
                    t(lang, "保留会话记录", "Keep conversation history")
                };
                items.push(PickerItem::simple(
                    format!("stop:{id}"),
                    label,
                    detail,
                    false,
                ));
            }
        }
        self.picker = Some(PickerState::new(
            PickerKind::Quit,
            title,
            items,
            usize::from(local == 0),
        ));
    }

    /// 【终端】【确认退出】接收选项标识 choice，仅明确选择停止时向守护进程发送请求，无返回值。
    pub(super) fn confirm_quit(&mut self, choice: &str) {
        if choice == "leave" {
            self.should_quit = true;
            return;
        }
        let Some(id) = choice.strip_prefix("stop:") else {
            return;
        };
        // 1. 【终端】【附着检查】等待启动完成，避免停止后附着流程再次启动同一 Bot
        if self.active_backend_id != 0
            && self.connecting
            && self.active_bot.as_ref().is_some_and(|(bot, _)| bot == id)
            || self.parallel_sessions.values().any(|slot| {
                slot.backend_id != 0
                    && slot.connecting
                    && slot.active_bot.as_ref().is_some_and(|(bot, _)| bot == id)
            })
        {
            self.quit_error(t(
                self.tool_labels,
                "Bot 正在连接，请稍后重试",
                "Bot connecting, please retry",
            ));
            return;
        }
        let Some(tx) = self.personal_live.daemon_tx.clone() else {
            self.quit_error(t(self.tool_labels, "未连接守护进程", "Daemon unavailable"));
            return;
        };
        // 2. 【终端】【停止常驻会话】限制等待时间，收到停止回执后才可退出
        self.stopping_bot = true;
        let id = id.to_owned();
        let title = t(self.tool_labels, "正在停止 Bot…", "Stopping bot…");
        self.picker = Some(PickerState::new(
            PickerKind::Quit,
            title,
            vec![PickerItem::simple("pending", &id, "", false)],
            0,
        ));
        let client = self.personal_live.daemon_client.clone();
        tokio::spawn(async move {
            let result = tokio::time::timeout(Duration::from_secs(5), async {
                let client = match client {
                    Some(client) => client,
                    None => AttachClient::discover(None).await?,
                };
                client.stop_bot(&id).await
            })
            .await;
            let stopped = matches!(result, Ok(Ok(_)));
            let _ = tx.send(DaemonAttachEvent::BotStoppedForQuit { stopped });
        });
    }

    /// 【终端】【停止回执】根据 stopped 决定是否退出，未确认时保留终端并提示，无返回值。
    pub(crate) fn finish_bot_quit(&mut self, stopped: bool) {
        if !std::mem::take(&mut self.stopping_bot) {
            return;
        }
        self.picker = None;
        if stopped {
            self.should_quit = true;
        } else {
            self.quit_error(t(
                self.tool_labels,
                "无法确认 Bot 已停止，未退出",
                "Could not confirm bot stopped. Staying open.",
            ));
        }
    }

    /// 【终端】【退出失败】将 message 显示在当前可见页面，无返回值。
    fn quit_error(&mut self, message: &str) {
        if let Some(hub) = &mut self.personal_hub {
            hub.set_status(message, true);
        } else {
            self.toast(message, true);
        }
    }
}
