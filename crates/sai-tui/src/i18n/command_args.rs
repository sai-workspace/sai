//! 【TUI】【斜杠子命令与分类双语清单】提供命令别名映射、分类标签以及各命令固定子命令/参数
//! 的中英文说明与尾随空格元数据，确保补全菜单与实际命令处理器口径完全一致。

use crate::acp::SlashCommandInfo;

use super::command_args_extra::{OVERVIEW_ARGS, RENAME_ARGS, TITLE_ARGS, WIDTH_ARGS};
use super::{UiLang, is_en, t};

/// 单个斜杠子命令或固定参数的补全规格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashArgSpec {
    /// 不含主命令名的参数文本（如 `"pause"`、`"routing on"`、`"show"`）
    pub args: &'static str,
    /// 中文简明说明
    pub desc_zh: &'static str,
    /// 英文简明说明
    pub desc_en: &'static str,
    /// 补全采纳后是否自动附加尾随空格，等待用户继续输入后续参数
    pub needs_trailing_space: bool,
}

impl SlashArgSpec {
    /// 构造无需后续参数的完整子命令规格。
    pub(super) const fn leaf(
        args: &'static str,
        desc_zh: &'static str,
        desc_en: &'static str,
    ) -> Self {
        Self {
            args,
            desc_zh,
            desc_en,
            needs_trailing_space: false,
        }
    }

    /// 构造仍需继续键入后续参数的子命令规格（补全后自动追加尾随空格）。
    const fn takes_arg(args: &'static str, desc_zh: &'static str, desc_en: &'static str) -> Self {
        Self {
            args,
            desc_zh,
            desc_en,
            needs_trailing_space: true,
        }
    }

    /// 按当前界面语言返回子命令说明。
    ///
    /// 参数:
    /// - `lang`: 当前界面语言风格
    ///
    /// 返回:
    /// - 本地化后的说明文案
    pub const fn description(self, lang: UiLang) -> &'static str {
        if is_en(lang) {
            self.desc_en
        } else {
            self.desc_zh
        }
    }
}

/// 命令处理器实际认可但未重复列在主菜单中的常用命令别名。
const KNOWN_COMMAND_ALIASES: &[&str] = &[
    "exit",
    "q",
    "ctx",
    "title-config",
    "auto-title",
    "sysprompt",
    "prompt",
    "memories",
    "code-mode",
    "img",
    "paste",
    "language",
    "thinking",
    "tasks",
    "wx",
    "quota",
];

const ACP_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf("builtin", "切换到内置内核", "Switch to built-in kernel"),
    SlashArgSpec::leaf("agy", "切换到 agy ACP 后端", "Switch to agy ACP backend"),
    SlashArgSpec::leaf(
        "codex",
        "切换到 codex ACP 后端",
        "Switch to codex ACP backend",
    ),
    SlashArgSpec::leaf(
        "claude",
        "切换到 claude ACP 后端",
        "Switch to claude ACP backend",
    ),
    SlashArgSpec::leaf("config", "打开 ACP 配置面板", "Open ACP config panel"),
    SlashArgSpec::takes_arg(
        "config default",
        "查看或设置默认启动后端",
        "Show or set default startup backend",
    ),
    SlashArgSpec::leaf("config reset", "重置 ACP 配置", "Reset ACP configuration"),
];

const ACP_CONFIG_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::takes_arg(
        "default",
        "查看或设置默认启动后端",
        "Show or set default startup backend",
    ),
    SlashArgSpec::leaf("reset", "重置 ACP 配置", "Reset ACP configuration"),
];

const WORKER_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "list",
        "列出当前 Worker 会话",
        "List active Worker sessions",
    ),
    SlashArgSpec::takes_arg(
        "attach",
        "将指定会话纳管为 Worker",
        "Attach a session as a Worker",
    ),
    SlashArgSpec::takes_arg(
        "detach",
        "将 Worker 脱离为独立会话",
        "Detach a Worker into a standalone session",
    ),
    SlashArgSpec::leaf("help", "查看 /worker 完整用法", "Show full /worker usage"),
];

const GOAL_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "edit",
        "编辑或新建长程自主目标",
        "Edit or create autonomous goal",
    ),
    SlashArgSpec::leaf("pause", "暂停当前目标", "Pause the current goal"),
    SlashArgSpec::leaf(
        "resume",
        "恢复当前目标并继续推进",
        "Resume the current goal",
    ),
    SlashArgSpec::leaf("clear", "清除当前目标", "Clear the current goal"),
];

