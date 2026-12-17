//! 【微信接入】【文本对话指令与交互菜单】解析微信端斜杠指令（支持中英文别名），
//! 维护模型/思考等级/执行模式/历史会话/工作区/队列的纯文本编号菜单状态机与路径解析。

use std::path::{Path, PathBuf};

use crate::acp::PlanItem;
use crate::transcript::short_id;
use crate::ui::overlay::{format_relative_time, same_directory};

pub use super::insights::format_help_card;
use super::ipc::project_name_from_cwd;

/// 历史会话分页展示时每页最大条目数。
pub const RESUME_PAGE_SIZE: usize = 8;

/// 微信端触发的本地会话管理与配置指令（未匹配时原样转发给 ACP）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WechatCommand {
    Help,
    Now,
    Status,
    Model(String),
    Effort(String),
    Mode(String),
    NewSession(String),
    Workspace(String),
    Resume(String),
    Stop,
    Queue(String),
    Todo,
    Tail(usize),
    Diff(String),
    Bg,
    Pending,
    GoalStatus,
    Last(usize),
    Cancel,
}

/// 微信端通用单选菜单条目（用于模型、思考等级与执行模式）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceEntry {
    pub value: String,
    pub name: String,
    pub description: String,
    pub active: bool,
}

/// 微信端历史会话菜单条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeEntry {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub updated_at: String,
    pub same_cwd: bool,
    pub active: bool,
}

/// 微信端工作区候选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceEntry {
    pub path: String,
    pub name: String,
    pub active: bool,
}

/// 微信端当前激活的文本交互菜单状态（等待用户在下一条文本消息中回复序号、关键词或路径）。
#[derive(Debug, Clone)]
pub enum WechatDialog {
    Model {
        items: Vec<ChoiceEntry>,
    },
    Effort {
        items: Vec<ChoiceEntry>,
    },
    Mode {
        items: Vec<ChoiceEntry>,
    },
    Resume {
        items: Vec<ResumeEntry>,
        show_all: bool,
        page: usize,
        filter: String,
    },
    Workspace {
        items: Vec<WorkspaceEntry>,
    },
    Queue,
}

/// 选项匹配结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChoiceMatch<'a> {
    Found(&'a ChoiceEntry),
    Ambiguous(Vec<&'a ChoiceEntry>),
    NotFound,
}

/// 工作区路径解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceResolution {
    Found(String),
    Ambiguous(Vec<WorkspaceEntry>),
    NotFound(String),
}

/// 当前会话状态卡片所需的只读快照。
pub struct StatusSnapshot<'a> {
    pub instance_label: &'a str,
    pub cwd: &'a str,
    pub session_id: Option<&'a str>,
    pub title: Option<&'a str>,
    pub model: &'a str,
    pub effort: &'a str,
    pub mode: &'a str,
    pub activity_label: &'a str,
    pub queue_mode_label: &'a str,
    pub queued_count: usize,
    pub context_used: u64,
    pub context_window: u64,
    pub total_input: u64,
    pub total_output: u64,
    pub total_cached_read: u64,
    pub background_count: usize,
    pub plan_items: &'a [PlanItem],
}

