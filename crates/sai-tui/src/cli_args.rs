//! 【终端入口】【命令行参数】定义交互启动参数、只读查询和管理子命令。

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::ThinkingLevel;
use crate::personal::{BotCliArgs, InboxCliArgs, ScheduleCliArgs};
use crate::ui::rows::ToolLabelStyle;
use crate::wechat::cli::WechatCliArgs;
use crate::worker::cli::WorkerCliArgs;

#[derive(Subcommand, Debug)]
pub enum ConfigCommand {
    /// 检查模型、Agent 和 ACP 配置，不修改文件
    Check,
    /// 备份并拆分旧版 models.json，保留已存在的独立设置
    Migrate,
}

#[derive(Subcommand, Debug)]
pub enum RootCommand {
    /// 管理本机常驻服务、已加载会话和浏览器入口
    #[command(subcommand)]
    AppServer(crate::app_server::Command),
    /// 列出本地模型目录、配置状态和各模型支持的思考等级
    Models(ModelQuery),
    /// 查看指定模型支持的思考等级，省略模型时查看默认模型
    #[command(visible_alias = "effort")]
    Thinking(ModelQuery),
    /// 查看内置会话的完整 ID、更新时间、目录和标题
    Sessions {
        /// 只列出指定工作目录的会话
        #[arg(short = 'C', long, value_name = "DIR")]
        cwd: Option<PathBuf>,
        /// 以 JSON 数组输出
        #[arg(long)]
        json: bool,
    },
    /// 校验或迁移共享配置
    #[command(subcommand)]
    Config(ConfigCommand),
    /// 管理微信接入、发送消息或文件
    Wechat(WechatCliArgs),
    /// 创建、控制和查询并行 Worker 会话
    Worker(Box<WorkerCliArgs>),
    /// 管理 Personal Bot、记忆和密钥
    Bot(BotCliArgs),
    /// 管理待处理的审批、提问与交付
    Inbox(InboxCliArgs),
    /// 查看计划，或显式启动指定 Bot 的本地执行器
    Schedule(ScheduleCliArgs),
}

#[derive(Args, Debug, Default)]
pub struct ModelTarget {
    /// 限定内置模型的供应商，同名模型可用此项区分
    #[arg(short = 'p', long, value_name = "ID", value_parser = nonempty)]
    pub provider: Option<String>,

    /// 选择模型 ID 或 供应商/模型ID，兼容 供应商/模型ID:等级
    #[arg(short = 'm', long, value_name = "ID", value_parser = nonempty)]
    pub model: Option<String>,
}

#[derive(Args, Debug)]
pub struct ModelQuery {
    /// 模型 ID 或 供应商/模型ID
    #[arg(value_name = "MODEL", conflicts_with = "model", value_parser = nonempty)]
    pub id: Option<String>,
    #[command(flatten)]
    pub target: ModelTarget,
    /// 只查询已配置的模型
    #[arg(long)]
    pub configured: bool,
    /// 以 JSON 输出，便于脚本处理
    #[arg(long)]
    pub json: bool,
}

