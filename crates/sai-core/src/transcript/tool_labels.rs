//! 工具调用展示风格配置与中英文语义动词映射。
//! 支持在传统中文标签（执行 / 读取 / 编辑 / 探索）与按执行状态区分时态的语义英文标签
//! （Running / Ran、Reading / Read、Editing / Edited、Exploring / Explored 等）之间实时切换。

#![allow(missing_docs)]

use serde::{Deserialize, Serialize};

/// 工具调用标题栏的语言与语义风格。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolLabelStyle {
    /// 传统中文简短标签（执行 / 读取 / 编辑 / 搜索 / 探索）
    #[default]
    #[serde(alias = "cn", alias = "chinese")]
    Zh,
    /// 语义英文动词标签（按进行中/已完成区分 Running/Ran、Reading/Read、Editing/Edited、Exploring/Explored）
    #[serde(rename = "en", alias = "semantic", alias = "english")]
    Semantic,
}

impl ToolLabelStyle {
    /// 按指定界面语言返回用于在选择器与提示中展示的完整名称。
    ///
    /// 参数:
    /// - `ui_lang`: 当前界面显示语言
    ///
    /// 返回:
    /// - 对应界面语言的选项名称
    pub const fn label_styled(self, ui_lang: Self) -> &'static str {
        match (ui_lang, self) {
            (Self::Zh, Self::Zh) => "中文 (zh)",
            (Self::Zh, Self::Semantic) => "English (en)",
            (Self::Semantic, Self::Zh) => "Chinese (zh)",
            (Self::Semantic, Self::Semantic) => "English (en)",
        }
    }

    /// 返回用于在选择器与提示中展示的完整名称。
    ///
    /// 返回:
    /// - 当前风格的展示名称与标识
    pub const fn label(self) -> &'static str {
        match self {
            Self::Zh => "中文 (zh)",
            Self::Semantic => "English (en)",
        }
    }

    /// 返回配置标识字符串（用于序列化说明与选择器 ID）。
    ///
    /// 返回:
    /// - `"zh"` 或 `"en"`
    pub const fn id(self) -> &'static str {
        match self {
            Self::Zh => "zh",
            Self::Semantic => "en",
        }
    }

    /// 在中文标签与语义英文之间翻转切换。
    ///
    /// 返回:
    /// - 切换后的目标 `ToolLabelStyle`
    pub const fn toggled(self) -> Self {
        match self {
            Self::Zh => Self::Semantic,
            Self::Semantic => Self::Zh,
        }
    }

    /// 解析命令行参数或 `/tools` 命令子参数。
    ///
    /// 参数:
    /// - `raw`: 用户输入的风格标识字符串
    ///
    /// 返回:
    /// - 匹配时返回对应 `ToolLabelStyle`，无法识别返回 `None`
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "zh" | "cn" | "zh-cn" | "chinese" | "中文" => Some(Self::Zh),
            "en" | "eng" | "english" | "semantic" | "英文" | "语义" => Some(Self::Semantic),
            _ => None,
        }
    }

    /// 根据工具类别、工具名称与运行状态生成标题动词标签。
    ///
    /// 参数:
    /// - `kind`: ACP 工具类别（如 `read`、`edit`、`execute`、`search`、`fetch`）
    /// - `name`: 原始工具名（用于细化 `write_file`、`ask_question` 及兜底展示）
    /// - `status`: 工具当前状态（如 `in_progress`、`pending`、`completed`、`failed`）
    ///
    /// 返回:
    /// - 用于单条工具卡片标题栏的动词标签
    pub fn tool_verb<'a>(self, kind: &str, name: &'a str, status: &str) -> &'a str {
        let lower = name.trim().to_ascii_lowercase();
        let in_progress = is_in_progress_status(status);
        match self {
            Self::Zh => match kind {
                "read" => "读取",
                "edit" => {
                    if is_write_tool_name(&lower) {
                        "写入"
                    } else {
                        "编辑"
                    }
                }
                "execute" => "执行",
                "search" => "搜索",
                "fetch" => "网络",
                "delete" => "删除",
                "move" => "移动",
                "think" => "思考",
                "switch_mode" => "切换模式",
                "mcp" => "MCP",
                "subagent" => "子代理",
                "question" => "提问",
                "skill" => "技能",
                "jev_route" => "Jev 路由",
                "jev_audit" => "Jev 审计",
                "code_mode" => {
                    if lower == "wait" {
                        "等待 Cell"
                    } else {
                        "Code Mode"
                    }
                }
                _ if lower == "request_capability" => "Jev 能力",
                _ if lower == "ask_question" || lower == "askuserquestion" => "提问",
                _ if lower == "kill_shell" || lower == "killshell" => "终止进程",
                _ if lower == "bash_output" || lower == "bashoutput" => "终端输出",
                _ if crate::acp::tool_norm::is_placeholder_name(name) => "工具",
                _ => name,
            },
            Self::Semantic => {
                // 1. 优先按标准 ACP 及归一化语义类别区分进行中与已完成时态
                match kind {
                    "read" => {
                        if in_progress {
                            "Reading"
                        } else {
                            "Read"
                        }
                    }
                    "edit" => {
                        if is_write_tool_name(&lower) {
                            if in_progress { "Writing" } else { "Wrote" }
                        } else if in_progress {
                            "Editing"
                        } else {
                            "Edited"
                        }
                    }
                    "execute" => {
                        if in_progress {
                            "Running"
                        } else {
                            "Ran"
                        }
                    }
                    "search" => {
                        if in_progress {
                            "Searching"
                        } else {
                            "Searched"
                        }
                    }
                    "fetch" => {
                        if in_progress {
                            "Fetching"
                        } else {
                            "Fetched"
                        }
                    }
                    "delete" => {
                        if in_progress {
                            "Deleting"
                        } else {
                            "Deleted"
                        }
                    }
                    "move" => {
                        if in_progress {
                            "Moving"
                        } else {
                            "Moved"
                        }
                    }
                    "think" => {
                        if in_progress {
                            "Thinking"
                        } else {
                            "Thought"
                        }
                    }
                    "switch_mode" => {
                        if in_progress {
                            "Switching mode"
                        } else {
                            "Switched mode"
                        }
                    }
                    "mcp" => {
                        if in_progress {
                            "Calling MCP"
                        } else {
                            "Called MCP"
                        }
                    }
                    "subagent" => {
                        if in_progress {
                            "Delegating"
                        } else {
                            "Delegated"
                        }
                    }
                    "question" => {
                        if in_progress {
                            "Asking"
                        } else {
                            "Asked"
                        }
                    }
                    "skill" => {
                        if in_progress {
                            "Running skill"
                        } else {
                            "Ran skill"
                        }
                    }
                    "jev_route" => {
                        if in_progress {
                            "Jev Routing"
                        } else {
                            "Jev Route"
                        }
                    }
                    "jev_audit" => {
                        if in_progress {
                            "Jev Auditing"
                        } else {
                            "Jev Audit"
                        }
                    }
                    "code_mode" => {
                        if lower == "wait" {
                            if in_progress {
                                "Waiting Cell"
                            } else {
                                "Waited Cell"
                            }
                        } else if in_progress {
                            "Running Code Mode"
                        } else {
                            "Ran Code Mode"
                        }
                    }
                    _ if lower == "request_capability" => {
                        if in_progress {
                            "Jev Routing"
                        } else {
                            "Jev Capability"
                        }
                    }
                    _ if lower == "ask_question" || lower == "askuserquestion" => {
                        if in_progress {
                            "Asking"
                        } else {
                            "Asked"
                        }
                    }
                    _ if lower == "kill_shell" || lower == "killshell" => {
                        if in_progress {
                            "Stopping"
                        } else {
                            "Stopped"
                        }
                    }
                    _ if lower == "bash_output" || lower == "bashoutput" => {
                        if in_progress {
                            "Reading output"
                        } else {
                            "Read output"
                        }
                    }
                    _ if crate::acp::tool_norm::is_placeholder_name(name) => "Tool",
                    // 2. 其他未归类工具按原名透出，避免丢失自定义工具语义
                    _ => name,
                }
            }
        }
    }

    /// 生成多行命令展开态的标题副文案（如 `3 行命令` / `3 lines`）。
    ///
    /// 参数:
    /// - `line_count`: 非空命令总行数
    ///
    /// 返回:
    /// - 格式化后的行数说明
    pub fn multiline_command_meta(self, line_count: usize) -> String {
        match self {
            Self::Zh => format!("{line_count} 行命令"),
            Self::Semantic => {
                if line_count == 1 {
                    "1 line".to_string()
                } else {
                    format!("{line_count} lines")
                }
            }
        }
    }

    /// 返回连续纯文本读取折叠条的前缀标签（含尾部空格）。
    ///
    /// 参数:
    /// - `any_running`: 分组内是否存在仍在执行中的读取调用
    ///
    /// 返回:
    /// - 如 `"探索 "`、`"Exploring "` 或 `"Explored "`
    pub const fn read_group_prefix(self, any_running: bool) -> &'static str {
        match self {
            Self::Zh => "探索 ",
            Self::Semantic => {
                if any_running {
                    "Exploring "
                } else {
                    "Explored "
                }
            }
        }
    }

    /// 返回连续读取去重合并后的总次数后缀（如 ` · 4 次` / ` · 4 reads`）。
    ///
    /// 参数:
    /// - `total_reads`: 原始读取工具条数
    ///
    /// 返回:
    /// - 格式化后的次数后缀
    pub fn read_group_count_suffix(self, total_reads: usize) -> String {
        match self {
            Self::Zh => format!(" · {total_reads} 次"),
            Self::Semantic => format!(" · {total_reads} reads"),
        }
    }

    /// 返回已展开连续读取组的顶部控制行文案（如 `探索 · 3 次读取` / `Explored · 3 reads`）。
    ///
    /// 参数:
    /// - `total_reads`: 分组包含的读取工具条数
    /// - `any_running`: 分组内是否存在仍在执行中的读取调用
    ///
    /// 返回:
    /// - 格式化后的分组头标题
    pub fn read_group_expanded_header(self, total_reads: usize, any_running: bool) -> String {
        match self {
            Self::Zh => format!("探索 · {total_reads} 次读取"),
            Self::Semantic => {
                let verb = if any_running { "Exploring" } else { "Explored" };
                format!("{verb} · {total_reads} reads")
            }
        }
    }

    /// 返回子代理正文卡片与状态栏前缀标签。
    ///
    /// 返回:
    /// - `"子代理"` 或 `"Subagent"`
    pub const fn subagent_label(self) -> &'static str {
        match self {
            Self::Zh => "子代理",
            Self::Semantic => "Subagent",
        }
    }

    /// 返回思考块标题动词标签（按进行中与已完成区分时态）。
    ///
    /// 参数:
    /// - `busy`: 当前思考块是否仍在流式生成中
    ///
    /// 返回:
    /// - `"思考中"` / `"思考"` 或 `"Thinking"` / `"Thought"`
    pub const fn thought_label(self, busy: bool) -> &'static str {
        match self {
            Self::Zh => {
                if busy {
                    "思考中"
                } else {
                    "思考"
                }
            }
            Self::Semantic => {
                if busy {
                    "Thinking"
                } else {
                    "Thought"
                }
            }
        }
    }

    /// 返回时间线待办卡片与侧边栏待办区标题标签。
    ///
    /// 返回:
    /// - `"待办"` 或 `"Todos"`
    pub const fn plan_title(self) -> &'static str {
        match self {
            Self::Zh => "待办",
            Self::Semantic => "Todos",
        }
    }

    /// 返回底部停靠待办条左侧计数徽标（如 `待办 2/3` / `Todos 2/3`）。
    ///
    /// 参数:
    /// - `finished`: 已完成待办条数
    /// - `total`: 待办总条数
    ///
    /// 返回:
    /// - 格式化后的待办进度徽标
    pub fn todo_bar_badge(self, finished: usize, total: usize) -> String {
        match self {
            Self::Zh => format!("待办 {finished}/{total}"),
            Self::Semantic => format!("Todos {finished}/{total}"),
        }
    }

    /// 返回底部停靠待办条右侧快捷键展开/收起提示。
    ///
    /// 参数:
    /// - `expanded`: 当前是否处于展开态
    ///
    /// 返回:
    /// - 快捷键提示文案
    pub const fn todo_bar_toggle_hint(self, expanded: bool) -> &'static str {
        match (self, expanded) {
            (Self::Zh, true) => "▴ Ctrl+T 收起",
            (Self::Zh, false) => "▸ Ctrl+T 展开",
            (Self::Semantic, true) => "▴ Ctrl+T Hide",
            (Self::Semantic, false) => "▸ Ctrl+T Show",
        }
    }

    /// 返回待办清单上方省略条数提示（统一使用纵向省略符 `⋮`）。
    ///
    /// 参数:
    /// - `count`: 上方被折叠的待办数
    /// - `compact`: 是否为窄侧边栏紧凑文案
    ///
    /// 返回:
    /// - 格式化后的省略提示行
    pub fn todo_omitted_above(self, count: usize, compact: bool) -> String {
        match self {
            Self::Zh => {
                if compact {
                    format!("  ⋮ 上方 {count} 项")
                } else {
                    format!("  ⋮ 上方还有 {count} 项")
                }
            }
            Self::Semantic => format!("  ⋮ {count} more above"),
        }
    }

    /// 返回待办清单下方省略条数提示（统一使用纵向省略符 `⋮`）。
    ///
    /// 参数:
    /// - `count`: 其余被折叠的待办数
    ///
    /// 返回:
    /// - 格式化后的省略提示行
    pub fn todo_omitted_below(self, count: usize) -> String {
        match self {
            Self::Zh => format!("  ⋮ 其余 {count} 项"),
            Self::Semantic => format!("  ⋮ {count} more"),
        }
    }

    /// 返回后台任务标题标签（供侧边栏与空闲态状态行使用）。
    ///
    /// 返回:
    /// - `"后台任务"` 或 `"Background"`
    pub const fn background_tasks_label(self) -> &'static str {
        match self {
            Self::Zh => "后台任务",
            Self::Semantic => "Background",
        }
    }

    /// 返回运行中底行紧凑后台任务前缀标签。
    ///
    /// 返回:
    /// - `"后台"` 或 `"Bg"`
    pub const fn background_short_label(self) -> &'static str {
        match self {
            Self::Zh => "后台",
            Self::Semantic => "Bg",
        }
    }

    /// 返回侧边栏超出 3 项后台任务时的省略提示。
    ///
    /// 参数:
    /// - `more`: 超出的后台任务数
    ///
    /// 返回:
    /// - 格式化后的省略提示
    pub fn background_more_label(self, more: usize) -> String {
        match self {
            Self::Zh => format!("  +{more} 项后台运行中"),
            Self::Semantic => format!("  +{more} more running"),
        }
    }

    /// 返回底部状态行在空闲或生成态的语义工作状态文案。
    ///
    /// 参数:
    /// - `state`: 抽象工作状态类别
    ///
    /// 返回:
    /// - 对应语言的简短状态标签
    pub const fn work_status_label(self, state: WorkStatusKind) -> &'static str {
        match (self, state) {
            (Self::Zh, WorkStatusKind::Thinking) => "思考中",
            (Self::Zh, WorkStatusKind::Generating) => "正在生成",
            (Self::Zh, WorkStatusKind::Waiting) => "等待响应",
            (Self::Zh, WorkStatusKind::PreparingTool) => "正在准备工具调用",
            (Self::Zh, WorkStatusKind::Compacting) => "压缩上下文",
            (Self::Zh, WorkStatusKind::Editing) => "正在编辑",
            (Self::Zh, WorkStatusKind::Reading) => "正在读取",
            (Self::Zh, WorkStatusKind::Running) => "正在执行",
            (Self::Zh, WorkStatusKind::Searching) => "正在搜索",
            (Self::Zh, WorkStatusKind::Fetching) => "正在获取",
            (Self::Zh, WorkStatusKind::Working) => "正在处理",
            (Self::Zh, WorkStatusKind::JevRouting) => "Jev 路由评估中",
            (Self::Zh, WorkStatusKind::JevAuditing) => "Jev 权限审计中",
            (Self::Zh, WorkStatusKind::CodeMode) => "Code Mode 编排中",
            (Self::Semantic, WorkStatusKind::Thinking) => "Thinking",
            (Self::Semantic, WorkStatusKind::Generating) => "Generating",
            (Self::Semantic, WorkStatusKind::Waiting) => "Waiting",
            (Self::Semantic, WorkStatusKind::PreparingTool) => "Preparing tool call",
            (Self::Semantic, WorkStatusKind::Compacting) => "Compacting",
            (Self::Semantic, WorkStatusKind::Editing) => "Editing",
            (Self::Semantic, WorkStatusKind::Reading) => "Reading",
            (Self::Semantic, WorkStatusKind::Running) => "Running",
            (Self::Semantic, WorkStatusKind::Searching) => "Searching",
            (Self::Semantic, WorkStatusKind::Fetching) => "Fetching",
            (Self::Semantic, WorkStatusKind::Working) => "Working",
            (Self::Semantic, WorkStatusKind::JevRouting) => "Jev Routing",
            (Self::Semantic, WorkStatusKind::JevAuditing) => "Jev Auditing",
            (Self::Semantic, WorkStatusKind::CodeMode) => "Running Code Mode",
        }
    }

    /// 返回回合过程折叠条的标题文案（收起态 vs 展开态）。
    pub const fn turn_fold_title(self, collapsed: bool) -> &'static str {
        match (self, collapsed) {
            (Self::Zh, true) => "已折叠过程",
            (Self::Zh, false) => "执行过程",
            (Self::Semantic, true) => "Collapsed process",
            (Self::Semantic, false) => "Process",
        }
    }

    /// 返回回合过程展开后底部轻量收起按钮文案。
    pub const fn turn_fold_collapse_footer(self) -> &'static str {
        match self {
            Self::Zh => "▴ 收起过程",
            Self::Semantic => "▴ Collapse process",
        }
    }

    /// 返回回合过程摘要中的思考次数文案。
    pub fn turn_fold_thoughts(self, count: usize) -> String {
        match self {
            Self::Zh => format!("{count} 次思考"),
            Self::Semantic => {
                if count == 1 {
                    "1 thought".into()
                } else {
                    format!("{count} thoughts")
                }
            }
        }
    }

    /// 返回回合过程摘要中的工具调用次数文案。
    pub fn turn_fold_tools(self, count: usize) -> String {
        match self {
            Self::Zh => format!("{count} 次工具"),
            Self::Semantic => {
                if count == 1 {
                    "1 tool".into()
                } else {
                    format!("{count} tools")
                }
            }
        }
    }

    /// 返回回合过程摘要中的计划卡片次数文案。
    pub fn turn_fold_plans(self, count: usize) -> String {
        match self {
            Self::Zh => format!("{count} 份计划"),
            Self::Semantic => {
                if count == 1 {
                    "1 plan".into()
                } else {
                    format!("{count} plans")
                }
            }
        }
    }

    /// 返回回合过程摘要中的中间回复段数文案。
    pub fn turn_fold_interim_replies(self, count: usize) -> String {
        match self {
            Self::Zh => format!("{count} 段中间回复"),
            Self::Semantic => {
                if count == 1 {
                    "1 interim reply".into()
                } else {
                    format!("{count} interim replies")
                }
            }
        }
    }

    /// 返回回合过程摘要中的过程提示条数文案。
    pub fn turn_fold_notices(self, count: usize) -> String {
        match self {
            Self::Zh => format!("{count} 条提示"),
            Self::Semantic => {
                if count == 1 {
                    "1 notice".into()
                } else {
                    format!("{count} notices")
                }
            }
        }
    }

    /// 返回回合过程摘要中仍有运行中工具的计数尾缀。
    pub fn turn_fold_running_suffix(self, count: usize) -> String {
        match self {
            Self::Zh => format!(" · {count} 运行中"),
            Self::Semantic => format!(" · {count} running"),
        }
    }
}

