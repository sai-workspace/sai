//! 【Personal Agent】【TUI 全屏控制中心状态机】承载 `/bots`、`/inbox`（Needs You）
//! 与 `/schedule`（Up Next）三标签视图的数据快照、列表选中状态及内联新建/回复输入框。

use chrono::Utc;
use sai_core::kernel::personal::{
    BotConfig, BotPermissionMode, BotProfile, BotRuntimeScheduler, InboxResolutionKind,
    NeedsYouItem, UpNextItem, short_inbox_id,
};

/// Personal Agent 控制中心激活标签页。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonalTab {
    Bots,
    Inbox,
    Schedule,
}

impl PersonalTab {
    /// 切换到下一个标签页。
    pub const fn next(self) -> Self {
        match self {
            Self::Bots => Self::Inbox,
            Self::Inbox => Self::Schedule,
            Self::Schedule => Self::Bots,
        }
    }

    /// 切换到上一个标签页。
    pub const fn prev(self) -> Self {
        match self {
            Self::Bots => Self::Schedule,
            Self::Inbox => Self::Bots,
            Self::Schedule => Self::Inbox,
        }
    }
}

/// 面板内轻量单行文本输入模式（新建 Bot 或回复 Needs You 提问）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersonalPromptMode {
    None,
    CreateBotId { buffer: String },
    AnswerInbox { item_id: String, buffer: String },
}

/// `/bots`、`/inbox`、`/schedule` 共享的 Personal Agent 全屏交互状态。
pub struct PersonalHubState {
    pub scheduler: BotRuntimeScheduler,
    pub active_tab: PersonalTab,
    pub bots: Vec<BotProfile>,
    pub inbox_items: Vec<NeedsYouItem>,
    pub up_next: Vec<UpNextItem>,
    pub selected_bot: usize,
    pub selected_inbox: usize,
    pub selected_schedule: usize,
    pub(crate) hover: Option<super::hits::Action>,
    pub(crate) pressed: Option<super::hits::Action>,
    pub(crate) revision: u64,
    pub detail_scroll: usize,
    pub prompt: PersonalPromptMode,
    pub status_message: Option<(String, bool)>,
}

impl PersonalHubState {
    /// 使用默认本地仓储打开控制中心并刷新全量快照。
    ///
    /// 参数:
    /// - `initial_tab`: 首次进入的标签页
    ///
    /// 返回:
    /// - 初始化完成的 [`PersonalHubState`]
    pub fn open_default(initial_tab: PersonalTab) -> Self {
        Self::open_with_scheduler(BotRuntimeScheduler::default_scheduler(), initial_tab)
    }

    /// 使用指定调度协调器打开控制中心（供测试隔离路径复用）。
    pub fn open_with_scheduler(scheduler: BotRuntimeScheduler, initial_tab: PersonalTab) -> Self {
        let mut state = Self {
            scheduler,
            active_tab: initial_tab,
            bots: Vec::new(),
            inbox_items: Vec::new(),
            up_next: Vec::new(),
            selected_bot: 0,
            selected_inbox: 0,
            selected_schedule: 0,
            hover: None,
            pressed: None,
            revision: 0,
            detail_scroll: 0,
            prompt: PersonalPromptMode::None,
            status_message: None,
        };
        state.refresh();
        state
    }

    /// 重新加载 Bots、Needs You 与 Up Next 磁盘快照并修正选中索引边界。
    pub fn refresh(&mut self) {
        // 1. 【个人助手】【同步列表】记住对象标识，后台新增请求时禁止沿用旧坐标裁决
        let targets = self.action_targets();
        let bot = self
            .bots
            .get(self.selected_bot)
            .map(|b| b.config.id.clone());
        let item = self
            .inbox_items
            .get(self.selected_inbox)
            .map(|i| i.id.clone());
        let task = self
            .up_next
            .get(self.selected_schedule)
            .map(|t| (t.bot_id.clone(), t.automation_id.clone()));
        let now = Utc::now();
        match self.scheduler.bots.list_bots() {
            Ok(list) => self.bots = list,
            Err(err) => self.set_status(format!("读取 Bots 失败: {err}"), true),
        }
        match self.scheduler.inbox.list_pending(None, now) {
            Ok(list) => self.inbox_items = list,
            Err(err) => self.set_status(format!("读取 Needs You 失败: {err}"), true),
        }
        match self.scheduler.list_up_next(now) {
            Ok(list) => self.up_next = list,
            Err(err) => self.set_status(format!("计算 Up Next 失败: {err}"), true),
        }
        // 2. 重新定位选择，条目消失时回到邻近行
        if let Some(id) = bot
            && let Some(i) = self.bots.iter().position(|b| b.config.id == id)
        {
            self.selected_bot = i;
        }
        if let Some(id) = item {
            if let Some(i) = self.inbox_items.iter().position(|b| b.id == id) {
                self.selected_inbox = i;
            } else if self.active_tab == PersonalTab::Inbox {
                self.detail_scroll = 0;
            }
        }
        if let Some((bot, id)) = task
            && let Some(i) = self
                .up_next
                .iter()
                .position(|t| t.bot_id == bot && t.automation_id == id)
        {
            self.selected_schedule = i;
        }
        self.clamp_selection();
        if targets != self.action_targets() {
            self.revision = self.revision.wrapping_add(1);
            self.pressed = None;
            self.hover = None;
        }
    }