/// 【微信接入】【解析文本指令】仅解析以 `/` 开头的受控指令，确保普通对话文本零误拦截。
///
/// 参数:
/// - `raw`: 微信用户发送的原始文本
///
/// 返回:
/// - 命中受支持指令时返回 `Some(WechatCommand)`，否则返回 `None`
pub fn parse_wechat_command(raw: &str) -> Option<WechatCommand> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix('/')?;
    let mut parts = rest.splitn(2, char::is_whitespace);
    let head = parts.next()?.trim().to_ascii_lowercase();
    let arg = parts.next().unwrap_or("").trim().to_string();

    match head.as_str() {
        "help" | "?" | "帮助" | "菜单" => Some(WechatCommand::Help),
        "now" | "snap" | "概览" | "最新" => Some(WechatCommand::Now),
        "status" | "info" | "状态" => Some(WechatCommand::Status),
        "model" | "models" | "模型" => Some(WechatCommand::Model(arg)),
        "effort" | "think" | "thinking" | "思考" => Some(WechatCommand::Effort(arg)),
        "perm" | "mode" | "modes" | "模式" => Some(WechatCommand::Mode(arg)),
        "new" | "clear" | "新会话" | "新建" => Some(WechatCommand::NewSession(arg)),
        "ws" | "workspace" | "workspaces" | "cd" | "dir" | "工作区" => {
            Some(WechatCommand::Workspace(arg))
        }
        "resume" | "switch" | "history" | "sessions" | "chat" | "会话" | "切换" | "恢复" => {
            Some(WechatCommand::Resume(arg))
        }
        "stop" | "abort" | "interrupt" | "停止" | "中断" => Some(WechatCommand::Stop),
        "queue" | "队列" => Some(WechatCommand::Queue(arg)),
        "todo" | "todos" | "plan" | "tasks" | "任务" => Some(WechatCommand::Todo),
        "tail" | "log" | "logs" | "进度" | "末尾" => {
            let n = arg.parse::<usize>().unwrap_or(8).clamp(1, 20);
            Some(WechatCommand::Tail(n))
        }
        "diff" | "changes" | "改动" => Some(WechatCommand::Diff(arg)),
        "bg" | "workers" | "worker" | "后台" | "进程" => Some(WechatCommand::Bg),
        "pending" | "approval" | "审批" => Some(WechatCommand::Pending),
        "goal" | "目标" if arg.is_empty() => Some(WechatCommand::GoalStatus),
        "last" | "最近" => {
            let n = arg.parse::<usize>().unwrap_or(1).max(1);
            Some(WechatCommand::Last(n))
        }
        "cancel" | "取消" => Some(WechatCommand::Cancel),
        _ => None,
    }
}

/// 判断指令是否属于只读查询命令（在权限卡或提问卡等待期间也可安全执行而不破坏卡片）。
///
/// 参数:
/// - `cmd`: 已解析的微信命令
///
/// 返回:
/// - 属于只读查询时返回 `true`
pub fn is_readonly_command(cmd: &WechatCommand) -> bool {
    matches!(
        cmd,
        WechatCommand::Help
            | WechatCommand::Now
            | WechatCommand::Status
            | WechatCommand::Todo
            | WechatCommand::Tail(_)
            | WechatCommand::Diff(_)
            | WechatCommand::Bg
            | WechatCommand::Pending
            | WechatCommand::GoalStatus
            | WechatCommand::Last(_)
    )
}

/// 判断回复文本是否表示取消当前交互菜单。
///
/// 参数:
/// - `raw`: 用户回复文本
///
/// 返回:
/// - 表示取消返回 `true`
pub fn is_dialog_cancel(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "0" | "q" | "quit" | "cancel" | "/cancel" | "取消" | "退出"
    )
}

/// 在候选项列表中按序号、精确值/名称或唯一子串匹配目标项。
///
/// 参数:
/// - `items`: 候选项切片
/// - `raw`: 用户输入文本
///
/// 返回:
/// - `ChoiceMatch::Found`、`Ambiguous` 或 `NotFound`
pub fn resolve_choice<'a>(items: &'a [ChoiceEntry], raw: &str) -> ChoiceMatch<'a> {
    let needle = raw.trim();
    if needle.is_empty() {
        return ChoiceMatch::NotFound;
    }
    // 1. 优先按 1-based 序号精确匹配
    if let Ok(num) = needle.parse::<usize>()
        && num >= 1
        && num <= items.len()
    {
        return ChoiceMatch::Found(&items[num - 1]);
    }
    // 2. 精确匹配 value 或 name（大小写不敏感）
    if let Some(found) = items
        .iter()
        .find(|i| i.value.eq_ignore_ascii_case(needle) || i.name.eq_ignore_ascii_case(needle))
    {
        return ChoiceMatch::Found(found);
    }
    // 3. 模糊子串匹配（仅唯一命中时直接选中，多命中返回歧义列表）
    let lower = needle.to_ascii_lowercase();
    let matches: Vec<&ChoiceEntry> = items
        .iter()
        .filter(|i| {
            i.value.to_ascii_lowercase().contains(&lower)
                || i.name.to_ascii_lowercase().contains(&lower)
        })
        .collect();
    match matches.as_slice() {
        [only] => ChoiceMatch::Found(only),
        [] => ChoiceMatch::NotFound,
        _ => ChoiceMatch::Ambiguous(matches),
    }
}