#[derive(Parser, Debug)]
#[command(
    name = "sai", version, args_conflicts_with_subcommands = true,
    group(clap::ArgGroup::new("query").args(["list_models", "list_thinking"]).conflicts_with("interactive")),
    group(clap::ArgGroup::new("interactive").multiple(true).args([
        "thinking", "cwd", "resume", "continue_last", "acp", "bot", "instruction_file", "mode", "plan", "yolo",
        "theme", "transparent", "no_sidebar", "lang", "wechat", "no_wechat", "demo", "no_daemon"
    ])),
    about = "启动 sai 交互会话，或查询本地模型与会话目录",
    after_help = "示例\n  sai models --configured\n  sai thinking openai/gpt-5 --json\n  sai -m gpt-5 -t high\n  sai --provider openai --model gpt-5:high\n  sai -C ./project --continue\n  sai sessions -C ./project\n  sai --resume <ID> --thinking low\n\n指定模型、思考等级或指令文件会使用内置内核。模型和等级随消息记入会话，不修改全局偏好。查询不会调用模型。"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<RootCommand>,

    #[command(flatten, next_help_heading = "模型与思考")]
    pub target: ModelTarget,

    /// 思考等级（off / minimal / low / medium / high / xhigh / max），可用值取决于模型
    #[arg(short = 't', long, visible_aliases = ["effort", "thinking-level"], alias = "reasoning-effort", value_name = "LEVEL", value_parser = parse_thinking)]
    pub thinking: Option<ThinkingLevel>,

    /// 列出模型与思考等级，可加 --provider 或 --model
    #[arg(long, conflicts_with = "list_thinking")]
    pub list_models: bool,

    /// 查询指定模型或默认模型的思考等级
    #[arg(long, visible_alias = "list-thinking-levels", alias = "list-efforts", value_name = "MODEL", num_args = 0..=1, value_parser = nonempty)]
    pub list_thinking: Option<Option<String>>,

    /// 仅列出已配置的模型（用于查询）
    #[arg(long, requires = "query")]
    pub configured: bool,

    /// 用 JSON 输出模型查询结果
    #[arg(long, requires = "query")]
    pub json: bool,

    /// 会话工作目录，默认使用当前目录
    #[arg(short = 'C', long, value_name = "DIR", help_heading = "会话")]
    pub cwd: Option<PathBuf>,

    /// 恢复会话；未指定后端时优先查找内置历史，支持完整 ID 或唯一前缀
    ///
    /// 用 sai sessions 查看内置会话；用 --acp <BACKEND> 指定外部会话来源。
    #[arg(short, long, value_name = "ID", value_parser = nonempty, help_heading = "会话")]
    pub resume: Option<String>,

    /// 继续工作目录下最近的内置主会话
    #[arg(
        short = 'c',
        long = "continue",
        alias = "resume-last",
        conflicts_with = "resume",
        help_heading = "会话"
    )]
    pub continue_last: bool,

    /// 在当前终端进程独立运行，不启动共享服务
    #[arg(long, help_heading = "会话")]
    pub no_daemon: bool,

    /// 强制使用内置内核，覆盖配置中的默认后端
    #[arg(
        long,
        visible_alias = "local",
        conflicts_with = "acp",
        help_heading = "会话"
    )]
    pub builtin: bool,

    /// 指定外部 ACP 后端别名或命令，如 codex 或 "agy acp --sandbox"
    #[arg(long, alias = "ACP", visible_alias = "cmd", value_name = "BACKEND", value_parser = nonempty, help_heading = "会话")]
    pub acp: Option<String>,

    /// 启动时绑定本地 Personal Bot
    #[arg(long, value_name = "ID", value_parser = nonempty, help_heading = "会话")]
    pub bot: Option<String>,

    /// 指定系统指令文件，相对路径从会话工作目录解析
    #[arg(long, value_name = "FILE", help_heading = "会话")]
    pub instruction_file: Option<PathBuf>,

    /// 选择初始执行模式（default / accept-edits / yolo / plan）
    #[arg(long, value_name = "MODE", value_parser = parse_mode, conflicts_with_all = ["yolo", "plan"], help_heading = "执行模式")]
    pub mode: Option<ExecutionMode>,

    /// 进入只读规划模式
    #[arg(long, conflicts_with = "yolo", help_heading = "执行模式")]
    pub plan: bool,

    /// 自动执行，内置内核不再逐次确认文件修改和命令
    #[arg(long, help_heading = "执行模式")]
    pub yolo: bool,

    /// 指定主题 ID，如 catppuccin-mocha、nord、miyu-paper 或 terminal
    #[arg(long, value_name = "ID", value_parser = nonempty, help_heading = "界面与接入")]
    pub theme: Option<String>,

    /// 透明背景，继承宿主终端底色
    #[arg(long, help_heading = "界面与接入")]
    pub transparent: bool,

    /// 启动时隐藏右侧边栏
    #[arg(long, help_heading = "界面与接入")]
    pub no_sidebar: bool,

    /// 界面和工具标签语言（zh / en）
    #[arg(long, alias = "language", value_name = "LANG", value_parser = parse_language, help_heading = "界面与接入")]
    pub lang: Option<ToolLabelStyle>,

    /// 启用微信接入
    #[arg(long, conflicts_with = "no_wechat", help_heading = "界面与接入")]
    pub wechat: bool,

    /// 禁用微信接入
    #[arg(long, help_heading = "界面与接入")]
    pub no_wechat: bool,

    /// 离线预览界面，不启动后端
    #[arg(long, conflicts_with_all = ["acp", "provider", "model", "thinking", "mode", "plan", "yolo", "bot", "instruction_file", "resume", "continue_last", "wechat"], help_heading = "界面与接入")]
    pub demo: bool,
}

/// 【终端入口】【校验文本】清理输入 raw 两端空白，返回单行非空参数或错误提示。
fn nonempty(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    if value.is_empty() || value.contains(char::is_control) {
        return Err("参数不能为空或包含控制字符".into());
    }
    Ok(value.to_owned())
}

/// 【终端入口】【解析等级】按内核别名表解析 raw，返回标准思考等级或查询提示。
fn parse_thinking(raw: &str) -> Result<ThinkingLevel, String> {
    ThinkingLevel::parse(raw).ok_or_else(|| {
        let levels = ThinkingLevel::all()
            .iter()
            .map(|v| v.as_str())
            .collect::<Vec<_>>();
        format!(
            "思考等级应为 {}，可用 `sai thinking <模型ID>` 查询",
            levels.join(", ")
        )
    })
}

/// 【终端入口】【解析模式】将 raw 转为内核模式，无法识别时返回可选值。
fn parse_mode(raw: &str) -> Result<ExecutionMode, String> {
    ExecutionMode::parse(raw).ok_or_else(|| "可选模式为 default、accept-edits、yolo、plan".into())
}

/// 【终端入口】【解析语言】将 raw 转为界面语言，无法识别时返回可选值。
fn parse_language(raw: &str) -> Result<ToolLabelStyle, String> {
    ToolLabelStyle::parse(raw).ok_or_else(|| "界面语言应为 zh 或 en".into())
}

/// 【终端入口】【后端参数】验证外部后端历史拼写仍可用。
#[test]
fn accepts_both_acp_spellings() {
    for flag in ["--acp", "--ACP", "--cmd"] {
        let cli = Cli::try_parse_from(["sai", flag, "codex"]).unwrap();
        assert_eq!(cli.acp.as_deref(), Some("codex"));
    }
}