const CONTEXT_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "200k",
        "将上下文窗口上限设为 200k",
        "Set context window cap to 200k",
    ),
    SlashArgSpec::leaf(
        "300k",
        "将上下文窗口上限设为 300k",
        "Set context window cap to 300k",
    ),
    SlashArgSpec::leaf(
        "400k",
        "将上下文窗口上限设为 400k",
        "Set context window cap to 400k",
    ),
    SlashArgSpec::leaf(
        "500k",
        "将上下文窗口上限设为 500k",
        "Set context window cap to 500k",
    ),
    SlashArgSpec::leaf(
        "max",
        "恢复模型最大上下文容量",
        "Restore model maximum context window",
    ),
    SlashArgSpec::leaf(
        "info",
        "查看上下文用量与分类明细",
        "Inspect context usage and contents",
    ),
];

const PROMPT_CONFIG_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::takes_arg(
        "file",
        "设置外部指令文件路径（如 AGENTS.md）",
        "Set external instruction file path",
    ),
    SlashArgSpec::leaf(
        "file clear",
        "清空外部指令文件路径",
        "Clear external instruction file path",
    ),
    SlashArgSpec::leaf(
        "reset",
        "恢复默认内置开头系统提示词",
        "Restore default opening system prompt",
    ),
    SlashArgSpec::leaf(
        "reset all",
        "同时重置外部指令文件与开头提示词",
        "Reset both instruction file and opening prompt",
    ),
];

const TREE_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "ui",
        "打开全屏交互分支树视图",
        "Open interactive branch tree view",
    ),
    SlashArgSpec::leaf("root", "跳转到会话根节点", "Jump to session root node"),
];

const SKILLS_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf("ui", "打开 Skills 全屏管理视图", "Open Skills manager UI"),
    SlashArgSpec::leaf(
        "list",
        "列出全部 Skills 暴露策略",
        "List all Skills exposure policies",
    ),
    SlashArgSpec::takes_arg("show", "查看指定 Skill 正文", "Show a Skill body"),
    SlashArgSpec::takes_arg(
        "set",
        "设置单个 Skill 暴露档位",
        "Set a Skill exposure override",
    ),
    SlashArgSpec::takes_arg(
        "reset",
        "重置单个 Skill 为默认档位",
        "Reset a Skill exposure override",
    ),
    SlashArgSpec::takes_arg(
        "default builtin",
        "设置内置技能默认暴露档位",
        "Set default exposure for built-in skills",
    ),
    SlashArgSpec::takes_arg(
        "default external",
        "设置外部技能默认暴露档位",
        "Set default exposure for external skills",
    ),
    SlashArgSpec::leaf(
        "reload",
        "重载 Skills 目录与暴露配置",
        "Reload Skills catalog and policy",
    ),
];

const MEMORY_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "ui",
        "打开跨会话 Memory 管理视图",
        "Open cross-session Memory UI",
    ),
    SlashArgSpec::leaf(
        "list",
        "列出全部跨会话记忆条目",
        "List all cross-session memories",
    ),
    SlashArgSpec::takes_arg("show", "查看指定记忆正文", "Read a memory entry"),
    SlashArgSpec::takes_arg(
        "search",
        "按关键词检索跨会话记忆",
        "Search memories by keyword",
    ),
    SlashArgSpec::takes_arg(
        "add",
        "新建或覆盖一条跨会话记忆",
        "Create or overwrite a memory",
    ),
    SlashArgSpec::takes_arg("append", "向指定记忆追加正文", "Append content to a memory"),
    SlashArgSpec::takes_arg("delete", "删除指定跨会话记忆", "Delete a memory entry"),
    SlashArgSpec::leaf(
        "dir",
        "查看并复制记忆存储目录",
        "Show and copy memories folder path",
    ),
];

const JEV_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf("ui", "打开 Jev 交互配置视图", "Open Jev config UI"),
    SlashArgSpec::leaf(
        "status",
        "查看接入状态与路由/审计开关",
        "Show connection and switches",
    ),
    SlashArgSpec::leaf(
        "routing on",
        "开启工具与 Skills 语义路由",
        "Enable tool and skill routing",
    ),
    SlashArgSpec::leaf(
        "routing off",
        "关闭工具与 Skills 语义路由",
        "Disable tool and skill routing",
    ),
    SlashArgSpec::leaf(
        "audit on",
        "开启 Jev 权限自动审计",
        "Enable Jev permission audit",
    ),
    SlashArgSpec::leaf(
        "audit off",
        "关闭 Jev 权限自动审计",
        "Disable Jev permission audit",
    ),
];