/// 【微信接入】【解析工作区路径】支持 `~` 家目录展开、相对路径、绝对路径与已知最近工作区按名匹配。
///
/// 参数:
/// - `raw`: 用户输入的路径、序号或工作区名称
/// - `current_cwd`: 当前会话所在工作目录
/// - `known`: 已知工作区列表（当前目录 + 最近会话目录）
///
/// 返回:
/// - `WorkspaceResolution::Found`、`Ambiguous` 或 `NotFound`
pub fn resolve_workspace_input(
    raw: &str,
    current_cwd: &str,
    known: &[WorkspaceEntry],
) -> WorkspaceResolution {
    let trimmed = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    if trimmed.is_empty() {
        return WorkspaceResolution::NotFound(String::new());
    }

    // 1. 若输入为 1-based 序号，优先匹配已知工作区列表
    if let Ok(num) = trimmed.parse::<usize>()
        && num >= 1
        && num <= known.len()
    {
        return WorkspaceResolution::Found(known[num - 1].path.clone());
    }

    // 2. 尝试作为真实文件系统路径解析（支持 `~`、绝对路径与相对当前 cwd 的路径）
    let candidate = expand_workspace_path(trimmed, current_cwd);
    if candidate.is_dir() {
        let resolved = std::fs::canonicalize(&candidate).unwrap_or(candidate);
        return WorkspaceResolution::Found(resolved.to_string_lossy().into_owned());
    }

    // 3. 若不是现成目录路径，在最近工作区中按目录名或路径模糊匹配
    let lower = trimmed.to_ascii_lowercase();
    let exact: Vec<WorkspaceEntry> = known
        .iter()
        .filter(|w| w.name.to_ascii_lowercase() == lower || w.path.eq_ignore_ascii_case(trimmed))
        .cloned()
        .collect();
    if exact.len() == 1 {
        return WorkspaceResolution::Found(exact[0].path.clone());
    }
    if exact.len() > 1 {
        return WorkspaceResolution::Ambiguous(exact);
    }

    let fuzzy: Vec<WorkspaceEntry> = known
        .iter()
        .filter(|w| {
            w.name.to_ascii_lowercase().contains(&lower)
                || w.path.to_ascii_lowercase().contains(&lower)
        })
        .cloned()
        .collect();
    match fuzzy.len() {
        1 => WorkspaceResolution::Found(fuzzy[0].path.clone()),
        0 => WorkspaceResolution::NotFound(candidate.to_string_lossy().into_owned()),
        _ => WorkspaceResolution::Ambiguous(fuzzy),
    }
}

