//! 【TUI】【上下文检查】按当前会话收集可见消息，按需向内置内核请求真实的前缀快照。

mod input;
pub(crate) mod report;
#[cfg(test)]
mod tests;

use super::App;
use crate::acp::{AcpCommand, SystemPromptSnapshot};
use crate::i18n::{UiLang, t};
use crate::ui::HoverTarget;
use ratatui::layout::Rect;
use report::{Category, Report};
use std::time::{Duration, Instant};

const PROMPT_TIMEOUT: Duration = Duration::from_secs(10);

/// 【TUI】【快照请求】合并同一会话的连续操作，超时重试后仍需消费迟到的回包。
pub(super) struct Pending {
    sent: Instant,
    outstanding: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Categories,
    Entries,
    Detail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Category(usize),
    Entry(usize),
    Back,
    Close,
    Refresh,
    Status,
    Search,
    Raw,
    Copy,
    Next,
    Prev,
    /// 悬停上下文变化曲线上的第 `idx` 个请求点
    TrendPoint(usize),
}

#[derive(Default)]
pub(crate) struct Layout {
    pub targets: Vec<(Rect, Action)>,
    pub categories: Rect,
    pub content: Rect,
    /// 当前内容页滚动条轨道区域，无滚动内容时为零尺寸
    pub content_bar: Rect,
    pub page: usize,
    pub wide: bool,
}

#[derive(PartialEq, Eq)]
pub(crate) struct Owner {
    epoch: u64,
    backend: u64,
    slot: Option<String>,
    session: Option<String>,
    pub child: Option<usize>,
}

pub(crate) struct Inspector {
    pub owner: Owner,
    pub lang: UiLang,
    pub report: Report,
    pub page: Page,
    pub category: usize,
    pub matches: Vec<usize>,
    pub selected: usize,
    pub offset: usize,
    pub query: String,
    pub searching: bool,
    pub raw: bool,
    pub detail: crate::ui::context_inspector::detail::Preview,
    pub layout: Layout,
    pub hover: Option<Action>,
    pub pressed: Option<Action>,
    /// 是否正在拖拽内容滚动条滑块
    pub dragging_bar: bool,
    loading: Option<Instant>,
    pub source: &'static str,
    pub notice: Option<&'static str>,
}

impl Inspector {
    /// 【TUI】【分类标题】根据槽位 index 返回本地化的分类名称，第零项显示全部内容。
    pub fn category_label(&self, index: usize) -> &'static str {
        if index == 0 {
            t(self.lang, "全部", "All")
        } else {
            Category::ALL[index - 1].label(self.lang)
        }
    }

    /// 【TUI】【筛选】重新匹配当前分类和搜索词，清除上次滚动位置，无参数和返回值。
    pub fn filter(&mut self) {
        let scoped = (0..self.report.items.len()).filter(|&index| {
            self.category == 0 || self.category == self.report.items[index].category as usize + 1
        });
        self.matches = crate::fuzzy::ranked(&self.query, scoped, |&index| {
            let item = &self.report.items[index];
            [&item.title, &item.text]
        });
        self.selected = 0;
        self.offset = 0;
        self.detail = Default::default();
        self.layout.targets.clear();
        self.hover = None;
        self.pressed = None;
    }

    /// 【TUI】【详情定位】无参数，返回当前明细在完整报告中的索引，空结果返回空。
    pub fn current(&self) -> Option<usize> {
        self.matches.get(self.selected).copied()
    }

    /// 【TUI】【提示词回包】接收 snap，合并后重新定位所选条目，避免异步返回使阅读位置跳动。
    fn merge(&mut self, snap: SystemPromptSnapshot) {
        let selected = self.current().map(|idx| {
            let item = &self.report.items[idx];
            (
                item.category,
                item.title.clone(),
                self.report.items[..idx]
                    .iter()
                    .filter(|i| i.category == item.category && i.title == item.title)
                    .count(),
            )
        });
        self.source = if snap.frozen {
            t(self.lang, "内核快照", "Kernel snapshot")
        } else {
            t(self.lang, "首轮预览", "Prompt preview")
        };
        let detail = std::mem::take(&mut self.detail);
        self.report.include_prompt(snap, self.lang);
        self.filter();
        if let Some((category, title, n)) = selected
            && let Some((at, _)) = self
                .matches
                .iter()
                .enumerate()
                .filter(|(_, idx)| {
                    let i = &self.report.items[**idx];
                    i.category == category && i.title == title
                })
                .nth(n)
        {
            self.selected = at;
            self.detail = detail;
        } else if self.page == Page::Detail {
            self.page = Page::Entries;
        }
    }
}