const WEB_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "ui",
        "打开 Web 网络搜索配置视图",
        "Open web search config UI",
    ),
    SlashArgSpec::leaf(
        "status",
        "查看默认搜索/抓取供应商与密钥状态",
        "Show provider and key status",
    ),
    SlashArgSpec::takes_arg(
        "provider",
        "切换默认搜索供应商（如 deepseek / keenable）",
        "Switch default search provider",
    ),
    SlashArgSpec::takes_arg(
        "fetch",
        "切换默认抓取供应商（如 deepseek / keenable / direct_http）",
        "Switch default fetch provider",
    ),
];

const MODE_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "default",
        "默认模式：修改文件与执行命令前请求确认",
        "Default: ask before edits and commands",
    ),
    SlashArgSpec::leaf(
        "accept-edits",
        "自动放行编辑，执行命令仍需确认",
        "Auto-approve edits; ask before commands",
    ),
    SlashArgSpec::leaf("yolo", "全自动免审批模式", "Full auto-approve mode"),
    SlashArgSpec::leaf(
        "plan",
        "只读规划模式，禁止写入变更",
        "Read-only planning mode",
    ),
];

const YOLO_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "on",
        "开启 YOLO 全自动免审批模式",
        "Enable YOLO auto-approve mode",
    ),
    SlashArgSpec::leaf(
        "off",
        "关闭 YOLO 并恢复默认模式",
        "Disable YOLO and return to default",
    ),
    SlashArgSpec::leaf("toggle", "切换 YOLO 模式开关", "Toggle YOLO mode"),
];

const PLAN_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf("on", "开启 Plan 只读规划模式", "Enable Plan read-only mode"),
    SlashArgSpec::leaf(
        "off",
        "关闭 Plan 并恢复默认模式",
        "Disable Plan and return to default",
    ),
    SlashArgSpec::leaf(
        "toggle",
        "切换 Plan 只读规划模式",
        "Toggle Plan read-only mode",
    ),
];

const QUEUE_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf("queue", "生成期新消息排队等待", "Queue messages while busy"),
    SlashArgSpec::leaf(
        "steer",
        "生成期新消息即时插话发送",
        "Steer immediately while busy",
    ),
    SlashArgSpec::leaf(
        "toggle",
        "切换排队等待 / 即时插话模式",
        "Toggle Queue / Steer mode",
    ),
    SlashArgSpec::leaf(
        "send",
        "立即发送队首待发消息",
        "Send queued head message now",
    ),
    SlashArgSpec::leaf(
        "pop",
        "撤回队尾消息回输入框",
        "Recall last queued message to input",
    ),
    SlashArgSpec::leaf("clear", "清空全部待发队列消息", "Clear all queued messages"),
];

const THEME_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "reload",
        "重载自定义 JSON 主题",
        "Reload custom JSON themes",
    ),
    SlashArgSpec::leaf(
        "export",
        "导出当前主题为 JSON 模板",
        "Export current theme JSON template",
    ),
    SlashArgSpec::leaf(
        "dir",
        "查看并复制自定义主题目录",
        "Show and copy custom themes folder",
    ),
];

const LANG_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "zh",
        "切换为中文界面与语义工具标签",
        "Switch to Chinese UI and tool labels",
    ),
    SlashArgSpec::leaf(
        "en",
        "切换为英文界面与语义工具标签",
        "Switch to English UI and tool labels",
    ),
    SlashArgSpec::leaf(
        "toggle",
        "在中英文界面之间切换",
        "Toggle between Chinese and English UI",
    ),
];

const THOUGHT_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "compact",
        "思考块默认单行收起",
        "Collapse thinking to single line",
    ),
    SlashArgSpec::leaf(
        "preview",
        "思考块显示末尾 3 行预览",
        "Show 3-line thinking preview",
    ),
    SlashArgSpec::leaf("expanded", "展开全部思考过程", "Expand all thinking blocks"),
    SlashArgSpec::leaf(
        "toggle",
        "切换单行收起与 3 行预览",
        "Toggle compact vs 3-line preview",
    ),
];

const TODOS_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "compact",
        "待办清单默认单行收起",
        "Collapse Todos bar to single line",
    ),
    SlashArgSpec::leaf(
        "expand",
        "待办清单默认展开展示",
        "Expand Todos list by default",
    ),
    SlashArgSpec::leaf(
        "toggle",
        "切换待办清单收起与展开",
        "Toggle Todos compact vs expanded",
    ),
];