/// 底部实时状态行对应的抽象工作状态类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkStatusKind {
    Thinking,
    Generating,
    Waiting,
    PreparingTool,
    Compacting,
    Editing,
    Reading,
    Running,
    Searching,
    Fetching,
    Working,
    JevRouting,
    JevAuditing,
    CodeMode,
}

/// 判断工具调用是否属于 Code Mode 沙箱编排元工具（`exec` 或 `wait`）。
///
/// 参数:
/// - `name`: 工具名称
/// - `kind`: 归一化后的 ACP 工具类别
///
/// 返回:
/// - 属于 Code Mode 工具时返回 `true`
pub fn is_code_mode_tool(name: &str, kind: &str) -> bool {
    kind.eq_ignore_ascii_case("code_mode")
        || matches!(name.trim().to_ascii_lowercase().as_str(), "exec" | "wait")
            && !kind.eq_ignore_ascii_case("execute")
}

/// 判断工具状态是否属于未完成/进行中态（用于语义英文选择进行时动词）。
fn is_in_progress_status(status: &str) -> bool {
    !matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "completed"
            | "failed"
            | "error"
            | "cancelled"
            | "canceled"
            | "done"
            | "succeeded"
            | "escalated"
            | "degraded"
    )
}

/// 判断编辑类工具名称是否语义偏向整文件写入/创建（展示 Writing / Wrote）。
fn is_write_tool_name(lower_name: &str) -> bool {
    lower_name.starts_with("write") || lower_name.starts_with("create")
}
