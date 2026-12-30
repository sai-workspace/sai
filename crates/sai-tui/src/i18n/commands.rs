//! 【TUI】【命令与帮助双语清单】提供中英文双语本地斜杠命令补全菜单与 `/help` 快捷键帮助条目。

use super::{UiLang, is_en};

/// 中文模式本地斜杠命令注册表。
pub const LOCAL_COMMANDS_ZH: &[(&str, &str)] = &[
    ("connect", "接入模型供应商并自动拉取模型与上下文/思考变体"),
    (
        "acp",
        "切换主后端或配置 ACP 入口/启动命令 (/acp [builtin|agy|codex|claude|config])",
    ),
    (
        "acp-config",
        "打开 ACP 配置面板（配置入口命令、启动命令、自定义后端与默认启动后端）",
    ),
    (
        "worker",
        "会话与 Worker 双向转换 (/worker attach ... | /worker detach [target])",
    ),
    (
        "goal",
        "长程自主目标管理 (/goal <目标> [--budget 500k] [--max-turns 12])",
    ),
    (
        "persistent",
        "持续模式：自动为新任务建立目标 (/persistent [on|off|status])",
    ),
    (
        "bots",
        "打开 Personal Agent 管理中心或直接切入对话 (/bots | /bot <id>|off)",
    ),
    (
        "inbox",
        "打开全局 Needs You 异步审批、提问与只读巡检建议收件箱",
    ),
    (
        "schedule",
        "查看全机 Up Next 自动化、巡检与记忆整理计划队列",
    ),
    (
        "btw",
        "发起零污染主上下文、不打断运行中回合的旁路追问 (/btw [问题])",
    ),
    (
        "bg-tools",
        "将当前内置主会话中可移交的工具全部转入后台 (Alt+B)",
    ),
    (
        "model",
        "切换模型（自动联动配置思考等级；内置内核同步配置上下文窗口）",
    ),
    ("effort", "切换思考等级 (low/medium/high/xhigh)"),
    ("predict", "选择输入预测模型或关闭预测 · Tab 接受灰字建议"),
    (
        "context",
        "查看明细 (/context info) 或设置上下文上限 (200k/自定义/max)",
    ),
    (
        "title",
        "配置会话自动命名开关与独立标题模型 (/title [on|off|model|status|reset])",
    ),
    (
        "rename",
        "手动修改当前会话标题或用标题模型重起 (/rename [新标题|--auto])",
    ),
    (
        "export-request",
        "导出内置模型最近一次请求的 JSON（/export-request [文件路径]）",
    ),
    (
        "system-prompt",
        "在全屏离屏阅读器中查看当前系统提示词与工具定义",
    ),
    (
        "prompt-config",
        "配置内置提示词（外部 AGENTS.md / xxx.md 路径与开头内置系统提示词，别名 /prompt）",
    ),
    (
        "tree",
        "打开交互式会话分支树视图或直接跳转分支 (/tree [节点ID前缀|root])",
    ),
    (
        "skills",
        "打开 Skills 交互管理视图或执行子命令 (/skills [list|show|set|reset|default|reload])",
    ),
    (
        "memory",
        "打开跨会话 Memory 交互管理视图或执行子命令 (/memory [list|show|search|add|append|delete|dir])",
    ),
    (
        "jev",
        "打开 Jev System One 交互配置视图或执行子命令 (/jev [status|routing on/off|audit on/off])",
    ),
    (
        "codemode",
        "打开 Code Mode 持久 JS 沙箱配置视图或切换模式 (/codemode [ui|status|off|on|only])",
    ),
    (
        "shell",
        "查看或设置内置 Agent 与 Ctrl+/ 的 Shell (/shell [agent|terminal] [程序名或路径|default])",
    ),
    (
        "web",
        "打开 Web 网络搜索配置视图或执行子命令 (/web [ui|status|provider <id>|fetch <id>])",
    ),
    (
        "perm",
        "切换执行权限模式 (default/accept-edits/yolo/plan，兼容 /mode)",
    ),
    ("yolo", "开启 / 关闭 YOLO 全自动免审批执行模式"),
    ("plan", "开启 / 关闭 Plan 只读规划模式"),
    ("queue", "切换排队等待 / 即时插话模式或管理待发队列"),
    ("resume", "浏览并恢复历史会话"),
    ("sessions", "管理并删除历史会话"),
    ("new", "开启新会话"),
    ("clear", "清空并开启新会话"),
    ("image", "粘贴剪贴板图片或附加本地图片路径 (/image [路径])"),
    (
        "theme",
        "切换配色主题（支持 /theme reload | export [名] | dir）",
    ),
    (
        "lang",
        "切换中英文界面与工具标签 (zh 中文 / en English / toggle)",
    ),
    (
        "thought",
        "配置思考展示形态 (compact 单行收起 / preview 3行预览 / expanded 展开)",
    ),
    (
        "todos",
        "切换待办 Todos 默认单行收起或展开 (compact / expand / toggle)",
    ),
    ("wechat", "配置微信接入（扫码登录 / 开关守护 / 查看状态）"),
    ("bg", "切换铺底色 / 透明继承终端背景"),
    ("sidebar", "显示 / 隐藏右侧边栏 (Ctrl+B)"),
    ("width", "切换显示宽度（较窄 / 稍宽 / 铺满）"),
    (
        "overview",
        "右侧消息速览，悬停预览、点击跳转 (/overview [on|off])",
    ),
    ("todo", "展开 / 收起待办清单 (Ctrl+T，同 /todos)"),
    (
        "copy",
        "复制回答原文（/copy [n|all]）；或鼠标直接拖拽划词自动复制",
    ),
    ("mouse", "开关鼠标捕获（关闭后可直接终端划词）"),
    ("stats", "查看本机用量统计、模型明细与估算费用"),
    (
        "usage",
        "查看 Codex 或 AGY 账号额度与重置倒计时（支持 /usage refresh | copy | stats，别名 /quota）",
    ),
    ("status", "查看当前会话、模型、上下文与配置状态"),
    ("help", "查看快捷键与命令帮助"),
    ("quit", "退出 sai"),
];

