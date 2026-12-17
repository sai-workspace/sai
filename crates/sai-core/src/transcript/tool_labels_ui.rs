//! 工具描述风格扩展 UI 文案：统一管理折叠条、图片控制条、连接态与底栏缓存的双语展示。

use crate::transcript::FoldSection;

use super::tool_labels::ToolLabelStyle;

impl ToolLabelStyle {
    /// 返回正文折叠条的剩余行数前缀提示（如 `⋮ 剩余 24 行` / `⋮ 24 more lines`）。
    ///
    /// 参数:
    /// - `section`: 折叠分区类型（思考块为向上追溯，其余为向下剩余）
    /// - `omitted`: 隐藏的视觉行数
    /// - `compact`: 窄屏紧凑模式（省略多余修饰词）
    ///
    /// 返回:
    /// - 格式化后的前缀字符串
    pub fn fold_omitted_prefix(
        self,
        section: FoldSection,
        omitted: usize,
        compact: bool,
    ) -> String {
        match (self, section == FoldSection::Thought, compact) {
            (Self::Zh, true, false) => format!("⋮ 前面还有 {omitted} 行"),
            (Self::Zh, true, true) => format!("⋮ 前 {omitted} 行"),
            (Self::Zh, false, false) => format!("⋮ 剩余 {omitted} 行"),
            (Self::Zh, false, true) => format!("⋮ 剩 {omitted} 行"),
            (Self::Semantic, true, false) => format!("⋮ {omitted} lines above"),
            (Self::Semantic, true, true) => format!("⋮ +{omitted} above"),
            (Self::Semantic, false, false) => format!("⋮ {omitted} more lines"),
            (Self::Semantic, false, true) => format!("⋮ +{omitted} more"),
        }
    }

    /// 返回折叠条的步进展开按钮文案（如 `+40 行` / `+40`）。
    ///
    /// 参数:
    /// - `step`: 单次展开步长
    /// - `compact`: 是否为窄屏紧凑文案
    ///
    /// 返回:
    /// - 格式化后的步进按钮标签
    pub fn fold_reveal_step_label(self, step: usize, compact: bool) -> String {
        match (self, compact) {
            (Self::Zh, false) => format!("+{step} 行"),
            (Self::Zh, true) => format!("+{step}"),
            (Self::Semantic, false) => format!("+{step} lines"),
            (Self::Semantic, true) => format!("+{step}"),
        }
    }

