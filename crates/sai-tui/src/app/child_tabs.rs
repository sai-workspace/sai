//! 【侧边栏】【子会话标签】查看子代理记录并向当前 Bot 的 Worker 发送消息，保留主会话的输入与事件归属。

use std::sync::Arc;

use sai_core::subagent::transcript_view::load_builtin_session_transcript;
use sai_core::transcript::Transcript;
use sai_core::worker::WorkerSummary;

use super::App;
use super::sidebar_scope::{parent_matches_bot, parse_daemon_worker_slot_key};
use crate::input::InputEditor;
use crate::personal::child_sync::{self, ChildSnapshot};

#[derive(PartialEq, Eq)]
enum Source {
    Worker(String),
    Log(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildKind {
    ReadOnly,
    Interactive,
}

impl ChildKind {
    /// 【侧边栏】【识别输入状态】根据 worker 的生命周期返回子标签类型
    fn for_worker(worker: &WorkerSummary) -> Self {
        if worker.is_interactive() {
            Self::Interactive
        } else {
            Self::ReadOnly
        }
    }
}

pub(crate) struct ChildTab {
    pub kind: ChildKind,
    pub worker_id: Option<String>,
    log_id: Option<String>,
    pub editor: InputEditor,
    pub controls: super::child_controls::ChildControls,
    pub(crate) pending_send: Option<u64>,
    pub title: String,
    pub transcript: Arc<Transcript>,
    pub busy: bool,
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
    subscription: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for ChildTabs {
    /// 【侧边栏】【释放订阅】关闭终端时停止读取子会话
    fn drop(&mut self) {
        if let Some(task) = self.subscription.take() {
            task.abort();
        }
    }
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
    /// 【侧边栏】【检查归属】离开原 Bot 时停止订阅并丢弃该 Bot 的子标签
    pub(super) fn sync_child_owner(&mut self) {
        if !self.child_tabs.tabs.is_empty()
            && self.current_bot_id().as_deref() != Some(&self.child_tabs.owner)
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
        // 1. 【侧边栏】【切换数据源】取消上一个订阅，保留标签内已经渲染的对话
        let tabs = &mut self.child_tabs;
        if let Some(task) = tabs.subscription.take() {
            task.abort();
        }
        tabs.generation = tabs.generation.wrapping_add(1);
        tabs.active = index;
        self.selection = None;
        self.dragging = false;
        self.dragging_scrollbar = false;
        // 2. 【侧边栏】【订阅子会话】只同步前台 Worker，禁止向主后端发送加载命令
        if let Some(tab) = tabs.current()
            && let Some(worker_id) = &tab.worker_id
            && let Some(tx) = self.personal_live.daemon_tx.clone()
        {
            tabs.subscription = Some(child_sync::subscribe(
                tabs.owner.clone(),
                worker_id.clone(),
                tabs.generation,
                tx,
            ));
        }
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
            Source::Worker(id) => (Some(id), None),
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

    /// 【侧边栏】【打开 Worker】根据 slot_key 验证 Bot 归属并打开标签，返回是否消费该键
    pub(crate) fn try_handle_daemon_worker_click(&mut self, slot_key: &str) -> bool {
        let Some((bot_id, worker_id)) = parse_daemon_worker_slot_key(slot_key) else {
            return false;
        };
        if self.current_bot_id().as_deref() != Some(bot_id) {
            return true;
        }
        let worker = self
            .personal_live
            .cached_bot_workers
            .get(bot_id)
            .and_then(|list| {
                list.iter().find(|w| {
                    w.worker_id == worker_id && parent_matches_bot(&w.parent_session_id, bot_id)
                })
            })
            .cloned();
        if let Some(w) = worker {
            self.open_bot_worker(bot_id.to_owned(), &w);
        } else {
            self.toast(
                format!("未找到守护进程 Worker `{worker_id}` 的最新状态"),
                true,
            );
        }
        true
    }

    /// 【侧边栏】【打开托管子会话】为 bot_id 所属的 worker 创建独立标签
    fn open_bot_worker(&mut self, bot_id: String, worker: &WorkerSummary) {
        let title = if worker.name.trim().is_empty() {
            &worker.worker_id
        } else {
            &worker.name
        };
        self.open_child_tab(
            bot_id,
            Source::Worker(worker.worker_id.clone()),
            ChildKind::for_worker(worker),
            title.clone(),
            format!(
                "{} · {}",
                worker.status,
                crate::paths::collapse_home_dir(&worker.cwd)
            ),
            None,
        );
    }

    /// 【侧边栏】【定位子代理】用 entry 匹配当前 Bot 的托管快照或可读日志，返回是否打开了子标签
    pub(super) fn open_bot_subagent(&mut self, entry: u64) -> bool {
        let Some(bot) = self.current_bot_id() else {
            return false;
        };
        let Some(agent) = self.subagents.agents.iter().find(|a| a.entry_id == entry) else {
            return false;
        };
        let id = agent.id.as_deref();
        let title = agent.role_label().to_owned();
        // 1. 【侧边栏】【解析子代理】仅匹配有明确归属的 Worker，缺少标识时按唯一名称匹配
        if let Some(worker) = self
            .personal_live
            .cached_bot_workers
            .get(&bot)
            .and_then(|list| {
                let mut matches = list.iter().filter(|w| {
                    parent_matches_bot(&w.parent_session_id, &bot)
                        && id.map_or_else(
                            || w.name == title,
                            |id| w.worker_id == id || w.session_id.as_deref() == Some(id),
                        )
                });
                let first = matches.next()?;
                matches.next().is_none().then_some(first)
            })
            .cloned()
        {
            self.open_bot_worker(bot, &worker);
            return true;
        }
        // 2. 【侧边栏】【本地子代理】本进程 Worker 保留原会话切换能力，其他子代理尝试加载本地日志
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

    /// 【侧边栏】【读取历史子会话】按 sid 查找当前 Bot 已归档的内置子会话，返回是否已打开
    pub(super) fn open_bot_history_child(&mut self, sid: &str) -> bool {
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

    /// 【侧边栏】【应用快照】按 update 的请求编号、Worker 和父会话校验归属后更新前台标签
    pub(crate) fn apply_child_snapshot(&mut self, update: ChildSnapshot) {
        self.sync_child_owner();
        if update.generation != self.child_tabs.generation {
            return;
        }
        let owner = self.child_tabs.owner.clone();
        let Some(tab) = self.child_tabs.current_mut() else {
            return;
        };
        let Some(worker_id) = &tab.worker_id else {
            return;
        };
        match update.result {
            Ok(Some(w))
                if w.summary.worker_id == *worker_id
                    && parent_matches_bot(&w.summary.parent_session_id, &owner) =>
            {
                tab.kind = ChildKind::for_worker(&w.summary);
                tab.busy = w.busy;
                tab.controls.cwd = w.summary.cwd;
                tab.controls.model = w.summary.model;
                let options = if tab.kind == ChildKind::Interactive {
                    w.config_options
                } else {
                    Vec::new()
                };
                tab.controls.refresh(w.pending_permission, options);
                tab.status = w.summary.status;
                let mut next = w.transcript;
                Arc::make_mut(&mut next).restore_worker_folds(&tab.transcript);
                tab.transcript = next;
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                tab.kind = ChildKind::ReadOnly;
                tab.controls = Default::default();
                tab.status = "Worker 已移除".into();
                tab.busy = false;
            }
            Err(message) => tab.status = message,
        }
    }
}
