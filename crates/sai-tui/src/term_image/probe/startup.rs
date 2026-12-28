//! 【终端启动】【图像协商】只过滤待确认的图形应答；普通输入与首帧不等待终端回复。

use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyModifiers};

use super::probe_response::{ProbeReply, ProbeResponse};
use super::{
    PROBED, ProbedCapabilities, in_legacy_multiplexer, known_kitty_graphics_env,
    supports_active_vt_probe, supports_iterm_inline_image, supports_sixel_env,
};

const QUERY_ID: u32 = 314_159_265;
const QUERY: &[u8] = b"\x1b_Gi=314159265,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";
const PREFIX_WAIT: Duration = Duration::from_millis(12);
const REPLY_WAIT: Duration = Duration::from_millis(200);

/// 【终端启动】【图像协商】在主循环中消费输入线程已读出的事件，不直接读取终端。
#[derive(Default)]
pub(crate) struct GraphicsProbe {
    response: Option<ProbeResponse>,
    started: Option<Instant>,
    deadline: Option<Instant>,
}

impl GraphicsProbe {
    /// 【终端启动】【发送查询】无参数，按环境决定是否发出一次查询，立即返回应答过滤器。
    pub(crate) fn start() -> Self {
        if !supports_active_vt_probe(cfg!(windows))
            || PROBED.get().is_some()
            || !io::stdin().is_terminal()
            || !io::stdout().is_terminal()
            || in_legacy_multiplexer()
            || supports_iterm_inline_image()
            || known_kitty_graphics_env()
            || supports_sixel_env()
        {
            return Self::default();
        }
        let mut out = io::stdout().lock();
        if out.write_all(QUERY).and_then(|_| out.flush()).is_err() {
            return Self::default();
        }
        Self::waiting()
    }

    /// 【终端启动】【应答状态】无参数，返回仅等待图像应答的过滤器，没有收到前缀时不启动计时器。
    fn waiting() -> Self {
        Self {
            response: Some(ProbeResponse::new(QUERY_ID)),
            started: Some(Instant::now()),
            deadline: None,
        }
    }

    /// 【终端启动】【输入时限】无参数，返回候选前缀剩余等待时间，普通输入不设置时限。
    pub(crate) fn remaining(&self) -> Option<Duration> {
        self.deadline
            .map(|end| end.saturating_duration_since(Instant::now()))
    }

    /// 【终端启动】【残缺应答】无参数，丢弃已确认的残缺协议片段，返回尚未分发的用户按键。
    pub(crate) fn expire(&mut self) -> Vec<Event> {
        self.deadline = None;
        let mut events = Vec::new();
        if let Some(response) = &mut self.response {
            response.finish_query();
            response.drain_ready(&mut events);
        }
        events
    }

    /// 【终端启动】【候选输入】根据 event 和查询时长决定是否交给解析器，静默终端不长期延迟独立 Esc。
    fn candidate(&self, event: &Event) -> bool {
        matches!(event, Event::Key(key) if
            (key.code == KeyCode::Esc && self.started.is_some_and(|start| start.elapsed() < REPLY_WAIT))
            || (key.code == KeyCode::Char('_') && key.modifiers.contains(KeyModifiers::ALT)))
    }

    /// 【终端启动】【拆分应答】将 event 中的真实输入按序追加至 events，返回是否需要按新图像协议重绘。
    pub(crate) fn push(&mut self, event: Event, events: &mut Vec<Event>) -> bool {
        // 1. 【终端启动】【快速分发】粘贴、鼠标和普通按键直接转交，完整 APC 前缀仍可识别迟到应答
        if self.response.is_none() || (self.deadline.is_none() && !self.candidate(&event)) {
            events.push(event);
            return false;
        }
        // 2. 【终端启动】【解析片段】只在前缀确认时延长一次等待，避免连续输入无限推迟超时
        let response = self.response.as_mut().expect("过滤器已初始化");
        let before = response.pending_prefix();
        let reply = response.push(event);
        response.drain_ready(events);
        let after = response.pending_prefix();
        if before != after {
            self.deadline = after
                .map(|confirmed| Instant::now() + if confirmed { REPLY_WAIT } else { PREFIX_WAIT });
        }
        if let Some(ProbeReply::Kitty(supported)) = reply {
            self.response = None;
            let caps = ProbedCapabilities {
                kitty: Some(supported),
                ..Default::default()
            };
            return PROBED.set(caps).is_ok() && supported;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    /// 【终端启动】【输入回放】无参数，验证独立 ESC、普通按键和粘贴不会等待完整协议超时，无返回值。
    #[test]
    fn ordinary_input_and_isolated_escape_are_not_discarded() {
        let mut probe = GraphicsProbe::waiting();
        let mut events = Vec::new();
        let paste = Event::Paste("abc".into());
        assert!(!probe.push(paste.clone(), &mut events));
        assert_eq!(events, [paste]);
        assert!(probe.remaining().is_none());
        let escape = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        probe.push(escape.clone(), &mut events);
        assert!(probe.remaining().unwrap() <= PREFIX_WAIT);
        assert_eq!(probe.expire(), [escape]);
        assert!(probe.remaining().is_none());
    }

    /// 【终端启动】【静默终端】无参数，验证查询期结束后不再延迟普通 Esc，无返回值。
    #[test]
    fn escape_after_startup_is_immediate() {
        let mut probe = GraphicsProbe::waiting();
        probe.started = Some(Instant::now() - REPLY_WAIT);
        let mut out = Vec::new();
        let escape = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!probe.push(escape.clone(), &mut out));
        assert_eq!(out, [escape]);
        assert!(probe.remaining().is_none());
    }

    /// 【终端启动】【交错事件】无参数，验证错误编号应答不修改能力且保留中途的焦点与粘贴事件，无返回值。
    #[test]
    fn fragmented_unrelated_reply_does_not_consume_paste_or_focus() {
        let mut probe = GraphicsProbe::waiting();
        let mut events = Vec::new();
        for ch in "\x1b_Gi=22;OK\x1b\\".chars() {
            let key = if ch == '\x1b' {
                KeyCode::Esc
            } else {
                KeyCode::Char(ch)
            };
            assert!(!probe.push(
                Event::Key(KeyEvent::new(key, KeyModifiers::NONE)),
                &mut events
            ));
            if ch == ';' {
                probe.push(Event::FocusGained, &mut events);
                probe.push(Event::Paste("p".into()), &mut events);
            }
        }
        assert_eq!(events, [Event::FocusGained, Event::Paste("p".into())]);
        assert!(probe.remaining().is_none());
    }
}