/// 展开 `~` 前缀及相对路径。
fn expand_workspace_path(raw: &str, current_cwd: &str) -> PathBuf {
    if raw == "~"
        && let Some(home) = user_home_dir()
    {
        return home;
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
        && let Some(home) = user_home_dir()
    {
        return home.join(rest);
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        Path::new(current_cwd).join(path)
    }
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

/// 渲染通用编号选择菜单（模型 / 思考等级 / 执行模式）。
///
/// 参数:
/// - `heading`: 卡片标题（如 `"切换模型"`）
/// - `current`: 当前生效值展示文本
/// - `items`: 候选项切片
/// - `noun`: 选项名称提示（如 `"模型名"`）
///
/// 返回:
/// - 微信纯文本菜单字符串
pub fn format_choice_menu(
    heading: &str,
    current: &str,
    items: &[ChoiceEntry],
    noun: &str,
) -> String {
    let mut lines = vec![format!("[{heading}] 当前：{current}")];
    for (idx, item) in items.iter().enumerate() {
        let mark = if item.active { "*" } else { " " };
        let desc = if !item.description.trim().is_empty()
            && !item.description.eq_ignore_ascii_case(&item.name)
        {
            format!(" - {}", item.description.trim())
        } else {
            String::new()
        };
        lines.push(format!("{mark} {}. {}{desc}", idx + 1, item.name));
    }
    lines.push(String::new());
    lines.push(format!("回复序号或{noun}切换，回复 0 或 /cancel 取消。"));
    lines.join("\n")
}

/// 筛选并分页渲染历史会话列表。
///
/// 参数:
/// - `items`: 全部历史会话列表（按更新时间倒序）
/// - `current_cwd`: 当前工作目录
/// - `show_all`: `true` 显示全部工作区，`false` 仅显示当前工作区
/// - `page`: 当前页码（0-based）
/// - `filter`: 关键词过滤串
///
/// 返回:
/// - `(微信菜单文本, 本页展示的会话列表, 实际归一化页码)`
pub fn format_resume_menu(
    items: &[ResumeEntry],
    current_cwd: &str,
    show_all: bool,
    page: usize,
    filter: &str,
) -> (String, Vec<ResumeEntry>, usize) {
    let needle = filter.trim().to_ascii_lowercase();
    let filtered: Vec<ResumeEntry> = items
        .iter()
        .filter(|s| show_all || s.same_cwd)
        .filter(|s| {
            if needle.is_empty() {
                return true;
            }
            s.title.to_ascii_lowercase().contains(&needle)
                || s.session_id.to_ascii_lowercase().contains(&needle)
                || s.cwd.to_ascii_lowercase().contains(&needle)
        })
        .cloned()
        .collect();

    let scope_label = if show_all {
        "全部工作区".to_string()
    } else {
        format!("当前工作区 {}", project_name_from_cwd(current_cwd))
    };

    if filtered.is_empty() {
        let mut msg = format!("[切换会话] {scope_label} 暂无匹配的历史会话。");
        if !show_all {
            msg.push_str("\n回复 all 查看全部工作区会话，或回复 /cancel 取消。");
        } else {
            msg.push_str("\n可发送 /new 创建新会话，或回复 /cancel 取消。");
        }
        return (msg, Vec::new(), 0);
    }

    let total = filtered.len();
    let total_pages = total.div_ceil(RESUME_PAGE_SIZE);
    let safe_page = page.min(total_pages.saturating_sub(1));
    let start = safe_page * RESUME_PAGE_SIZE;
    let slice: Vec<ResumeEntry> = filtered
        .into_iter()
        .skip(start)
        .take(RESUME_PAGE_SIZE)
        .collect();

    let filter_tag = if filter.trim().is_empty() {
        String::new()
    } else {
        format!(" · 筛选「{}」", filter.trim())
    };
    let mut lines = vec![format!(
        "[切换会话] {scope_label}（第 {}/{} 页，共 {} 条{filter_tag}）",
        safe_page + 1,
        total_pages,
        total
    )];
    for (idx, item) in slice.iter().enumerate() {
        let mark = if item.active { "*" } else { " " };
        let rel = format_relative_time(&item.updated_at);
        let rel_tail = if rel.is_empty() {
            String::new()
        } else {
            format!(" · {rel}")
        };
        let ws_tail = if show_all && !same_directory(&item.cwd, current_cwd) && !item.cwd.is_empty()
        {
            format!(" [{}]", project_name_from_cwd(&item.cwd))
        } else {
            String::new()
        };
        lines.push(format!(
            "{mark} {}. {}{ws_tail}{rel_tail} (#{})",
            idx + 1,
            item.title,
            short_id(&item.session_id)
        ));
    }
    lines.push(String::new());
    let mut hints = vec!["回复序号切换会话".to_string()];
    if total_pages > 1 {
        hints.push("n 下一页 / p 上一页".into());
    }
    if show_all {
        hints.push("cur 仅看当前目录".into());
    } else {
        hints.push("all 查看全部目录".into());
    }
    hints.push("输入关键词筛选".into());
    hints.push("0 或 /cancel 取消".into());
    lines.push(hints.join("；") + "。");

    (lines.join("\n"), slice, safe_page)
}

/// 渲染工作区选择与新建会话菜单。
///
/// 参数:
/// - `current_cwd`: 当前工作目录
/// - `workspaces`: 已知最近工作区列表
///
/// 返回:
/// - 微信纯文本菜单字符串
pub fn format_workspace_menu(current_cwd: &str, workspaces: &[WorkspaceEntry]) -> String {
    let mut lines = vec![format!("[指定工作区新建会话] 当前：{current_cwd}")];
    if !workspaces.is_empty() {
        lines.push("最近工作区:".into());
        for (idx, ws) in workspaces.iter().enumerate() {
            let mark = if ws.active { "*" } else { " " };
            lines.push(format!("{mark} {}. {} ({})", idx + 1, ws.name, ws.path));
        }
    }
    lines.push(String::new());
    lines.push(
        "回复序号在对应工作区创建新会话，或直接回复任意目录路径（支持 ~/...）；回复 0 或 /cancel 取消。"
            .into(),
    );
    lines.join("\n")
}

/// 渲染待发队列与发送模式管理菜单。
///
/// 参数:
/// - `mode_label`: 当前队列策略标签
/// - `previews`: 当前待发队列消息预览列表
///
/// 返回:
/// - 微信纯文本菜单字符串
pub fn format_queue_menu(mode_label: &str, previews: &[String]) -> String {
    let mut lines = vec![format!(
        "[队列管理] 当前策略：{mode_label} · 待发消息：{} 条",
        previews.len()
    )];
    if !previews.is_empty() {
        for (idx, p) in previews.iter().take(5).enumerate() {
            lines.push(format!("  - 队列 {}: {p}", idx + 1));
        }
        if previews.len() > 5 {
            lines.push(format!("  … 另有 {} 条", previews.len() - 5));
        }
    }
    lines.push(String::new());
    lines.push("1. 切换为排队等待 (queue)".into());
    lines.push("2. 切换为即时插话 (steer)".into());
    lines.push("3. 立即发送队首消息".into());
    lines.push("4. 清空待发队列".into());
    lines.push("回复序号操作，回复 0 或 /cancel 取消。".into());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_english_and_chinese_commands_without_hijacking_plain_text() {
        assert_eq!(parse_wechat_command("请帮我切换模型"), None);
        assert_eq!(parse_wechat_command("hello world"), None);
        assert_eq!(parse_wechat_command("/compact"), None);
        assert_eq!(
            parse_wechat_command("/model"),
            Some(WechatCommand::Model(String::new()))
        );
        assert_eq!(
            parse_wechat_command("/模型 claude"),
            Some(WechatCommand::Model("claude".into()))
        );
        assert_eq!(
            parse_wechat_command("/new ~/workspace/sai"),
            Some(WechatCommand::NewSession("~/workspace/sai".into()))
        );
        assert_eq!(
            parse_wechat_command("/工作区"),
            Some(WechatCommand::Workspace(String::new()))
        );
        assert_eq!(
            parse_wechat_command("/切换 all"),
            Some(WechatCommand::Resume("all".into()))
        );
        assert_eq!(parse_wechat_command("/停止"), Some(WechatCommand::Stop));
        assert_eq!(
            parse_wechat_command("/last 2"),
            Some(WechatCommand::Last(2))
        );
    }

    #[test]
    fn resolves_choices_by_index_exact_and_fuzzy_match() {
        let items = vec![
            ChoiceEntry {
                value: "gemini-4-neon".into(),
                name: "Gemini 4 Neon".into(),
                description: String::new(),
                active: true,
            },
            ChoiceEntry {
                value: "claude-sonnet-4".into(),
                name: "Claude Sonnet 4".into(),
                description: String::new(),
                active: false,
            },
            ChoiceEntry {
                value: "claude-opus-4".into(),
                name: "Claude Opus 4".into(),
                description: String::new(),
                active: false,
            },
        ];
        assert_eq!(resolve_choice(&items, "2"), ChoiceMatch::Found(&items[1]));
        assert_eq!(
            resolve_choice(&items, "opus"),
            ChoiceMatch::Found(&items[2])
        );
        assert!(matches!(
            resolve_choice(&items, "claude"),
            ChoiceMatch::Ambiguous(v) if v.len() == 2
        ));
        assert_eq!(resolve_choice(&items, "nonexistent"), ChoiceMatch::NotFound);
    }

    #[test]
    fn resolves_existing_workspace_and_recent_workspace_names() {
        let tmp = std::env::temp_dir();
        let known = vec![
            WorkspaceEntry {
                path: "/work/agy-tui".into(),
                name: "agy-tui".into(),
                active: true,
            },
            WorkspaceEntry {
                path: "/work/sai".into(),
                name: "sai".into(),
                active: false,
            },
        ];
        assert_eq!(
            resolve_workspace_input("2", "/work/agy-tui", &known),
            WorkspaceResolution::Found("/work/sai".into())
        );
        assert_eq!(
            resolve_workspace_input("sai", "/work/agy-tui", &known),
            WorkspaceResolution::Found("/work/sai".into())
        );
        assert!(matches!(
            resolve_workspace_input(&tmp.to_string_lossy(), "/work/agy-tui", &known),
            WorkspaceResolution::Found(_)
        ));
        assert!(matches!(
            resolve_workspace_input(
                "/definitely/does/not/exist/xyz_999",
                "/work/agy-tui",
                &known
            ),
            WorkspaceResolution::NotFound(_)
        ));
    }
}
