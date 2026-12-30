//! 【界面层】【核心状态与热区数据结构】定义渲染输入快照 `ViewState`、鼠标悬停目标 `HoverTarget` 与单帧点击热区 `FrameHits`。

use std::collections::HashMap;
use std::time::Instant;

use ratatui::layout::Rect;

use crate::acp::{PermissionRequest, SessionSummary};
use crate::app::{
    AcpConfigModalState, BtwModalState, ConnectModalState, ElicitationState, GoalModalState,
    GoalViewState, KnowledgeManagerState, ModelConfigModalState, PendingImage,
    PromptConfigModalState, PromptViewerState, QueuedMode, SidebarBotItem, SidebarSessionItem,
    SidebarWorkerItem, TreeViewerState, UsageCacheState, UsageModalState, WechatLoginOverlay,
    model_identity::ModelIdentity,
};
use crate::background::BackgroundTask;
use crate::completion::CompletionMenu;
use crate::input::InputEditor;
use crate::term_image::ImagePlacement;
use crate::transcript::{FileChangeSummary, FoldSection, Transcript};

use super::footer_hits::{FooterChip, FooterHits};
use super::home::HomeHits;
use super::input_box::ComposerImageHit;
use super::overlay::PickerState;
use super::overlay_hits::{
    KnowledgeManagerAction, OverlayFooterAction, OverlayHits, PromptViewerAction, TreeViewerAction,
};
use super::rows::{InlineAction, InlineButton, RowCopyMeta, ToolLabelStyle};
use super::selection::{self, OffscreenRows, ScreenSnapshot, Selection, Viewport};
use super::sidebar::SidebarHits;
use super::sidebar_changes::SidebarChangesState;
use super::sticky_fold::StickyFoldHit;
use super::sticky_prompt::StickyPromptHit;

/// 正文单行命中热区元信息（屏幕行、条目 ID、是否可折叠、行内链接列表）。
pub type BodyRowHit = (u16, u64, bool, Vec<(u16, u16, String)>);

/// 紧凑可交互组件的鼠标悬停目标（不含正文大块与折叠区，避免大面积闪烁）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum HoverTarget {
    #[default]
    None,
    SidebarBackground(u64),
    SidebarSubagent(u64),
    SidebarTodo,
    PreviewRow(u16),
    InlineButton {
        row: u16,
        col_start: u16,
        col_end: u16,
        entry_id: u64,
        action: InlineAction,
    },
    SidebarBot(String),
    SidebarSession(String),
    SidebarChangesHeader,
    SidebarChangeFile(usize),
    SidebarChangesMore,
    SidebarGoal,
    SidebarContext,
    /// 鼠标悬停在右侧边栏左侧分隔线上，按下拖动可调整左右宽度比例
    SidebarDivider,
    TodoBarToggle,
    StickyUserPrompt(u64),
    StickyFold,
    TopMore,
    SidebarToggle,
    Overview {
        row: u16,
        first: usize,
    },
    Scrollbar,
    HomeAction(usize, super::home::HomeAction),
    HomeSession(String),
    OverlayAction(OverlayFooterAction),
    PromptAction(PromptViewerAction),
    KnowledgeAction(KnowledgeManagerAction),
    TreeAction(TreeViewerAction),
    BottomButton,
    ShellToggle,
    FooterChip(FooterChip),
    UsageCell,
    BodyLink {
        row: u16,
        col_start: u16,
        col_end: u16,
    },
}

