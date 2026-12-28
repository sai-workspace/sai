//! 浮层选择器、权限审批抽屉、代理提问表单与输入补全菜单的鼠标命中热区及边框动作按钮构造。

use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::app::FormSlot;
use crate::app::acp_config_modal::AcpConfigFocus;
use crate::app::knowledge_manager::{KnowledgeTab, MemoryScopeFilter, SkillFilter};
use crate::app::prompt_config_modal::PromptConfigAction;
use crate::app::prompt_viewer::PromptViewerTab;
use crate::app::tree_viewer::TreeFilterMode;
use crate::kernel::tools::skill_policy::SkillExposure;
use crate::theme;

use super::HoverTarget;
use super::overlay::ResumeScope;

/// 弹窗/抽屉底栏或顶栏提示条中的可交互动作按钮标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayFooterAction {
    /// 确认/提交当前高亮项（等效 `Enter`）
    Confirm,
    /// 关闭弹窗 / 拒绝权限 / 取消提问 / 收起补全（等效 `Esc`）
    Close,
    /// `/resume` 切换当前目录与全部会话范围（等效 `Tab`）
    ToggleResumeScope,
    /// 编辑供应商或单模型的请求配置（F4）
    EditRequest,
    /// 切换请求头的遮罩
    RevealHeaders,
    /// 会话选择器中删除当前选中的历史会话（等效 `Delete` / `Ctrl+D`）
    DeleteSession,
    /// URL 模式代理提问直接打开链接（等效 `O`）
    OpenUrl,
    /// 补全菜单接受当前高亮项（等效 `Enter`）
    AcceptCompletion,
    /// 刷新当前弹窗数据（等效 `R`）
    Refresh,
    /// 复制当前弹窗整理后的纯文本摘要（等效 `C`）
    Copy,
    /// 在账号额度和本地统计之间切换
    UsageSwitch,
}

/// 模态选择器（模型/思考等级/模式/状态/恢复会话/主题/队列/帮助）鼠标热区。
#[derive(Default, Debug, Clone)]
pub struct PickerHits {
    /// 弹窗外框整体区域（点击外框之外空白处关闭浮层）
    pub popup: Rect,
    /// 可点击的列表项热区：`(行或卡片区域, filtered() 列表索引)`
    pub items: Vec<(Rect, usize)>,
    /// `/resume` 顶部范围标签页热区：`(标签区域, 目标目录范围)`
    pub resume_tabs: Vec<(Rect, ResumeScope)>,
    /// 底部边框提示动作按钮热区（如 `Enter 确认`、`Esc/点外部 关闭`）
    pub footer_actions: Vec<(Rect, OverlayFooterAction)>,
}

/// 权限审批抽屉鼠标热区。
#[derive(Default, Debug, Clone)]
pub struct PermissionHits {
    /// 审批抽屉外框区域
    pub area: Rect,
    /// 命令/参数明细预览区热区（用于滚轮定位滚动长命令）
    pub detail_area: Rect,
    /// 命令/参数明细最大可垂直滚动行数（大于 0 时支持滚轮与 `PgUp`/`PgDn` 滚动）
    pub detail_max_scroll: usize,
    /// 可点击选项行热区：`(选项行区域, options 索引)`
    pub options: Vec<(Rect, usize)>,
    /// 底部边框提示动作按钮热区（如 `Enter 确认`、`Esc 拒绝`）
    pub footer_actions: Vec<(Rect, OverlayFooterAction)>,
}

/// `elicitation/create` 交互式提问抽屉鼠标热区。
#[derive(Default, Debug, Clone)]
pub struct ElicitationHits {
    /// 提问抽屉外框区域
    pub area: Rect,
    /// 多题页签热区：`(页签区域, field 索引)`
    pub tabs: Vec<(Rect, usize)>,
    /// 【代理提问】【核对】核对入口与可返回修改的答案行
    pub review_tab: Option<Rect>,
    pub review_rows: Vec<(Rect, usize)>,
    /// 选项与自定义输入行热区：`(行区域, cursor_opt 索引, 是否为自定义输入行)`
    pub options: Vec<(Rect, usize, bool)>,
    /// URL 确认模式下的可点击链接区域
    pub url_row: Option<Rect>,
    /// 底部边框提示动作按钮热区（如 `Enter 提交`、`O 打开链接`、`Esc 取消`）
    pub footer_actions: Vec<(Rect, OverlayFooterAction)>,
    /// 当前提问内容区实际渲染的垂直滚动偏移量
    pub scroll_offset: usize,
    /// 当前提问内容区最大可滚动行数（大于 0 表示内容超出可视高度，支持滚轮/PageUp/PageDown 滚动）
    pub max_scroll: usize,
}