/// 英文模式本地斜杠命令注册表。
pub const LOCAL_COMMANDS_EN: &[(&str, &str)] = &[
    (
        "connect",
        "Connect model provider and auto-fetch models, context & reasoning variants",
    ),
    (
        "acp",
        "Switch primary backend or configure ACP entry/launch (/acp [builtin|agy|codex|claude|config])",
    ),
    (
        "acp-config",
        "Open ACP config panel (entry command, launch command, custom backends & default)",
    ),
    (
        "worker",
        "Convert between session and Worker (/worker attach ... | /worker detach [target])",
    ),
    (
        "goal",
        "Long-running autonomous goal (/goal <objective> [--budget 500k] [--max-turns 12])",
    ),
    (
        "persistent",
        "Turn new tasks into goals (/persistent [on|off|status])",
    ),
    (
        "bots",
        "Open Personal Agent hub or switch active Bot chat (/bots | /bot <id>|off)",
    ),
    (
        "inbox",
        "Open global Needs You queue (approvals, questions & look-around suggestions)",
    ),
    (
        "schedule",
        "Inspect global Up Next automation & look-around schedule queue",
    ),
    (
        "btw",
        "Ask an ephemeral side question without mutating context or interrupting active turns (/btw [question])",
    ),
    (
        "bg-tools",
        "Background all eligible tools in the built-in main session (Alt+B)",
    ),
    (
        "model",
        "Switch model (auto-configures effort & built-in context window)",
    ),
    (
        "predict",
        "Select or disable next input suggestions · Tab to accept",
    ),
    ("effort", "Switch reasoning effort (low/medium/high/xhigh)"),
    (
        "context",
        "Inspect context (/context info) or configure its limit (200k/custom/max)",
    ),
    (
        "title",
        "Configure session auto-naming switch and title model (/title [on|off|model|status|reset])",
    ),
    (
        "rename",
        "Rename current session manually or regenerate via title model (/rename [title|--auto])",
    ),
    (
        "export-request",
        "Export the last built-in model request to JSON (/export-request [file])",
    ),
    (
        "system-prompt",
        "Inspect current system prompt and tool definitions in fullscreen viewer",
    ),
    (
        "prompt-config",
        "Configure built-in prompt (instruction file path & editable opening prompt, alias /prompt)",
    ),
    (
        "tree",
        "Open interactive session branch tree or jump to a node (/tree [prefix|root])",
    ),
    (
        "skills",
        "Open Skills manager or run subcommand (/skills [list|show|set|reset|default|reload])",
    ),
    (
        "memory",
        "Open cross-session Memory manager (/memory [list|show|search|add|append|delete|dir])",
    ),
    (
        "jev",
        "Open Jev System One config panel (/jev [status|routing on/off|audit on/off])",
    ),
    (
        "codemode",
        "Open Code Mode JS sandbox config panel or switch mode (/codemode [ui|status|off|on|only])",
    ),
    (
        "shell",
        "View or set the built-in agent and Ctrl+/ shells (/shell [agent|terminal] [program or path|default])",
    ),
    (
        "web",
        "Open web search provider config panel (/web [ui|status|provider <id>|fetch <id>])",
    ),
    (
        "perm",
        "Switch execution permission mode (default/accept-edits/yolo/plan, alias /mode)",
    ),
    ("yolo", "Toggle YOLO auto-approve execution mode"),
    ("plan", "Toggle Plan read-only planning mode"),
    (
        "queue",
        "Switch Queue / Steer mode or manage queued messages",
    ),
    ("resume", "Browse and resume previous sessions"),
    ("sessions", "Manage and delete previous sessions"),
    ("new", "Start a new session"),
    ("clear", "Clear and start a new session"),
    (
        "image",
        "Paste clipboard image or attach local image (/image [path])",
    ),
    (
        "theme",
        "Switch color theme (/theme reload | export [name] | dir)",
    ),
    (
        "lang",
        "Switch UI & tool label language (zh Chinese / en English / toggle)",
    ),
    (
        "thought",
        "Configure thinking display (compact / preview / expanded)",
    ),
    (
        "todos",
        "Configure Todos default display (compact / expand / toggle)",
    ),
    (
        "wechat",
        "Configure WeChat bridge (QR login / toggle daemon / status)",
    ),
    (
        "bg",
        "Toggle opaque background / transparent terminal background",
    ),
    ("sidebar", "Show / hide right sidebar (Ctrl+B)"),
    ("width", "Change display width (narrow / wide / full)"),
    (
        "overview",
        "Message overview on the right, hover to preview and click to jump (/overview [on|off])",
    ),
    (
        "todo",
        "Expand / collapse Todos bar (Ctrl+T, alias for /todos)",
    ),
    (
        "copy",
        "Copy assistant reply (/copy [n|all]); or drag to select and auto-copy",
    ),
    (
        "mouse",
        "Toggle mouse capture (disable for native terminal selection)",
    ),
    (
        "stats",
        "View local usage statistics, models and estimated cost",
    ),
    (
        "usage",
        "Inspect Codex or AGY account quota and reset countdown (/usage [refresh|copy|stats], alias /quota)",
    ),
    (
        "status",
        "View current session, model, context, and config status",
    ),
    ("help", "View keybindings and slash commands"),
    ("quit", "Quit sai"),
];