/// 单帧渲染产出的全部鼠标命中热区、硬件光标定位与屏幕纯文本快照。
#[derive(Default, Debug, Clone)]
pub struct FrameHits {
    pub overview: super::message_overview::Hits,
    /// 当前视口内的可切换内容，包括标题已滚出屏幕的长块
    pub previews: Vec<super::rows::preview::Target>,
    /// 主对话栏区域（不含右侧边栏及其分隔竖线）
    pub main_area: Rect,
    pub(crate) personal_hub: crate::personal::hits::PersonalHubHits,
    pub(crate) child_tab_hits: Vec<(Rect, super::child_tabs::TabAction)>,
    pub body: Rect,
    /// 正文区纯文字区域（不含右侧滚动条列）
    pub body_text: Rect,
    pub(crate) body_scroll: usize,
    pub(crate) offscreen: OffscreenRows,
    /// 正文右侧滚动条点击/拖动热区
    pub scrollbar: Rect,
    /// 正文右侧滚动条装饰列（用于划词复制兜底排除 `┃`/`│`）
    pub scrollbar_col: Option<u16>,
    /// 本帧同步提交后需物理擦拭的正文右侧空白槽（消除字体宽窄差异导致的孤立残影）
    pub right_gutter_scrub: Option<Rect>,
    /// 右侧边栏左侧分隔竖线列（用于划词复制兜底排除 `│`）
    pub sidebar_divider_col: Option<u16>,
    /// 「↓ 回到底部」按钮点击热区
    pub bottom_button: Rect,
    /// 【本地终端】【模式入口】当前帧可见的 Shell 或对话切换文字
    pub shell_toggle: Rect,
    /// 底部停靠任务条点击展开/收起热区
    pub todo_bar_toggle: Rect,
    /// 主视图顶部黏性上条用户消息点击跳转热区
    pub sticky_prompt: StickyPromptHit,
    /// 主视图顶部超长展开块吸顶折叠标题条热区与锚点
    pub sticky_fold: StickyFoldHit,
    /// 启动首页交互热区（模型/快捷操作/最近会话）
    pub home: HomeHits,
    /// 活跃浮层、权限/提问抽屉与补全菜单的鼠标命中热区
    pub overlay: OverlayHits,
    /// 底部状态栏左侧芯片与右侧上下文/用量点击热区
    pub footer: FooterHits,
    /// 当前输入框外框区域（用于布局测量与交互定位）
    pub input_area: Rect,
    /// 当前输入框纯文字区（不含圆角边框、`❯` 提示符与迷你滚动条）
    pub input_text_area: Rect,
    /// 【输入框】【滚动条】仅记录实际显示的草稿或终端轨道，不包含图片预览行
    pub(crate) input_scrollbar: Option<super::scrollbar::Scrollbar>,
    /// 当前输入框文字区净列宽（供多行上下键光标移动与折行严格对齐）
    pub input_text_width: u16,
    /// 本帧期望恢复的终端硬件光标位置（供同步帧图片叠绘后精准归位）
    pub cursor_pos: Option<(u16, u16)>,
    /// 本帧需通过原生终端图形协议叠绘的图片放置列表（Kitty / iTerm2 / Sixel）
    pub image_placements: Vec<ImagePlacement>,
    /// 输入框顶部缩略图点击命中热区（左键看原图 / 右键移除）
    pub composer_images: Vec<ComposerImageHit>,
    pub sidebar: SidebarHits,
    pub body_rows: Vec<BodyRowHit>,
    /// 【上下文压缩】【完成显示】本帧可见的最终摘要末行所属条目，成功输出后消费
    pub(crate) rendered_compactions: Vec<u64>,
    pub fold_rows: HashMap<u16, (u64, FoldSection)>,
    pub read_group_rows: HashMap<u16, u64>,
    pub turn_fold_rows: HashMap<u16, u64>,
    pub inline_buttons: HashMap<u16, (u64, Vec<InlineButton>)>,
    pub total_body_rows: usize,
    pub visible_body_rows: usize,
    pub entry_starts: HashMap<u64, usize>,
    /// 正文各屏幕行的复制元信息（跳过代码块语言头/左侧装饰列，自动拼接软折行）
    pub row_copy_meta: HashMap<u16, RowCopyMeta>,
    /// 本帧扁平屏幕纯文本快照（整屏仅 3 次连续分配），用于所见即所得划词复制
    pub screen_snapshot: ScreenSnapshot,
}

impl FrameHits {
    /// 【划词复制】【正文视口】无参数，返回实际绘制的正文范围和起始行。
    pub(crate) fn body_view(&self) -> Viewport {
        Viewport {
            area: self.body_text,
            first: self.body_scroll + usize::from(self.body_text.y.saturating_sub(self.body.y)),
        }
    }