/// 输入框上方悬浮补全菜单（`/` 命令、`#` Skills、`@` 文件）鼠标热区。
#[derive(Default, Debug, Clone)]
pub struct CompletionHits {
    /// 补全菜单外框区域
    pub area: Rect,
    /// 补全候选项行热区：`(行区域, menu.items 索引)`
    pub items: Vec<(Rect, usize)>,
    /// 顶部边框提示动作按钮热区（如 `Enter 执行`、`Esc 关闭`）
    pub footer_actions: Vec<(Rect, OverlayFooterAction)>,
}

/// 模型/上下文配置弹窗鼠标热区（支持单栏 `/context` 与双栏「思考等级 + 上下文窗口」）。
#[derive(Default, Debug, Clone)]
pub struct ModelConfigHits {
    /// 弹窗外框整体区域（点击外部关闭）
    pub popup: Rect,
    /// 思考等级列区域（用于滚轮定位）
    pub thinking_col: Rect,
    /// 上下文窗口列区域（用于滚轮定位）
    pub context_col: Rect,
    /// 思考等级可点击项热区：`(行区域, thinking_choices 下标)`
    pub thinking_items: Vec<(Rect, usize)>,
    /// 上下文窗口可点击项热区：`(行区域, 上下文选项 0..6 下标)`
    pub context_items: Vec<(Rect, usize)>,
    /// 底部边框动作按钮热区（`Enter 确认` / `Esc 跳过`）
    pub footer_actions: Vec<(Rect, OverlayFooterAction)>,
}

/// `/goal` 模态弹窗鼠标热区。
#[derive(Default, Debug, Clone)]
pub struct GoalModalHits {
    /// 弹窗外框整体区域（点击外部关闭）
    pub popup: Rect,
    /// 可点击动作行或输入字段热区：`(区域, 索引)`
    pub items: Vec<(Rect, usize)>,
    /// 底部边框动作按钮热区（`Enter 确认` / `Esc 关闭`）
    pub footer_actions: Vec<(Rect, OverlayFooterAction)>,
}

/// `/acp config` 共享 ACP 入口与启动命令配置弹窗鼠标热区。
#[derive(Default, Debug, Clone)]
pub struct AcpConfigHits {
    /// 弹窗外框整体区域（点击外部关闭）
    pub popup: Rect,
    /// 左侧后端列表项热区：`(行区域, items 下标)`
    pub backend_items: Vec<(Rect, usize)>,
    /// 右侧各文本输入框热区：`(输入框区域, 焦点目标)`
    pub field_boxes: Vec<(Rect, AcpConfigFocus)>,
    /// 「设为默认」快捷按钮热区
    pub set_default_btn: Rect,
    /// 「恢复默认 / 删除」快捷按钮热区
    pub reset_btn: Rect,
    /// 底部边框动作按钮热区（保存 / 关闭）
    pub footer_actions: Vec<(Rect, OverlayFooterAction)>,
}

/// `/prompt-config` 内置提示词配置弹窗鼠标热区。
#[derive(Default, Debug, Clone)]
pub struct PromptConfigHits {
    /// 弹窗外框整体区域（点击外部关闭）
    pub popup: Rect,
    /// 外部指令文件路径单行输入框热区
    pub instruction_box: Rect,
    /// 开头内置系统提示词多行编辑框热区
    pub base_prompt_box: Rect,
    /// 多行编辑区可用文本列宽
    pub base_text_width: u16,
    /// 多行编辑区最大垂直滚动行数
    pub base_max_scroll: usize,
    /// 弹窗内快捷动作胶囊热区（`[AGENTS.md]` / `[CLAUDE.md]` / `[清空]` / `[$EDITOR]` / `[恢复默认]`）
    pub actions: Vec<(Rect, PromptConfigAction)>,
    /// 底部边框动作按钮热区（保存 / 关闭）
    pub footer_actions: Vec<(Rect, OverlayFooterAction)>,
}

