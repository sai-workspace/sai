//! 【侧边栏】【子会话标签】查看子代理记录，保留主会话的输入与事件归属。

use std::sync::Arc;

use sai_core::subagent::transcript_view::load_builtin_session_transcript;
use sai_core::transcript::Transcript;

use super::App;
use super::sidebar_scope::parent_matches_bot;
use crate::input::InputEditor;

#[derive(PartialEq, Eq)]
enum Source {
    Log(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildKind {
    ReadOnly,
    Interactive,
}

pub(crate) struct ChildTab {
    pub kind: ChildKind,
    pub worker_id: Option<String>,
    /// 共享服务 Worker 所属父会话 ID（本地日志子标签为 `None`）
    pub shared_parent: Option<String>,
    log_id: Option<String>,
    pub editor: InputEditor,
    pub controls: super::child_controls::ChildControls,
    pub(crate) pending_send: Option<u64>,
    pub title: String,
    pub transcript: Arc<Transcript>,
    pub busy: bool,
    #[allow(dead_code)]
    pub status: String,
    pub scroll: usize,
    pub follow: bool,
}

#[derive(Default)]
pub(crate) struct ChildTabs {
    pub(super) owner: String,
    pub(super) next_send: u64,
    pub tabs: Vec<ChildTab>,
    pub active: Option<usize>,
    pub(super) generation: u64,
}

impl ChildTabs {
    /// 【侧边栏】【查询子会话】返回前台子标签，主会话激活时返回空
    pub fn current(&self) -> Option<&ChildTab> {
        self.tabs.get(self.active?)
    }

    /// 【侧边栏】【查询子会话】返回可修改的前台子标签，主会话激活时返回空
    pub(super) fn current_mut(&mut self) -> Option<&mut ChildTab> {
        self.tabs.get_mut(self.active?)
    }
}

impl App {
    /// 【侧边栏】【当前归属键】Bot 会话返回 Bot ID，普通会话返回当前会话作用域键。
    fn current_child_scope(&self) -> Option<String> {
        if let Some(bot) = self.current_bot_id() {
            return Some(bot);
        }
        self.active_slot_key()
            .filter(|key| !key.trim().is_empty())
            .map(|key| format!("session:{key}"))
    }

    /// 【侧边栏】【检查归属】离开原 Bot 或会话时停止订阅并丢弃该作用域的子标签
    pub(super) fn sync_child_owner(&mut self) {
        if !self.child_tabs.tabs.is_empty()
            && self.current_child_scope().as_deref() != Some(self.child_tabs.owner.as_str())
        {
            self.select_child_tab(None);
            self.child_tabs.tabs.clear();
        }
    }

    /// 【侧边栏】【激活子标签】按 index 切换时间线，传入空值返回主会话
    pub(crate) fn select_child_tab(&mut self, index: Option<usize>) {
        if index == self.child_tabs.active || index.is_some_and(|i| i >= self.child_tabs.tabs.len())
        {
            return;
        }
        self.dismiss_input_history();
        let tabs = &mut self.child_tabs;
        tabs.generation = tabs.generation.wrapping_add(1);
        tabs.active = index;
        self.selection = None;
        self.dragging = false;
        self.dragging_scrollbar = false;
        self.reset_input_scrollbar();
    }

    /// 【侧边栏】【打开子标签】在 bot_id 下复用 source 对应的标签，用 title、status 和可选日志 transcript 初始化
    fn open_child_tab(
        &mut self,
        bot_id: String,
        source: Source,
        kind: ChildKind,
        title: String,
        status: String,
        transcript: Option<Transcript>,
    ) {
        self.sync_child_owner();
        let tabs = &mut self.child_tabs;
        tabs.owner = bot_id;
        let (worker_id, log_id) = match source {
            Source::Log(id) => (None, Some(id)),
        };
        let index = if let Some(i) = tabs
            .tabs
            .iter()
            .position(|tab| tab.worker_id == worker_id && tab.log_id == log_id)
        {
            if let Some(tr) = transcript {
                tabs.tabs[i].transcript = Arc::new(tr);
            }
            i
        } else {
            tabs.tabs.push(ChildTab {
                worker_id,
                shared_parent: None,
                log_id,
                kind,
                editor: InputEditor::new(),
                controls: Default::default(),
                pending_send: None,
                title,
                status,
                transcript: Arc::new(transcript.unwrap_or_default()),
                busy: false,
                scroll: 0,
                follow: true,
            });
            tabs.tabs.len() - 1
        };
        self.select_child_tab(Some(index));
    }

    /// 【侧边栏】【定位子代理】用 entry 匹配可读日志，返回是否打开了子标签
    pub(super) fn open_bot_subagent(&mut self, entry: u64) -> bool {
        let Some(bot) = self.current_bot_id() else {
            return false;
        };
        let Some(agent) = self.subagents.agents.iter().find(|a| a.entry_id == entry) else {
            return false;
        };
        let id = agent.id.as_deref();
        let title = agent.role_label().to_owned();
        // 1. 【侧边栏】【本地子代理】本进程 Worker 保留原会话切换能力，其他子代理尝试加载本地日志
        if let Some(id) = id {
            let key = sai_core::worker::worker_slot_key(id);
            if self
                .parallel_sessions
                .get(&key)
                .and_then(|s| s.worker.as_ref())
                .is_some_and(|w| parent_matches_bot(&w.parent_session_id, &bot))
            {
                self.switch_or_load_session(key);
                return true;
            }
        }
        if let Some(id) = id
            && let Some(tr) = self.subagents.load_agent_transcript(agent)
        {
            self.open_child_tab(
                bot,
                Source::Log(id.to_owned()),
                ChildKind::ReadOnly,
                title,
                "本地记录".into(),
                Some(tr),
            );
            return true;
        }
        false
    }

    /// 【侧边栏】【打开共享 Worker】为当前会话打开或复用共享服务 Worker 子标签。
    ///
    /// 参数:
    /// - `parent`: Worker 所属父会话 ID
    /// - `snapshot`: 共享服务推送的 Worker 详情快照
    pub(super) fn open_shared_worker_tab(
        &mut self,
        parent: String,
        snapshot: &sai_core::worker::runtime::WorkerDetailSnapshot,
    ) {
        let scope_owner = self
            .current_child_scope()
            .unwrap_or_else(|| format!("session:{parent}"));
        self.sync_child_owner();
        let tabs = &mut self.child_tabs;
        tabs.owner = scope_owner;
        let worker_id = snapshot.summary.worker_id.clone();
        let title = if snapshot.summary.name.trim().is_empty() {
            worker_id.clone()
        } else {
            snapshot.summary.name.clone()
        };
        let kind = if snapshot.summary.is_interactive() {
            ChildKind::Interactive
        } else {
            ChildKind::ReadOnly
        };
        let status = format!(
            "{} · {}",
            snapshot.summary.status,
            crate::paths::collapse_home_dir(&snapshot.summary.cwd)
        );
        let mut controls = super::child_controls::ChildControls {
            cwd: snapshot.summary.cwd.clone(),
            model: snapshot.summary.model.clone(),
            ..Default::default()
        };
        let options = if kind == ChildKind::Interactive {
            snapshot.config_options.clone()
        } else {
            Vec::new()
        };
        controls.refresh(snapshot.pending_permission.clone(), options);
        let existing = tabs.tabs.iter().position(|tab| {
            tab.shared_parent.as_deref() == Some(parent.as_str())
                && tab.worker_id.as_deref() == Some(worker_id.as_str())
        });
        let index = if let Some(i) = existing {
            let tab = &mut tabs.tabs[i];
            tab.kind = kind;
            tab.title = title;
            tab.busy = snapshot.busy;
            tab.status = status;
            tab.controls = controls;
            let mut next = snapshot.transcript.clone();
            std::sync::Arc::make_mut(&mut next).restore_worker_folds(&tab.transcript);
            tab.transcript = next;
            i
        } else {
            tabs.tabs.push(ChildTab {
                worker_id: Some(worker_id),
                shared_parent: Some(parent),
                log_id: None,
                kind,
                editor: InputEditor::new(),
                controls,
                pending_send: None,
                title,
                status,
                transcript: snapshot.transcript.clone(),
                busy: snapshot.busy,
                scroll: 0,
                follow: true,
            });
            tabs.tabs.len() - 1
        };
        self.select_child_tab(Some(index));
    }

    /// 【侧边栏】【读取历史子会话】按 sid 查找当前 Bot 已归档的内置子会话，返回是否已打开
    pub(super) fn open_bot_history_child(&mut self, sid: &str) -> bool {
        // 1. 【共享服务】【点击共享 Worker】优先解析远程槽位键，避免把共享键发给主后端
        if let Some((parent, worker_id)) = super::worker_shared::parse_shared_worker_slot_key(sid) {
            let parent = parent.to_owned();
            let worker_id = worker_id.to_owned();
            match self
                .workers
                .shared
                .snapshot_for(&parent, &worker_id)
                .cloned()
            {
                Some(snapshot) => self.open_shared_worker_tab(parent, &snapshot),
                None => self.toast(format!("未找到共享 Worker `{worker_id}` 的最新状态"), true),
            }
            return true;
        }
        let Some(bot) = self.current_bot_id() else {
            return false;
        };
        if self.parallel_sessions.contains_key(sid)
            || self.transcript.session_id.as_deref() == Some(sid)
        {
            return false;
        }
        let Some(summary) = self
            .recent_sessions
            .iter()
            .find(|s| s.session_id == sid && s.backend == "builtin")
        else {
            return false;
        };
        if !self.is_owned_child_session(sid, summary.parent_session_id.as_deref()) {
            return false;
        }
        let Some(tr) = load_builtin_session_transcript(sid) else {
            return false;
        };
        self.open_child_tab(
            bot,
            Source::Log(sid.to_owned()),
            ChildKind::ReadOnly,
            summary.title.clone(),
            "历史记录".into(),
            Some(tr),
        );
        true
    }
}

/// 【子会话】【草稿回看】无参数，验证子标签滚动只改变自身视口，切回主会话时释放抓取，无返回值。
#[cfg(test)]
#[test]
fn input_scrollbar_stays_with_active_editor() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::{Terminal, backend::TestBackend};

    let mut app = App::new(None, "/tmp".into(), None, false, false);
    app.connecting = false;
    app.active_bot = Some(("test".into(), "test".into()));
    app.editor.set_text("主会话\n".repeat(18));
    app.open_child_tab(
        "test".into(),
        Source::Log("child".into()),
        ChildKind::Interactive,
        "子会话".into(),
        String::new(),
        None,
    );
    app.child_tabs
        .current_mut()
        .unwrap()
        .editor
        .set_text("子会话\n".repeat(18));
    let mut term = Terminal::new(TestBackend::new(90, 28)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let rail = app.last_hits.input_scrollbar.unwrap().area;
    let event = |kind| MouseEvent {
        kind,
        column: rail.x,
        row: rail.y,
        modifiers: KeyModifiers::NONE,
    };
    assert!(app.handle_mouse(event(MouseEventKind::Down(MouseButton::Left))));
    term.draw(|frame| app.render(frame)).unwrap();
    assert!(app.last_hits.cursor_pos.is_none());
    assert!(app.child_tabs.current().unwrap().follow);
    app.select_child_tab(None);
    term.draw(|frame| app.render(frame)).unwrap();
    app.handle_mouse(event(MouseEventKind::Drag(MouseButton::Left)));
    term.draw(|frame| app.render(frame)).unwrap();
    assert!(app.last_hits.cursor_pos.is_some());
    app.select_child_tab(Some(0));
    term.draw(|frame| app.render(frame)).unwrap();
    assert!(app.last_hits.cursor_pos.is_none());
}
