//! 【终端启动】【可见正文】历史恢复时先绘制末尾完整回合，早期正文在主循环空闲时分批排版。

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyModifiers, MouseEventKind};

use super::{
    BuiltBody, EntryKind, FoldSection, MdCache, ToolLabelStyle, Transcript, USER_TEXT_FOLD_LIMIT,
    build_body, build_from,
};

const INITIAL_TURNS: usize = 4;
const WARM_TIME: Duration = Duration::from_millis(3);
const WARM_ENTRIES: usize = 64;

/// 【终端启动】【预排进度】只记录会话标识和位置，不持有正文、渲染行或第二份时间线。
pub(super) struct Resume {
    session: String,
    first: usize,
    next: usize,
    width: u16,
}

impl MdCache {
    /// 【终端启动】【标记恢复】根据 transcript 记录待优先显示的长历史，短历史直接绘制，无返回值。
    pub(crate) fn request_resume(&mut self, transcript: &Transcript) {
        self.resume = None;
        let Some(session) = transcript.session_id.as_ref() else {
            return;
        };
        let entries = &transcript.entries;
        if entries.len() < 32
            || (entries.len() < 256
                && entries.iter().map(|entry| entry.text.len()).sum::<usize>() < 256 * 1024)
        {
            return;
        }
        self.resume = Some(Resume {
            session: session.clone(),
            first: 0,
            next: 0,
            width: 0,
        });
    }

    /// 【终端启动】【空闲调度】无参数，返回是否已经绘制历史末尾且还需预排早期正文。
    pub(crate) fn warming_history(&self) -> bool {
        self.resume.as_ref().is_some_and(|state| state.next != 0)
    }

    /// 【终端启动】【交互坐标】根据 event 判断是否需要在处理定位、鼠标或选区前恢复完整行号，返回是否应立即重绘。
    pub(crate) fn finish_before_input(&mut self, event: &Event) -> bool {
        if !self.warming_history() {
            return false;
        }
        let needs_positions = match event {
            Event::Mouse(mouse) => !matches!(mouse.kind, MouseEventKind::Moved),
            Event::Key(key) => {
                !matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace)
                    || key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
            }
            Event::Resize(_, _) => true,
            _ => false,
        };
        if needs_positions {
            self.resume = None;
        }
        needs_positions
    }

    /// 【终端启动】【提前排版】用 transcript 中的原文准备下一批折行和 Markdown，返回是否需要完整重绘。
    pub(crate) fn warm_history(&mut self, transcript: &Transcript) -> bool {
        let Some(mut state) = self.resume.take() else {
            return false;
        };
        if transcript.session_id.as_ref() != Some(&state.session)
            || state.next > transcript.entries.len()
        {
            return true;
        }
        // 1. 【终端启动】【逆序预排】每次只处理一小批，沿用前台宽度、主题与缓存预算
        let start = Instant::now();
        for _ in 0..WARM_ENTRIES {
            if state.next == 0 {
                break;
            }
            state.next -= 1;
            let entry = &transcript.entries[state.next];
            match &entry.kind {
                EntryKind::Assistant { .. }
                    if transcript.compaction_expanded(entry.id).is_none() =>
                {
                    self.render(entry.id, &entry.text, state.width);
                }
                EntryKind::User { images, .. } if images.is_empty() => {
                    let limit = transcript
                        .fold_reveal(entry.id, FoldSection::UserText)
                        .effective_limit(USER_TEXT_FOLD_LIMIT);
                    if limit == USER_TEXT_FOLD_LIMIT {
                        self.visit_user_lines(
                            entry.id,
                            entry.text.trim_matches('\n'),
                            usize::from(state.width - 2),
                            limit,
                            |_, _, _, _| {},
                        );
                    }
                }
                _ => {}
            }
            if start.elapsed() >= WARM_TIME {
                break;
            }
        }
        // 2. 【终端启动】【完整行号】结束后只进行一次完整绘制，期间不反复移动滚动条和选区坐标
        if state.next == 0 {
            return true;
        }
        self.resume = Some(state);
        false
    }
}

/// 【终端启动】【回合边界】从 transcript 尾部选取 turns 个完整回合的起点，避免截断插话与工具组。
fn turn_start(transcript: &Transcript, turns: usize) -> usize {
    let mut starts = transcript
        .entries
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, entry)| {
            matches!(entry.kind, EntryKind::User { steer: false, .. })
                && !entry.text.trim().is_empty()
        });
    let Some((start, _)) = starts.nth(turns - 1) else {
        return 0;
    };
    if transcript
        .active_turn_folds()
        .iter()
        .any(|fold| fold.start_idx < start && fold.anchor_idx >= start)
    {
        return 0;
    }
    start
}

/// 【终端启动】【底部优先】按 view、width、height 和 elapsed_ms 绘制时间线，复用 cache，返回覆盖可见区域的完整回合或全量正文。
pub(in crate::ui) fn build_view(
    view: &crate::ui::ViewState<'_>,
    width: u16,
    height: usize,
    elapsed_ms: u64,
    cache: &mut MdCache,
) -> BuiltBody {
    let child = view.child_tabs.current();
    let transcript = child.map_or(view.transcript, |tab| tab.transcript.as_ref());
    let subagents = if child.is_some() {
        &[][..]
    } else {
        view.subagents
    };
    let busy = child.map_or(view.busy, |tab| tab.busy);
    let follow = child.is_none()
        && view.auto_follow
        && view.scroll_target_entry.is_none()
        && view.selection.is_none()
        && !view.dragging_scrollbar
        && transcript.compaction_preview().is_none();
    build_following(
        transcript,
        subagents,
        width,
        height,
        busy,
        elapsed_ms,
        view.tool_labels,
        cache,
        follow,
    )
}

/// 【终端启动】【可见回合】按 width、height、busy、elapsed_ms 和 labels 绘制 transcript 与 subagents，follow 时利用 cache 优先返回尾部，其他情况返回完整正文。
#[allow(clippy::too_many_arguments)]
fn build_following(
    transcript: &Transcript,
    subagents: &[crate::subagent::Agent],
    width: u16,
    height: usize,
    busy: bool,
    elapsed_ms: u64,
    labels: ToolLabelStyle,
    cache: &mut MdCache,
    follow: bool,
) -> BuiltBody {
    if let Some(mut state) = cache.resume.take()
        && follow
        && transcript.session_id.as_ref() == Some(&state.session)
        && (state.width == 0 || state.width == width.max(16))
    {
        // 1. 【终端启动】【首屏范围】不足一屏时扩大回合数；首个用户条必须位于视口之外以保留置顶提示
        let mut turns = INITIAL_TURNS;
        let mut first = if state.first == 0 {
            turn_start(transcript, turns)
        } else {
            state.first
        };
        while first > 0 && first < transcript.entries.len() {
            let body = build_from(
                transcript, subagents, width, busy, elapsed_ms, labels, cache, first,
            );
            if body.rows.len() > height + 1 {
                state.width = width.max(16);
                if state.first == 0 {
                    state.next = first;
                } else {
                    state.next = state.next.min(first);
                }
                state.first = first;
                cache.resume = Some(state);
                return body;
            }
            turns *= 2;
            first = turn_start(transcript, turns);
        }
    }
    // 2. 【终端启动】【完整排版】跳转、选择、切换会话和非跟随状态一律使用精确行号
    build_body(
        transcript, subagents, width, busy, elapsed_ms, labels, cache,
    )
}

#[cfg(test)]
#[path = "resume_tests.rs"]
mod tests;