/// `/system-prompt` 全屏离屏阅读器顶栏与底栏可交互动作按钮标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptViewerAction {
    /// 切换顶部内容页签
    SelectTab(PromptViewerTab),
    /// 展开或折叠工具 JSON Schema
    ToggleSchemas,
    /// 开关自动软折行
    ToggleWrap,
    /// 从内置内核原地刷新快照
    Refresh,
    /// 复制当前页签完整正文到剪贴板
    Copy,
    /// 关闭全屏离屏阅读器返回主界面
    Close,
}

/// `/system-prompt` 全屏离屏阅读器单帧鼠标热区与滚动布局元数据。
#[derive(Default, Debug, Clone)]
pub struct PromptViewerHits {
    /// 顶栏页签与操作按钮热区列表
    pub actions: Vec<(Rect, PromptViewerAction)>,
    /// 右侧竖向滚动条可点击与拖拽热区（宽度 2 列便于精准命中）
    pub scrollbar: Rect,
    /// 本帧正文区实际可见行数（供 `PgUp`/`PgDn` 精准翻页）
    pub visible_rows: usize,
    /// 本帧正文区最大合法垂直滚动偏移
    pub max_scroll: usize,
    /// 本帧正文纯文本列宽（供缓存键与搜索折行对齐）
    pub text_width: u16,
}

/// `/skills` 与 `/memory` 全屏离屏管理视图的可交互动作按钮标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnowledgeManagerAction {
    /// 切换顶部 Skills / Memory 标签页
    SelectTab(KnowledgeTab),
    /// 切换 Skills 分类筛选器
    SetSkillFilter(SkillFilter),
    /// 设置当前选中技能的暴露档位
    SetSkillExposure(SkillExposure),
    /// 重置当前选中技能为默认暴露档位
    ResetSkillExposure,
    /// 循环切换内置/外部默认暴露档位
    CycleSourceDefault { builtin: bool },
    /// 在 Memory 标签页切换双作用域筛选器（全部 / 项目 / 全局）
    SetMemoryScopeFilter(MemoryScopeFilter),
    /// 翻转压缩后自动记忆提炼开关并持久化至 `models.json`
    ToggleMemoryAutoDistill,
    /// 在 Memory 内联编辑表单中切换目标作用域（项目 / 全局）
    ToggleMemoryEditorScope,
    /// 在 Memory 标签页打开新建表单
    NewMemory,
    /// 编辑当前选中记忆
    EditMemory,
    /// 保存内联记忆表单
    SaveMemory,
    /// 取消内联记忆表单
    CancelEditor,
    /// 请求删除当前选中记忆（呼出内联确认条）
    RequestDeleteMemory,
    /// 确认删除待删记忆
    ConfirmDeleteMemory,
    /// 取消删除记忆
    CancelDeleteMemory,
    /// 点击聚焦内联记忆表单的名称栏或正文栏
    FocusEditorField { body: bool },
    /// Jev 标签页：翻转布尔开关或打开文本字段编辑器
    JevToggleOrEdit,
    /// Jev 标签页：数值步进微调
    JevStep { delta: i32 },
    /// Jev 标签页：将当前选中项恢复为默认值
    JevResetField,
    /// Jev 字段编辑器保存
    JevSaveEdit,
    /// Jev 字段编辑器取消
    JevCancelEdit,
    /// CodeMode 标签页：循环模式、切换开关或打开编辑框
    CodeModeToggleOrEdit,
    /// CodeMode 标签页：步进切换模式或微调毫秒值
    CodeModeStep { delta: i32 },
    /// CodeMode 标签页：将当前选中项恢复为默认值
    CodeModeResetField,
    /// CodeMode 字段编辑器保存
    CodeModeSaveEdit,
    /// CodeMode 字段编辑器取消
    CodeModeCancelEdit,
    /// Web 标签页：循环供应商/枚举、切换布尔开关或打开文本编辑框
    WebToggleOrEdit,
    /// Web 标签页：步进切换供应商/枚举或微调数值
    WebStep { delta: i32 },
    /// Web 标签页：将当前选中项恢复为默认值
    WebResetField,
    /// Web 字段编辑器保存
    WebSaveEdit,
    /// Web 字段编辑器取消
    WebCancelEdit,
    /// 复制当前选中项路径
    CopyPath,
    /// 刷新磁盘技能与记忆清单
    Refresh,
    /// 关闭全屏离屏管理视图返回主界面
    Close,
}