    /// 【个人助手】【点击保护】返回当前页有序的操作对象，忽略不改变操作含义的在线状态刷新
    fn action_targets(&self) -> Vec<String> {
        match self.active_tab {
            PersonalTab::Bots => self
                .bots
                .iter()
                .map(|b| {
                    format!(
                        "{}:{}:{:?}",
                        b.config.id, b.config.enabled, b.config.permission_mode
                    )
                })
                .collect(),
            PersonalTab::Inbox => self.inbox_items.iter().map(|i| i.id.clone()).collect(),
            PersonalTab::Schedule => self
                .up_next
                .iter()
                .map(|t| format!("{}:{}", t.bot_id, t.automation_id))
                .collect(),
        }
    }

    /// 修正各标签页的选中下标，避免删除或裁决后越界。
    pub fn clamp_selection(&mut self) {
        if self.bots.is_empty() {
            self.selected_bot = 0;
        } else {
            self.selected_bot = self.selected_bot.min(self.bots.len() - 1);
        }
        if self.inbox_items.is_empty() {
            self.selected_inbox = 0;
        } else {
            self.selected_inbox = self.selected_inbox.min(self.inbox_items.len() - 1);
        }
        if self.up_next.is_empty() {
            self.selected_schedule = 0;
        } else {
            self.selected_schedule = self.selected_schedule.min(self.up_next.len() - 1);
        }
    }

    /// 设置底部状态提示条内容。
    pub fn set_status(&mut self, msg: impl Into<String>, is_err: bool) {
        self.status_message = Some((msg.into(), is_err));
    }

    /// 切换当前选中的 Bot 的启用/停用状态并落盘。
    pub fn toggle_selected_bot_enabled(&mut self) {
        let Some(mut profile) = self.bots.get(self.selected_bot).cloned() else {
            return;
        };
        profile.config.enabled = !profile.config.enabled;
        match self.scheduler.bots.save_config(&mut profile.config) {
            Ok(()) => {
                let id = profile.config.id.clone();
                let label = if profile.config.enabled {
                    "启用"
                } else {
                    "停用"
                };
                self.refresh();
                self.set_status(format!("Bot `{id}` 已{label}"), false);
            }
            Err(err) => self.set_status(format!("保存 Bot 配置失败: {err}"), true),
        }
    }

    /// 循环切换当前选中 Bot 的默认权限模式（Ask -> AllowEdits -> FullAccess）。
    pub fn cycle_selected_bot_mode(&mut self) {
        let Some(mut profile) = self.bots.get(self.selected_bot).cloned() else {
            return;
        };
        profile.config.permission_mode = match profile.config.permission_mode {
            BotPermissionMode::ReadOnly => BotPermissionMode::Ask,
            BotPermissionMode::Ask => BotPermissionMode::AcceptEdits,
            BotPermissionMode::AcceptEdits => BotPermissionMode::FullAccess,
            BotPermissionMode::FullAccess => BotPermissionMode::ReadOnly,
        };
        let next_mode = mode_label(profile.config.permission_mode);
        match self.scheduler.bots.save_config(&mut profile.config) {
            Ok(()) => {
                let id = profile.config.id.clone();
                self.refresh();
                self.set_status(format!("{id} 已切换为{next_mode}"), false);
            }
            Err(err) => self.set_status(format!("切换权限模式失败: {err}"), true),
        }
    }

    /// 【个人助手】【新建】按 raw_id 创建档案，结果写入状态栏
    pub fn create_bot_by_id(&mut self, raw_id: &str) {
        let trimmed = raw_id.trim();
        if trimmed.is_empty() {
            self.set_status("Bot ID 不能为空", true);
            return;
        }
        match BotConfig::new_safe(trimmed, trimmed, "TUI 快捷创建")
            .and_then(|cfg| self.scheduler.bots.create_bot(cfg, "", ""))
        {
            Ok(profile) => {
                let id = profile.config.id.clone();
                self.refresh();
                if let Some(pos) = self.bots.iter().position(|b| b.config.id == id) {
                    self.selected_bot = pos;
                }
                self.set_status(format!("已创建 Bot `{id}`（默认 Ask 权限）"), false);
            }
            Err(err) => self.set_status(format!("创建 Bot 失败: {err}"), true),
        }
    }

    /// 对当前选中的 `Needs You` 条目写入决议。
    pub fn resolve_selected_inbox(&mut self, kind: InboxResolutionKind) {
        let Some(item) = self.inbox_items.get(self.selected_inbox).cloned() else {
            return;
        };
        let short = short_inbox_id(&item.id).to_owned();
        match self.scheduler.inbox.resolve(&item.id, kind, "tui") {
            Ok(updated) => {
                self.refresh();
                self.set_status(
                    format!(
                        "已处理 #{} ({:?}): {}",
                        short, updated.status, updated.title
                    ),
                    false,
                );
            }
            Err(err) => self.set_status(format!("处理收件箱条目失败: {err}"), true),
        }
    }
}

/// 【个人助手】【权限展示】根据 mode 返回与操作栏一致的中文名称
pub(super) fn mode_label(mode: BotPermissionMode) -> &'static str {
    match mode {
        BotPermissionMode::Ask => "每次询问",
        BotPermissionMode::AcceptEdits => "接受编辑",
        BotPermissionMode::FullAccess => "完全访问",
        BotPermissionMode::ReadOnly => "只读",
    }
}