const WECHAT_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "on",
        "开启当前会话微信守护接入",
        "Enable WeChat bridge for session",
    ),
    SlashArgSpec::leaf(
        "off",
        "关闭当前会话微信守护接入",
        "Disable WeChat bridge for session",
    ),
    SlashArgSpec::leaf("toggle", "切换当前会话微信接入开关", "Toggle WeChat bridge"),
    SlashArgSpec::leaf(
        "auto on",
        "启动默认自动开启微信接入",
        "Auto-start WeChat bridge on launch",
    ),
    SlashArgSpec::leaf(
        "auto off",
        "启动不自动开启微信接入",
        "Disable WeChat bridge auto-start",
    ),
    SlashArgSpec::leaf(
        "login",
        "打开微信扫码登录弹窗",
        "Open WeChat QR login modal",
    ),
    SlashArgSpec::leaf(
        "status",
        "查看微信接入与自动启动状态",
        "Show WeChat bridge status",
    ),
    SlashArgSpec::leaf("logout", "退出当前微信登录态", "Disconnect WeChat login"),
];

const COPY_ARGS: &[SlashArgSpec] = &[SlashArgSpec::leaf(
    "all",
    "复制当前会话完整对话记录",
    "Copy full conversation markdown",
)];

const SHELL_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf("status", "查看两项 Shell 设置", "Show both shell settings"),
    SlashArgSpec::takes_arg(
        "agent",
        "内置 Agent 的 Shell 或 default",
        "Built-in agent shell or default",
    ),
    SlashArgSpec::takes_arg(
        "terminal",
        "Ctrl+/ 的 Shell 或 default",
        "Ctrl+/ shell or default",
    ),
];

const CODEMODE_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "ui",
        "打开 Code Mode 交互配置视图",
        "Open Code Mode config UI",
    ),
    SlashArgSpec::leaf(
        "status",
        "查看当前 Code Mode 与工具暴露状态",
        "Show Code Mode status",
    ),
    SlashArgSpec::leaf("off", "切回直通模式 (Direct)", "Switch to Direct mode"),
    SlashArgSpec::leaf("on", "启用 Code Mode 与直通并存", "Enable mixed Code Mode"),
    SlashArgSpec::leaf(
        "only",
        "仅通过 JS Cell 编排调用工具",
        "Switch to Code Mode Only",
    ),
];

const USAGE_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf("stats", "查看本机用量统计", "View local usage statistics"),
    SlashArgSpec::leaf(
        "refresh",
        "忽略缓存重新查询当前账号额度",
        "Refresh account quota without using the cache",
    ),
    SlashArgSpec::leaf(
        "copy",
        "复制当前额度摘要到剪贴板",
        "Copy quota summary to clipboard",
    ),
];

/// 将命令别名归一化为规范命令名（不含前导 `/`）。
///
/// 参数:
/// - `cmd_lower`: 已转小写且不含 `/` 的命令名
///
/// 返回:
/// - 归一化后的规范命令名
pub fn canonical_command_name(cmd_lower: &str) -> &str {
    match cmd_lower {
        "ctx" => "context",
        "title-config" | "auto-title" => "title",
        "prompt" => "prompt-config",
        "sysprompt" => "system-prompt",
        "memories" => "memory",
        "code-mode" => "codemode",
        "websearch" | "web-search" => "web",
        "wx" => "wechat",
        "todo" | "tasks" => "todos",
        "thinking" => "thought",
        "language" => "lang",
        "img" | "paste" => "image",
        "quota" => "usage",
        "exit" | "q" => "quit",
        other => other,
    }
}