/// `/skills` 与 `/memory` 全屏离屏管理视图的单帧鼠标热区与滚动布局元数据。
#[derive(Default, Debug, Clone)]
pub struct KnowledgeManagerHits {
    /// 顶栏标签、筛选芯片、暴露档与操作按钮热区
    pub actions: Vec<(Rect, KnowledgeManagerAction)>,
    /// 左侧列表区域（用于滚轮分栏滚动）
    pub list_area: Rect,
    /// 左侧列表右侧竖向滚动条可点击与拖拽热区
    pub list_scrollbar: Rect,
    /// 左侧可点击列表项热区：`(行矩形, 可见列表下标)`
    pub list_items: Vec<(Rect, usize)>,
    /// 左侧列表可视行数与最大滚动偏移
    pub list_visible_rows: usize,
    pub list_max_scroll: usize,
    /// 右侧预览正文区域与竖向滚动条热区
    pub preview_area: Rect,
    pub preview_scrollbar: Rect,
    pub preview_visible_rows: usize,
    pub preview_max_scroll: usize,
    pub preview_text_width: u16,
}

/// `/tree` 全屏离屏交互分支树视图可点击动作按钮标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeViewerAction {
    /// 关闭分支树视图
    Close,
    /// 切换节点过滤模式（对话主干 / 仅用户 / 全部节点）
    SelectFilter(TreeFilterMode),
    /// 切换关键词搜索输入
    ToggleSearch,
    /// 重新拉取最新分支树快照
    Refresh,
    /// 将光标定位至当前激活叶节点
    FocusActive,
    /// 切换激活分支至当前高亮选中的节点
    JumpBranch,
    /// 从当前高亮选中的节点分叉出独立新会话
    ForkBranch,
    /// 展开或折叠当前选中的工具过程分组
    ToggleSelectedToolGroup,
    /// 一键展开或折叠全部工具过程分组
    ToggleAllTools,
}

/// `/tree` 全屏离屏交互分支树视图鼠标热区与双栏滚动元数据。
#[derive(Default, Debug, Clone)]
pub struct TreeViewerHits {
    /// 顶栏、过滤栏与详情动作条按钮热区
    pub actions: Vec<(Rect, TreeViewerAction)>,
    /// 左侧树状列表区域与竖向滚动条热区
    pub list_area: Rect,
    pub list_scrollbar: Rect,
    pub list_visible_rows: usize,
    pub list_max_scroll: usize,
    /// 左侧可点击树节点行热区：`(行矩形, visible_rows 下标)`
    pub items: Vec<(Rect, usize)>,
    /// 右侧节点详情预览区与竖向滚动条热区
    pub preview_area: Rect,
    pub preview_scrollbar: Rect,
    pub preview_visible_rows: usize,
    pub preview_max_scroll: usize,
}

/// `/usage` AGY 账号额度弹窗鼠标热区与滚动元数据。
#[derive(Default, Debug, Clone)]
pub struct UsageModalHits {
    /// 弹窗外框整体区域（点击外部关闭）
    pub popup: Rect,
    /// 底部边框动作按钮热区（`R 刷新` / `C 复制` / `Esc 关闭`）
    pub footer_actions: Vec<(Rect, OverlayFooterAction)>,
    /// 内容区可视行数
    pub visible_rows: usize,
    /// 内容区最大垂直滚动偏移
    pub max_scroll: usize,
}

/// `/btw` 旁路追问浮窗鼠标热区与滚动元数据。
#[derive(Default, Debug, Clone)]
pub struct BtwModalHits {
    /// 弹窗外框整体区域（点击外部关闭）
    pub popup: Rect,
    /// 底部边框动作按钮热区（`n 追问` / `c 复制` / `Esc 关闭`）
    pub footer_actions: Vec<(Rect, OverlayFooterAction)>,
    /// 内容区可视行数
    pub visible_rows: usize,
    /// 内容区最大垂直滚动偏移
    pub max_scroll: usize,
}

/// `/connect` 供应商接入向导弹窗鼠标热区。
#[derive(Default, Debug, Clone)]
pub struct ConnectModalHits {
    /// 弹窗外框整体区域（点击外框之外关闭非探测态弹窗）
    pub popup: Rect,
    /// 可点击列表行热区（第 1 步供应商、全目录条目或第 3 步模型行）：`(行区域, 列表下标)`
    pub list_items: Vec<(Rect, usize)>,
    /// 第 2 步表单可点击槽位热区：`(行区域, FormSlot)`
    pub form_slots: Vec<(Rect, FormSlot)>,
    /// 底部边框动作按钮热区（确认 / 返回关闭）
    pub footer_actions: Vec<(Rect, OverlayFooterAction)>,
}