    /// 返回折叠条「展开全部」按钮文案。
    pub const fn fold_reveal_all_label(self, compact: bool) -> &'static str {
        match (self, compact) {
            (Self::Zh, false) => "展开全部",
            (Self::Zh, true) => "全部",
            (Self::Semantic, false) => "Show all",
            (Self::Semantic, true) => "All",
        }
    }

    /// 返回剩余行数不超过步长时的一次性展开按钮文案。
    ///
    /// 参数:
    /// - `section`: 折叠分区类型
    /// - `omitted`: 剩余隐藏行数
    /// - `compact`: 是否为窄屏紧凑文案
    ///
    /// 返回:
    /// - 精确展开按钮标签
    pub fn fold_reveal_exact_label(
        self,
        section: FoldSection,
        omitted: usize,
        compact: bool,
    ) -> String {
        match (self, section == FoldSection::Thought, compact) {
            (Self::Zh, true, false) => format!("展开前 {omitted} 行"),
            (Self::Zh, true, true) => format!("+{omitted} 行"),
            (Self::Zh, false, false) => format!("展开剩余 {omitted} 行"),
            (Self::Zh, false, true) => format!("+{omitted} 行"),
            (Self::Semantic, true, false) => format!("Show {omitted} above"),
            (Self::Semantic, true, true) => format!("+{omitted}"),
            (Self::Semantic, false, false) => format!("Show {omitted} more"),
            (Self::Semantic, false, true) => format!("+{omitted}"),
        }
    }

    /// 返回「查看完整文件」按钮文案。
    pub const fn fold_full_file_label(self, compact: bool) -> &'static str {
        match (self, compact) {
            (Self::Zh, false) => "查看完整文件",
            (Self::Zh, true) => "全文",
            (Self::Semantic, false) => "Full file",
            (Self::Semantic, true) => "Full",
        }
    }

    /// 返回底部统一收起按钮文案。
    pub const fn fold_collapse_label(self, compact: bool) -> &'static str {
        match (self, compact) {
            (Self::Zh, false) => "▴ 收起",
            (Self::Zh, true) => "▴",
            (Self::Semantic, false) => "▴ Collapse",
            (Self::Semantic, true) => "▴",
        }
    }

    /// 返回小图预览展开/收起按钮文案（统一使用 `▴` 表示收起动作）。
    ///
    /// 参数:
    /// - `expanded`: 当前小图是否处于展开态
    /// - `with_arrow`: 是否在文案前附带方向指示符
    ///
    /// 返回:
    /// - 对应语言的控制标签
    pub const fn image_toggle_label(self, expanded: bool, with_arrow: bool) -> &'static str {
        match (self, expanded, with_arrow) {
            (Self::Zh, true, true) => "▴ 收起小图",
            (Self::Zh, true, false) => "收起小图",
            (Self::Zh, false, true) => "▸ 展开小图",
            (Self::Zh, false, false) => "展开小图",
            (Self::Semantic, true, true) => "▴ Hide preview",
            (Self::Semantic, true, false) => "Hide preview",
            (Self::Semantic, false, true) => "▸ Show preview",
            (Self::Semantic, false, false) => "Show preview",
        }
    }

    /// 返回「打开原图」行内按钮文案。
    pub const fn open_image_label(self) -> &'static str {
        match self {
            Self::Zh => "打开原图",
            Self::Semantic => "Open image",
        }
    }

    /// 返回多图数量徽标文案（如 `2 张图片` / `2 images`）。
    pub fn image_count_label(self, count: usize) -> String {
        match self {
            Self::Zh => format!("{count} 张图片"),
            Self::Semantic => {
                if count == 1 {
                    "1 image".to_string()
                } else {
                    format!("{count} images")
                }
            }
        }
    }

    /// 返回底栏与侧边栏缓存命中率展示文案（侧边栏清晰可读，底栏采用极简紧凑写法）。
    ///
    /// 参数:
    /// - `pct`: 缓存命中百分比
    /// - `compact`: 是否启用底栏紧凑写法
    ///
    /// 返回:
    /// - 如 `缓存 93%` / `Cache 93%` 或紧凑 `缓93%` / `C93%`
    pub fn cache_hit_label(self, pct: u64, compact: bool) -> String {
        match (self, compact) {
            (Self::Zh, false) => format!("缓存 {pct}%"),
            (Self::Zh, true) => format!("缓{pct}%"),
            (Self::Semantic, false) => format!("Cache {pct}%"),
            (Self::Semantic, true) => format!("C{pct}%"),
        }
    }

    /// 返回连续读取组存在失败条目时的精简后缀（如 ` · 1 失败` / ` · 1 failed`）。
    ///
    /// 参数:
    /// - `failed_count`: 分组内读取失败的条目数
    ///
    /// 返回:
    /// - 格式化后的失败计数后缀
    pub fn read_group_failed_suffix(self, failed_count: usize) -> String {
        match self {
            Self::Zh => format!(" · {failed_count} 失败"),
            Self::Semantic => format!(" · {failed_count} failed"),
        }
    }

    /// 返回主对话顶部右侧「更多消息跳转」按钮文案（带用户消息条数或简洁触发标签）。
    ///
    /// 参数:
    /// - `count`: 当前会话用户消息总数
    /// - `compact`: 窄宽度时是否省略计数
    ///
    /// 返回:
    /// - 如 `更多 (4) ▾` / `more (4) ▾` 或紧凑 `更多 ▾` / `more ▾`
    pub fn top_more_label(self, count: usize, compact: bool) -> String {
        match (self, compact || count <= 1) {
            (Self::Zh, true) => "更多 ▾".to_string(),
            (Self::Zh, false) => format!("更多 ({count}) ▾"),
            (Self::Semantic, true) => "more ▾".to_string(),
            (Self::Semantic, false) => format!("more ({count}) ▾"),
        }
    }

    /// 返回顶部黏性用户消息条右侧的跳转提示文案。
    pub const fn sticky_jump_hint(self) -> &'static str {
        match self {
            Self::Zh => "↑ 跳转",
            Self::Semantic => "↑ Jump",
        }
    }

    /// 返回侧边栏默认未命名会话标题。
    pub const fn sidebar_untitled_session(self) -> &'static str {
        match self {
            Self::Zh => "未命名会话",
            Self::Semantic => "Untitled Session",
        }
    }

    /// 【终端启动】【子代理身份】按后端 acp、父会话短标识 parent_short 和关闭状态 closed 返回侧栏说明。
    pub fn sidebar_worker_meta(self, acp: &str, parent_short: &str, closed: bool) -> String {
        let (builtin, parent, suffix) = match self {
            Self::Zh => ("内置内核", "父", " · 已关闭"),
            Self::Semantic => ("Built-in", "Parent", " · Closed"),
        };
        let backend = if acp == "builtin" {
            builtin.to_owned()
        } else {
            format!("ACP {acp}")
        };
        let state = if closed { suffix } else { "" };
        format!("  {backend} · {parent} {parent_short}{state}")
    }

    /// 返回侧边栏「上下文」区块标题。
    pub const fn sidebar_context_title(self) -> &'static str {
        match self {
            Self::Zh => "上下文",
            Self::Semantic => "Context",
        }
    }

    /// 返回侧边栏「用量」区块标题。
    pub const fn sidebar_usage_title(self) -> &'static str {
        match self {
            Self::Zh => "用量",
            Self::Semantic => "Usage",
        }
    }

    /// 返回侧边栏「改动」区块标题。
    pub const fn sidebar_changes_title(self) -> &'static str {
        match self {
            Self::Zh => "改动",
            Self::Semantic => "Changes",
        }
    }

    /// 返回侧边栏「改动」列表超出默认条数上限时的展开提示文案。
    ///
    /// 参数:
    /// - `more`: 隐藏的剩余改动文件数量
    ///
    /// 返回:
    /// - 对应语言的展开控制行文案
    pub fn sidebar_more_files(self, more: usize) -> String {
        match self {
            Self::Zh => format!("  +{more} 更多文件"),
            Self::Semantic => format!("  +{more} more files"),
        }
    }

    /// 返回侧边栏「改动」列表展开全部后的收起提示文案。
    pub const fn sidebar_changes_less(self) -> &'static str {
        match self {
            Self::Zh => "  ▴ 收起列表",
            Self::Semantic => "  ▴ Show less",
        }
    }

    /// 返回侧边栏「子代理」区块标题（英文采用复数 `Subagents`）。
    pub const fn sidebar_subagents_title(self) -> &'static str {
        match self {
            Self::Zh => "子代理",
            Self::Semantic => "Subagents",
        }
    }

    /// 返回侧边栏可点击标题悬停时的轻量动作提示（透明模式下强化可交互感知）。
    pub fn sidebar_hover_action(self, kind: &str) -> &'static str {
        match (self, kind) {
            (Self::Zh, "status") => "详情 ▸",
            (Self::Semantic, "status") => "Status ▸",
            (Self::Zh, "jump") => "定位 ▸",
            (Self::Semantic, "jump") => "Jump ▸",
            _ => "",
        }
    }

    /// 返回侧边栏用量输入/输出统计行（无前导缩进，适配统一 0 列对齐网格）。
    pub fn sidebar_usage_io(self, input: &str, output: &str) -> String {
        match self {
            Self::Zh => format!("输入 {input} · 输出 {output}"),
            Self::Semantic => format!("In {input} · Out {output}"),
        }
    }

    /// 返回侧边栏「最近会话」区块标题。
    pub const fn sidebar_sessions_title(self) -> &'static str {
        match self {
            Self::Zh => "最近会话",
            Self::Semantic => "Sessions",
        }
    }

    /// 返回侧边栏通用 `+N 更多` 省略提示。
    pub fn sidebar_more_count(self, more: usize) -> String {
        match self {
            Self::Zh => format!("  +{more} 更多"),
            Self::Semantic => format!("  +{more} more"),
        }
    }

    /// 返回侧边栏会话/Worker 状态微标（运行、待审、报错、完成、未激活、空闲、空）。
    pub fn sidebar_badge_running(self, count: usize) -> String {
        match self {
            Self::Zh => format!("{count}跑"),
            Self::Semantic => format!("{count} run"),
        }
    }

    /// 返回侧边栏待审计数徽标。
    pub fn sidebar_badge_waiting(self, count: usize) -> String {
        match self {
            Self::Zh => format!("{count}审"),
            Self::Semantic => format!("{count} ask"),
        }
    }

    /// 返回侧边栏报错计数徽标。
    pub fn sidebar_badge_error(self, count: usize) -> String {
        match self {
            Self::Zh => format!("{count}错"),
            Self::Semantic => format!("{count} err"),
        }
    }

    /// 返回侧边栏完成计数徽标。
    pub fn sidebar_badge_done(self, count: usize) -> String {
        match self {
            Self::Zh => format!("{count}完"),
            Self::Semantic => format!("{count} done"),
        }
    }

    /// 返回侧边栏会话或 Worker 行尾状态标签。
    pub fn sidebar_status_tag(self, kind: &str, elapsed: Option<&str>) -> String {
        match (self, kind) {
            (Self::Zh, "waiting") => "待审".into(),
            (Self::Semantic, "waiting") => "Ask".into(),
            (Self::Zh, "running") => elapsed.unwrap_or("运行").into(),
            (Self::Semantic, "running") => elapsed.unwrap_or("Run").into(),
            (Self::Zh, "error_closed") => "异常".into(),
            (Self::Semantic, "error_closed") => "Err".into(),
            (Self::Zh, "error") => "报错".into(),
            (Self::Semantic, "error") => "Fail".into(),
            (Self::Zh, "closed") => elapsed.unwrap_or("已关").into(),
            (Self::Semantic, "closed") => elapsed.unwrap_or("Closed").into(),
            (Self::Zh, "done") => elapsed
                .map(|t| format!("完 {t}"))
                .unwrap_or_else(|| "已完成".into()),
            (Self::Semantic, "done") => elapsed
                .map(|t| format!("Done {t}"))
                .unwrap_or_else(|| "Done".into()),
            (Self::Zh, "idle") => elapsed.unwrap_or("空闲").into(),
            (Self::Semantic, "idle") => elapsed.unwrap_or("Idle").into(),
            (Self::Zh, "inactive") => "未激活".into(),
            (Self::Semantic, "inactive") => "Off".into(),
            (Self::Zh, "empty") => "空".into(),
            (Self::Semantic, "empty") => "Empty".into(),
            _ => String::new(),
        }
    }

    /// 返回侧边栏 Workers 超限省略提示。
    pub fn sidebar_more_workers(self, more: usize) -> String {
        match self {
            Self::Zh => format!("  +{more} 更多 Worker"),
            Self::Semantic => format!("  +{more} more workers"),
        }
    }

    /// 返回侧边栏纵向溢出时的滚轮浏览提示。
    pub fn sidebar_scroll_hint(self, above: usize, below: usize) -> String {
        match (self, above > 0, below > 0) {
            (Self::Zh, true, true) => format!("  ↑{above} · ↓{below} 滚轮浏览"),
            (Self::Zh, false, true) => format!("  ↓ 还有 {below} 行（滚轮浏览）"),
            (Self::Zh, true, false) => format!("  ↑ 顶部还有 {above} 行"),
            (Self::Semantic, true, true) => format!("  ↑{above} · ↓{below} scroll"),
            (Self::Semantic, false, true) => format!("  ↓ {below} more (scroll)"),
            (Self::Semantic, true, false) => format!("  ↑ {above} above"),
            _ => String::new(),
        }
    }
}