    /// 【划词复制】【复制入口】接收屏幕或跨屏选区 sel，返回去除装饰并还原软折行的文本。
    pub(crate) fn extract_selection(&self, sel: impl Into<Selection>) -> String {
        selection::extract_selection(self, sel.into())
    }
}

/// 传递给 `ui::draw` 的单帧只读视图快照。
pub struct ViewState<'a> {
    pub(crate) child_tabs: &'a crate::app::child_tabs::ChildTabs,
    pub transcript: &'a Transcript,
    pub editor: &'a InputEditor,
    pub prediction: Option<&'a str>,
    pub(crate) shell: Option<&'a crate::app::shell::Shell>,
    pub cwd: &'a str,
    pub git_branch: Option<&'a str>,
    pub agent_banner: &'a str,
    pub model_label: &'a str,
    pub provider_id: Option<&'a str>,
    pub model_identity: Option<&'a ModelIdentity>,
    pub effort_label: &'a str,
    pub mode_label: &'a str,
    pub code_mode_badge: Option<&'a str>,
    pub tier: Option<&'a str>,
    pub busy: bool,
    pub connection_label: Option<&'static str>,
    pub scroll: usize,
    pub scroll_target_entry: Option<u64>,
    pub sidebar_scroll: usize,
    pub sidebar_changes: SidebarChangesState,
    pub sidebar_changes_items: &'a [FileChangeSummary],
    pub auto_follow: bool,
    pub show_sidebar: bool,
    /// 用户拖拽调整后的右侧边栏宽度占比（`None` 使用内置自适应宽度）
    pub sidebar_ratio: Option<f32>,
    /// 当前是否正在拖动右侧边栏分隔线
    pub sidebar_resizing: bool,
    pub show_message_overview: bool,
    pub display_width: sai_core::prefs::DisplayWidth,
    pub todo_bar_expanded: bool,
    pub dragging_scrollbar: bool,
    pub tool_labels: ToolLabelStyle,
    pub started_at: Instant,
    pub toast: Option<(&'a str, bool)>,
    pub show_background_shortcut: bool,
    pub background_tasks: &'a [BackgroundTask],
    pub subagents: &'a [crate::subagent::Agent],
    pub recent_sessions: &'a [SessionSummary],
    pub sidebar_bots: &'a [SidebarBotItem],
    pub sidebar_workers: &'a [SidebarWorkerItem],
    pub sidebar_sessions: &'a [SidebarSessionItem],
    pub active_worker_header: Option<&'a (String, String, String, bool)>,
    pub parallel_count: usize,
    pub completion_menu: Option<&'a CompletionMenu>,
    pub completion_selected: usize,
    pub completion_enter_hint: &'static str,
    pub pending_images: &'a [&'a PendingImage],
    pub queued_mode: QueuedMode,
    pub queued_count: usize,
    pub queued_head_preview: Option<&'a str>,
    pub selection: Option<Selection>,
    pub hover: &'a HoverTarget,
    /// 当前宿主终端窗口/窗格是否持有输入焦点
    pub terminal_focused: bool,
    pub picker: Option<&'a PickerState>,
    pub model_config_modal: Option<&'a ModelConfigModalState>,
    pub acp_config_modal: Option<&'a AcpConfigModalState>,
    pub prompt_config_modal: Option<&'a PromptConfigModalState>,
    pub usage_modal: Option<(&'a UsageModalState, &'a UsageCacheState)>,
    pub btw_modal: Option<&'a BtwModalState>,
    pub persistent: bool,
    pub current_goal: Option<&'a GoalViewState>,
    pub goal_modal: Option<&'a GoalModalState>,
    pub permission: Option<(&'a PermissionRequest, usize)>,
    pub permission_detail_scroll: usize,
    pub elicitation: Option<&'a ElicitationState>,
    pub wechat_login: Option<&'a WechatLoginOverlay>,
    pub connect_modal: Option<&'a ConnectModalState>,
    pub prompt_viewer: Option<&'a PromptViewerState>,
    pub knowledge_manager: Option<&'a KnowledgeManagerState>,
    pub tree_viewer: Option<&'a TreeViewerState>,
    pub personal_hub: Option<&'a crate::personal::PersonalHubState>,
    pub active_bot_label: Option<&'a str>,
    pub personal_inbox_pending: usize,
}