impl App {
    /// 【TUI】【上下文归属】无参数，返回当前后端、标签和会话共同确定的快照归属。
    fn context_owner(&self) -> Owner {
        let child = self.child_tabs.current();
        Owner {
            epoch: self.primary_host.epoch,
            backend: self.active_backend_id,
            slot: self.active_slot_key(),
            session: child
                .map_or(&self.transcript, |c| c.transcript.as_ref())
                .session_id
                .clone(),
            child: self.child_tabs.active,
        }
    }

    /// 【TUI】【显示上下文】收集当前标签的可见内容并异步请求前缀，不修改模型配置或历史，无参数和返回值。
    pub(super) fn open_context_inspector(&mut self) {
        let owner = self.context_owner();
        let lang = self.tool_labels;
        let child = self.child_tabs.current();
        let tr = child.map_or(&self.transcript, |c| c.transcript.as_ref());
        let model = child.map_or_else(|| self.model_label(), |c| c.controls.model.clone());
        let mut capacity = tr.context_window;
        if capacity == 0
            && child.is_none()
            && let Some((_, limit, max)) = self.current_context_option_info()
        {
            capacity = crate::kernel::context_budget::effective_context_tokens(limit, max);
        }
        let report = Report::collect(tr, model, capacity, lang);
        let mut source = t(lang, "仅可见记录", "Visible history only");
        let mut loading = None;
        self.context_requests
            .retain(|(epoch, _, _), _| *epoch == owner.epoch);
        // 1. 仅前台内置会话可查询提示词，子标签和外部协议不得误用父会话快照
        if child.is_none()
            && self.active_backend_is_builtin()
            && let Some(sid) = owner.session.clone()
            && self
                .active_client()
                .is_some_and(|client| !client.is_channel())
        {
            let key = (owner.epoch, owner.backend, sid.clone());
            let request = self.context_requests.entry(key).or_insert_with(|| Pending {
                sent: Instant::now(),
                outstanding: 0,
            });
            let send = request.outstanding == 0 || request.sent.elapsed() >= PROMPT_TIMEOUT;
            if send {
                request.outstanding += 1;
                request.sent = Instant::now();
            }
            loading = Some(request.sent);
            if send && let Some(client) = self.active_client() {
                client.send(AcpCommand::InspectSystemPrompt { session_id: sid });
            }
            source = t(lang, "正在读取内核快照", "Loading prompt");
        }
        // 2. 独立全屏页面不接管主时间线滚动、草稿与选择
        let mut view = Inspector {
            owner,
            lang,
            report,
            source,
            loading,
            page: Page::Categories,
            category: 0,
            matches: Vec::new(),
            selected: 0,
            offset: 0,
            query: String::new(),
            searching: false,
            raw: false,
            detail: Default::default(),
            layout: Default::default(),
            hover: None,
            pressed: None,
            dragging_bar: false,
            notice: None,
        };
        view.filter();
        self.hover = HoverTarget::None;
        self.dragging = false;
        self.dragging_scrollbar = false;
        self.context_inspector = Some(view);
    }

    /// 【TUI】【快照分派】接收后端编号和快照，只将匹配结果交给当前页面，关闭后的回包不自动打开阅读器。
    pub(super) fn route_prompt_snapshot(&mut self, backend: u64, snapshot: SystemPromptSnapshot) {
        let owner = self.context_owner();
        let key = (owner.epoch, backend, snapshot.session_id.clone());
        let requested = if let Some(request) = self.context_requests.get_mut(&key) {
            request.outstanding -= 1;
            if request.outstanding == 0 {
                self.context_requests.remove(&key);
            }
            true
        } else {
            false
        };
        if backend != owner.backend
            || owner.child.is_some()
            || owner.session.as_deref() != Some(&snapshot.session_id)
        {
            return;
        }
        if requested {
            if let Some(view) = self
                .context_inspector
                .as_mut()
                .filter(|view| view.owner == owner && view.loading.is_some())
            {
                view.loading = None;
                view.merge(snapshot);
            }
        } else if self.context_inspector.is_none() {
            self.open_system_prompt_viewer(snapshot);
        }
    }

    /// 【TUI】【安全返回】无参数，换会话或出现待确认请求时结束浏览，返回当前是否仍在浏览。
    pub(super) fn inspecting_context(&mut self) -> bool {
        if self.context_inspector.is_none() {
            return false;
        }
        let owner = self.context_owner();
        if self
            .context_inspector
            .as_ref()
            .is_some_and(|view| view.owner != owner)
            || self.picker.is_some()
            || self.permission.is_some()
            || self.elicitation.is_some()
            || self.child_waiting()
        {
            self.context_inspector = None;
            return false;
        }
        if let Some(view) = self.context_inspector.as_mut()
            && view
                .loading
                .is_some_and(|sent| sent.elapsed() >= PROMPT_TIMEOUT)
        {
            view.source = t(view.lang, "快照超时 · r 重试", "Timeout · r retry");
        }
        true
    }
}