/// 单帧内所有活跃浮层与抽屉的鼠标命中热区汇总。
#[derive(Default, Debug, Clone)]
pub struct OverlayHits {
    pub picker: PickerHits,
    pub connect_modal: ConnectModalHits,
    pub model_config: ModelConfigHits,
    pub acp_config: AcpConfigHits,
    pub prompt_config: PromptConfigHits,
    pub usage_modal: UsageModalHits,
    pub btw_modal: BtwModalHits,
    pub goal_modal: GoalModalHits,
    pub prompt_viewer: PromptViewerHits,
    pub knowledge_manager: KnowledgeManagerHits,
    pub tree_viewer: TreeViewerHits,
    pub permission: PermissionHits,
    pub elicitation: ElicitationHits,
    pub completion: CompletionHits,
}

/// 【浮层】【边框提示按钮】构造右对齐边框提示行，输出每个可点击动作按钮的精确热区；悬停仅高亮前景无背景。
///
/// 参数:
/// - `block_area`: 外框 `Block` 的完整矩形（含左右边框）
/// - `y`: 该边框提示所在的屏幕行（顶边框 `area.y` 或底边框 `area.bottom() - 1`）
/// - `segments`: 提示片段列表，`(显示文案, 关联动作)`；`None` 表示普通说明或分隔符
/// - `hover`: 当前全局悬停目标
///
/// 返回:
/// - `(右对齐边框 Line, 可点击按钮热区集合)`
pub fn build_right_hint_line(
    block_area: Rect,
    y: u16,
    segments: &[(&str, Option<OverlayFooterAction>)],
    hover: &HoverTarget,
) -> (Line<'static>, Vec<(Rect, OverlayFooterAction)>) {
    let inner_left = block_area.x.saturating_add(1);
    let inner_right = block_area.right().saturating_sub(1);
    let inner_w = inner_right.saturating_sub(inner_left);

    // 1. 窄屏下从左侧逐段裁剪前导说明，优先保留尾部核心动作按钮（如 Enter / Esc）防止热区被右侧截断
    let mut start_idx = 0usize;
    while start_idx + 1 < segments.len() {
        let content_w: usize = segments[start_idx..].iter().map(|(t, _)| t.width()).sum();
        if content_w + 2 <= usize::from(inner_w) {
            break;
        }
        start_idx += 1;
        while start_idx + 1 < segments.len()
            && segments[start_idx].1.is_none()
            && segments[start_idx].0.trim() == "·"
        {
            start_idx += 1;
        }
    }
    let active_segments = &segments[start_idx..];

    let mut spans = Vec::with_capacity(active_segments.len() + 2);
    let mut hits = Vec::new();
    let content_w: usize = active_segments.iter().map(|(t, _)| t.width()).sum();
    let total_w = u16::try_from(content_w + 2).unwrap_or(u16::MAX);
    let start_x = if total_w >= inner_w {
        inner_left
    } else {
        inner_right.saturating_sub(total_w)
    };

    // 2. 按精确屏幕坐标写入样式与动作热区
    spans.push(Span::styled(" ", theme::faint()));
    let mut cursor_x = start_x.saturating_add(1);
    for &(text, action) in active_segments {
        let seg_w = u16::try_from(text.width()).unwrap_or(0);
        if let Some(act) = action {
            let hovered = matches!(hover, HoverTarget::OverlayAction(a) if *a == act);
            // 悬停时仅高亮前景文字，不铺设任何背景色
            let style = if hovered {
                theme::accent_bold()
            } else {
                theme::dim()
            };
            if cursor_x < inner_right && seg_w > 0 {
                let clipped_w = seg_w.min(inner_right.saturating_sub(cursor_x));
                hits.push((Rect::new(cursor_x, y, clipped_w, 1), act));
            }
            spans.push(Span::styled(text.to_string(), style));
        } else {
            spans.push(Span::styled(text.to_string(), theme::faint()));
        }
        cursor_x = cursor_x.saturating_add(seg_w);
    }
    spans.push(Span::styled(" ", theme::faint()));

    (Line::from(spans).right_aligned(), hits)
}