/// 返回当前界面语言对应的本地斜杠命令补全清单。
///
/// 参数:
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - `(命令名, 简明说明)` 静态切片
pub const fn local_commands(lang: UiLang) -> &'static [(&'static str, &'static str)] {
    if is_en(lang) {
        LOCAL_COMMANDS_EN
    } else {
        LOCAL_COMMANDS_ZH
    }
}

/// 中文 `/help` 快捷键与命令帮助清单。
const HELP_ROWS_ZH: &[(&str, &str)] = &[
    (
        "/connect [URL] [Key]",
        "接入模型供应商：自动拉取模型、上下文、思考变体并热重载",
    ),
    (
        "/acp [后端|命令]",
        "实时切换主后端（默认 builtin 内置内核 / agy / codex / claude 等）",
    ),
    (
        "/goal [目标|--budget]",
        "长程自主目标模式：空闲自动续跑、预算熔断、edit/pause/resume/clear",
    ),
    (
        "/btw [问题]",
        "发起不污染主历史、不阻塞运行中回合的只读旁路追问浮窗",
    ),
    (
        "/bg-tools · Alt+B (空输入框)",
        "将内置主会话中可移交的工具全部转入后台",
    ),
    (
        "Enter / Shift+Enter",
        "发送消息 / 输入换行（亦支持 Ctrl+J、Alt+Enter）",
    ),
    ("Ctrl+/", "切换对话与本地 Shell，保留草稿和终端会话"),
    (
        "Ctrl+S / ↑(空输入框)",
        "运行中立即并发插话发送（或发出队首） / 撤回排队消息到输入框",
    ),
    (
        "/queue [queue|steer]",
        "切换生成期消息策略（排队等待 / 即时插话）或管理待发队列",
    ),
    (
        "Ctrl+A / Ctrl+E",
        "光标移至输入框最开头 / 最末尾（Home/End 移至当前行首尾）",
    ),
    ("Ctrl+H", "搜索当前会话的输入历史，回车填入输入框，Esc 取消"),
    (
        "Ctrl+G (Alt+G)",
        "用 $EDITOR / notepad.exe 打开输入框正文，保存退出后替换",
    ),
    (
        "Ctrl+V / Alt+V / 拖拽",
        "粘贴截图/图片或大段文本（自动折叠为原子块，退格一键删除）",
    ),
    ("/image [路径]", "手动粘贴剪贴板图片或附加指定本地图片"),
    (
        "Shift + Tab / /yolo",
        "循环切换执行模式 (default / accept-edits / yolo / plan) 或一键开关 YOLO",
    ),
    ("Ctrl + B", "显示 / 隐藏右侧边栏"),
    (
        "Ctrl + T / /todos",
        "展开 / 收起待办 Todos（/todos [compact|expand] 默认单行）",
    ),
    (
        "/thought [compact|preview]",
        "配置思考展示形态：单行收起 / 末尾 3 行预览 / 展开全部",
    ),
    ("Ctrl + O", "展开 / 折叠全部思考过程与长 Diff / 工具详情"),
    ("PgUp / PgDn / 滚轮", "滚动对话内容；End 回到底部恢复跟随"),
    (
        "Ctrl+C",
        "Bot 页面确认退出；普通会话中断生成或连续按两次退出",
    ),
    ("Esc", "中断当前生成 / 关闭浮层 / 清空输入框"),
    (
        "/model · /effort · /perm",
        "切换模型（自动联动思考等级；内置内核同步配置上下文窗口）",
    ),
    (
        "/context [info|300k|max]",
        "查看上下文明细或设置内置模型的上下文窗口上限",
    ),
    (
        "/title · /rename",
        "配置会话自动命名与独立标题模型，或手动/自动重起当前会话标题",
    ),
    (
        "/predict [auto|off|on|model]",
        "设置内置会话的输入预测模型，Tab 接受，Esc 收起",
    ),
    (
        "/prompt-config · /prompt",
        "配置内置提示词（外部指令文件路径与可编辑开头系统提示词，共享落盘热重载）",
    ),
    (
        "/codemode [off|on|only]",
        "打开 Code Mode 持久 QuickJS 沙箱配置页或切换工具暴露模式",
    ),
    (
        "/resume · /sessions · /new",
        "搜索恢复会话，或用 /sessions 管理并删除历史会话（Tab 切换范围）",
    ),
    (
        "/theme · /bg",
        "13 套内置配色 + 自定义 JSON (/theme export|reload|dir) / 透明背景（独立开关）",
    ),
    (
        "/lang [zh|en|toggle]",
        "切换中英文界面与工具标签（中文 / English）",
    ),
    (
        "/wechat [on|off|login]",
        "微信扫码接入、开关异步守护与状态查询（发图暂存，/end 提交）",
    ),
    (
        "/export-request [文件路径]",
        "导出最近一次模型请求（含会话内容，不覆盖文件）",
    ),
    (
        "/status · /usage",
        "查看当前会话上下文状态或查询 Codex 或 AGY 账号额度与重置倒计时",
    ),
    (
        "/copy [n|all] · /mouse",
        "复制回答原文 / 开关鼠标捕获；直接左键拖选松手自动复制",
    ),
    (
        "鼠标拖拽 / 点击",
        "左键拖选正文或侧边栏松手即复制（不串栏）；点击展开或开链接",
    ),
];