/// 返回指定命令支持的固定子命令/参数清单（支持命令别名）。
///
/// 参数:
/// - `cmd`: 不含 `/` 的命令名或别名（大小写不敏感）
///
/// 返回:
/// - 对应的静态 `SlashArgSpec` 切片，无固定子命令时返回空切片
pub fn command_subcommands(cmd: &str) -> &'static [SlashArgSpec] {
    let lower = cmd.to_ascii_lowercase();
    match canonical_command_name(&lower) {
        "acp" => ACP_ARGS,
        "acp-config" => ACP_CONFIG_ARGS,
        "worker" => WORKER_ARGS,
        "goal" => GOAL_ARGS,
        "context" => CONTEXT_ARGS,
        "prompt-config" => PROMPT_CONFIG_ARGS,
        "tree" => TREE_ARGS,
        "skills" => SKILLS_ARGS,
        "memory" => MEMORY_ARGS,
        "jev" => JEV_ARGS,
        "web" => WEB_ARGS,
        "mode" => MODE_ARGS,
        "yolo" => YOLO_ARGS,
        "plan" => PLAN_ARGS,
        "queue" => QUEUE_ARGS,
        "theme" => THEME_ARGS,
        "lang" => LANG_ARGS,
        "thought" => THOUGHT_ARGS,
        "todos" => TODOS_ARGS,
        "wechat" => WECHAT_ARGS,
        "overview" => OVERVIEW_ARGS,
        "width" => WIDTH_ARGS,
        "copy" => COPY_ARGS,
        "codemode" => CODEMODE_ARGS,
        "shell" => SHELL_ARGS,
        "usage" => USAGE_ARGS,
        "title" => TITLE_ARGS,
        "rename" => RENAME_ARGS,
        _ => &[],
    }
}

/// 判断命令是否拥有固定子命令清单（决定基础命令补全后是否自动追加尾随空格）。
///
/// 参数:
/// - `cmd`: 不含 `/` 的命令名或别名
///
/// 返回:
/// - 存在子命令候选时返回 `true`
pub fn command_has_subcommands(cmd: &str) -> bool {
    !command_subcommands(cmd).is_empty()
}

/// 判断给定命令名是否属于已知本地命令、别名或后端广播命令。
///
/// 参数:
/// - `cmd_lower`: 已转小写且不含 `/` 的命令名
/// - `local_cmds`: 本地命令注册表
/// - `remote_cmds`: ACP 后端广播命令列表
///
/// 返回:
/// - 命中任一有效基础命令时返回 `true`
pub fn is_known_command(
    cmd_lower: &str,
    local_cmds: &[(&str, &str)],
    remote_cmds: &[SlashCommandInfo],
) -> bool {
    if cmd_lower.is_empty() {
        return false;
    }
    local_cmds
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case(cmd_lower))
        || KNOWN_COMMAND_ALIASES
            .iter()
            .any(|alias| alias.eq_ignore_ascii_case(cmd_lower))
        || remote_cmds
            .iter()
            .any(|cmd| cmd.name.eq_ignore_ascii_case(cmd_lower))
}

/// 返回斜杠命令的紧凑双语分类标签（参考旧版 `sai` 命令面板分类）。
///
/// 参数:
/// - `cmd`: 不含 `/` 的命令名
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - 命中内置/内核分类时返回短分类标签，未知远端命令返回 `None`
pub fn command_category_badge(cmd: &str, lang: UiLang) -> Option<&'static str> {
    let lower = cmd.to_ascii_lowercase();
    let label = match canonical_command_name(&lower) {
        "new" | "clear" | "resume" | "tree" | "compact" | "fork" | "session" | "rename" => {
            t(lang, "会话", "session")
        }
        "connect" | "acp" | "model" | "effort" | "title" => t(lang, "模型", "model"),
        "mode" | "yolo" | "plan" | "queue" | "codemode" | "tools" => t(lang, "模式", "mode"),
        "worker" | "goal" | "skills" | "memory" | "bg-tools" => t(lang, "任务", "agent"),
        "context" | "system-prompt" | "image" | "theme" | "lang" | "thought" | "todos" | "bg"
        | "sidebar" | "width" | "overview" | "copy" => t(lang, "视图", "view"),
        "acp-config" | "prompt-config" | "jev" | "web" | "wechat" | "mouse" | "usage" | "stats"
        | "status" | "help" | "quit" | "export-request" | "shell" => t(lang, "系统", "system"),
        _ => return None,
    };
    Some(label)
}

/// 返回子命令/参数候选行的双语分类标签。
///
/// 参数:
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - 中文 `"参数"` 或英文 `"arg"`
pub const fn arg_category_badge(lang: UiLang) -> &'static str {
    t(lang, "参数", "arg")
}

/// 枚举所有含子命令规格的规范命令名（供国际化单测全覆盖校验）。
#[cfg(test)]
pub const ALL_SUBCOMMAND_OWNERS: &[&str] = &[
    "acp",
    "acp-config",
    "worker",
    "goal",
    "context",
    "prompt-config",
    "tree",
    "skills",
    "memory",
    "jev",
    "web",
    "mode",
    "yolo",
    "plan",
    "queue",
    "theme",
    "lang",
    "thought",
    "todos",
    "wechat",
    "copy",
    "codemode",
    "shell",
    "usage",
    "title",
    "rename",
];
