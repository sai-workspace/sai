//! 【终端启动】【历史回放】限制主循环每次处理的历史事件数量，避免按键等待整个队列清空。

use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedReceiver;

use super::App;
use crate::acp::AcpEvent;

const BATCH_EVENTS: usize = 128;
const BATCH_TIME: Duration = Duration::from_millis(3);

impl App {
    /// 【终端启动】【回放状态】无参数，返回内置主会话是否正在接收尚未完成的历史。
    pub(crate) fn replaying_history(&self) -> bool {
        self.connecting
            && self.pending_resume.is_some()
            && self.active_backend_id == 0
            && self.primary_host.is_builtin
            && self.transcript.session_id.is_none()
    }

    /// 【终端启动】【事件应用】将 epoch 对应的 event 按原流程交给主会话，返回是否需要立即重绘。
    pub(crate) fn apply_primary_event(&mut self, epoch: u64, event: AcpEvent) -> bool {
        let partial = self.replaying_history() && matches!(&event, AcpEvent::Update { .. });
        self.handle_primary_acp_event(epoch, event);
        !partial || !self.replaying_history()
    }

    /// 【终端启动】【分批回放】按原始顺序读取 rx，回放期间限制单批耗时和数量，返回是否需要重绘。
    pub(crate) fn drain_primary_events(
        &mut self,
        rx: &mut UnboundedReceiver<(u64, AcpEvent)>,
    ) -> bool {
        let start = Instant::now();
        let mut dirty = false;
        let mut count = 0;
        while let Ok((epoch, event)) = rx.try_recv() {
            dirty |= self.apply_primary_event(epoch, event);
            count += 1;
            if self.replaying_history() && (count >= BATCH_EVENTS || start.elapsed() >= BATCH_TIME)
            {
                break;
            }
        }
        dirty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::SessionUpdate;

    /// 【终端启动】【批次边界】无参数，核对大批历史不会被一次取完，且各批正文均按原顺序保留，无返回值。
    #[test]
    fn replay_yields_before_draining_all_updates() {
        let mut app = App::new(None, ".".into(), Some("resume".into()), false, false);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut expected = String::new();
        for i in 0..(2 * BATCH_EVENTS + 1) {
            let text = format!("{i} ");
            expected.push_str(&text);
            let update = SessionUpdate::AgentMessageChunk(text);
            tx.send((
                app.primary_host.epoch,
                AcpEvent::Update {
                    session_id: "resume".into(),
                    update,
                },
            ))
            .unwrap();
        }
        assert!(!app.drain_primary_events(&mut rx));
        assert!(rx.len() > BATCH_EVENTS);
        while !rx.is_empty() {
            assert!(!app.drain_primary_events(&mut rx));
        }
        assert_eq!(app.transcript.entries.last().unwrap().text, expected);
    }
}