/// 英文 `/help` 快捷键与命令帮助清单。
const HELP_ROWS_EN: &[(&str, &str)] = &[
    (
        "/connect [URL] [Key]",
        "Connect provider: auto-fetch models, context, effort variants & hot-reload",
    ),
    (
        "/acp [backend|cmd]",
        "Switch primary backend live (builtin / agy / codex / claude / custom)",
    ),
    (
        "/goal [objective|--budget]",
        "Autonomous goal mode: auto-continue on idle, budget cap, edit/pause/resume/clear",
    ),
    (
        "/btw [question]",
        "Ask a read-only ephemeral side question in a floating overlay without mutating history",
    ),
    (
        "/bg-tools · Alt+B (empty input)",
        "Background all eligible tools in the built-in main session",
    ),
    (
        "Enter / Shift+Enter",
        "Send message / insert newline (also Ctrl+J, Alt+Enter)",
    ),
    (
        "Ctrl+/",
        "Switch between chat and the local shell, keeping both open",
    ),
    (
        "Ctrl+S / ↑(empty input)",
        "Steer immediately while busy (or flush queue head) / recall queued message",
    ),
    (
        "/queue [queue|steer]",
        "Switch busy send strategy (Queue / Steer) or manage queued messages",
    ),
    (
        "Ctrl+A / Ctrl+E",
        "Move cursor to start / end of input (Home/End for current line)",
    ),
    (
        "Ctrl+H",
        "Search input history, Enter to edit, Esc to cancel",
    ),
    (
        "Ctrl+G (Alt+G)",
        "Open input text in $EDITOR / notepad.exe; save & quit to apply",
    ),
    (
        "Ctrl+V / Alt+V / Drop",
        "Paste image/screenshot or large text (atomic block; Backspace removes all)",
    ),
    (
        "/image [path]",
        "Paste clipboard image or attach a local image file",
    ),
    (
        "Shift + Tab / /yolo",
        "Cycle execution mode (default / accept-edits / yolo / plan) or toggle YOLO",
    ),
    ("Ctrl + B", "Show / hide right sidebar"),
    (
        "Ctrl + T / /todos",
        "Expand / collapse Todos bar (/todos [compact|expand])",
    ),
    (
        "/thought [compact|preview]",
        "Configure thinking display: single-line / 3-line preview / expanded",
    ),
    (
        "Ctrl + O",
        "Expand / collapse all thinking blocks, long diffs, and tool details",
    ),
    (
        "PgUp / PgDn / Wheel",
        "Scroll transcript; End jumps to bottom and resumes auto-follow",
    ),
    (
        "Ctrl+C",
        "Bot view: confirm exit. Chat: interrupt or press twice to quit",
    ),
    ("Esc", "Cancel generation / close overlay / clear input"),
    (
        "/model · /effort · /perm",
        "Switch model (auto-configures effort & built-in context window)",
    ),
    (
        "/context [info|300k|max]",
        "Inspect context contents or configure the built-in model window limit",
    ),
    (
        "/title · /rename",
        "Configure session auto-naming and title model, or rename/regenerate title",
    ),
    (
        "/predict [auto|off|on|model]",
        "Choose a suggestion model for built-in chat. Tab accepts, Esc dismisses.",
    ),
    (
        "/prompt-config · /prompt",
        "Configure built-in prompt (instruction file path & editable opening system prompt)",
    ),
    (
        "/codemode [off|on|only]",
        "Open Code Mode persistent QuickJS sandbox config or switch tool mode",
    ),
    (
        "/resume · /sessions · /new",
        "Search & resume sessions, or manage and delete history with /sessions (Tab switches scope)",
    ),
    (
        "/theme · /bg",
        "13 built-in themes + custom JSON (/theme export|reload|dir) / transparent bg (separate option)",
    ),
    (
        "/lang [zh|en|toggle]",
        "Switch UI & tool label language (Chinese / English)",
    ),
    (
        "/wechat [on|off|login]",
        "WeChat QR login, toggle async bridge daemon, and inspect status",
    ),
    (
        "/export-request [file]",
        "Export the last request (contains conversation data; never overwrites files)",
    ),
    (
        "/status · /usage",
        "Inspect session context status or check Codex or AGY account quota",
    ),
    (
        "/copy [n|all] · /mouse",
        "Copy reply text / toggle mouse capture; drag-select auto-copies",
    ),
    (
        "Mouse Drag / Click",
        "Drag body or sidebar to copy cleanly; click cards/links to expand or open",
    ),
];

/// 返回当前界面语言对应的 `/help` 帮助列表。
///
/// 参数:
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - `(命令/快捷键, 说明)` 静态切片
pub const fn help_rows(lang: UiLang) -> &'static [(&'static str, &'static str)] {
    if is_en(lang) {
        HELP_ROWS_EN
    } else {
        HELP_ROWS_ZH
    }
}
