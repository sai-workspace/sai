//! 【终端入口】【CLI 参数与子命令定义】集中定义 `sai` 顶层参数与子命令枚举，
//! 保持 `main.rs` 精简专注于主循环驱动。

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::personal::{BotCliArgs, InboxCliArgs, ScheduleCliArgs};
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
    /// 校验或迁移共享配置
    #[command(subcommand)]
    Config(ConfigCommand),
    /// 启动常驻远程移动与 Personal Agent 控制面守护进程（别名 `sai daemon`）
    #[command(visible_alias = "daemon")]
    Serve(sai_server::cli::ServeCliArgs),
    /// 微信接入管理与发文件子命令（login / send-file / send-text / status）
    Wechat(WechatCliArgs),
    /// 供运行中的 Agent 调用的 Worker 并行会话编排子命令（spawn / send / wait / backends / merge / list / status / cancel / close）
    Worker(WorkerCliArgs),
    /// Personal Agent Bot 管理子命令（list / start / stop / status / chat / create / show / enable / disable / mode / import / undo-memory / secret-set / secret-list / delete）
    Bot(BotCliArgs),
    /// 全局 Needs You 收件箱子命令（list / approve / deny / answer / accept / dismiss）
    Inbox(InboxCliArgs),
    /// 查看全机 Up Next 自动化与巡检计划队列
    Schedule(ScheduleCliArgs),
}

#[derive(Parser, Debug)]
#[command(
    name = "sai",
    version,
    about = "内置多协议 Agent 内核与 ACP v1 异构编排的高颜值轻量终端前端"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<RootCommand>,

    /// 启动时接入外部 ACP v1 后端别名或命令（如 agy / codex / claude / gemini / opencode / "agy acp --sandbox"）
    #[arg(long, alias = "ACP")]
    pub acp: Option<String>,

    /// 自定义 ACP 后端命令（兼容旧版参数，等价于 --acp）
    #[arg(long)]
    pub cmd: Option<String>,

    /// 显式强制使用进程内内置 Agent 内核（默认即为内置内核）
    #[arg(long)]
    pub builtin: bool,

    /// 内置内核默认供应商覆盖（如 anthropic / openai / google / deepseek）
    #[arg(long)]
    pub provider: Option<String>,

    /// 内置内核默认模型覆盖（支持 provider/model 或 provider/model:thinking 简写）
    #[arg(long)]
    pub model: Option<String>,

    /// 显式启用 YOLO 全自动执行模式（内置内核免确认放行所有文件修改与命令）
    #[arg(long, conflicts_with_all = ["plan", "mode"])]
    pub yolo: bool,

    /// 启动时绑定指定 Personal Bot（默认自动 Attach 至常驻守护进程同屏，传 `--local` 可本地独立运行）
    #[arg(long)]
    pub bot: Option<String>,

    /// 启动时进入 Plan 只读规划模式（禁止写入文件与执行变更命令）
    #[arg(long, conflicts_with_all = ["yolo", "mode"])]
    pub plan: bool,

    /// 显式指定初始执行模式（default / accept-edits / yolo / plan）
    #[arg(long, conflicts_with_all = ["yolo", "plan"])]
    pub mode: Option<String>,

    /// 显式指定单个系统指令文件路径并注入内置内核（默认不自动读取任何 AGENT.md / CLAUDE.md）
    #[arg(long = "instruction-file")]
    pub instruction_file: Option<PathBuf>,

    /// 会话工作目录（默认当前目录）
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// 启动时直接恢复指定会话 ID
    #[arg(short, long)]
    pub resume: Option<String>,

    /// 指定内置或自定义主题 ID（如 catppuccin-mocha / rose-pine / kanagawa-wave / nord / miyu-paper / terminal）
    #[arg(long)]
    pub theme: Option<String>,

    /// 透明背景（继承宿主终端底色，不铺主题底色）
    #[arg(long)]
    pub transparent: bool,

    /// 启动时隐藏右侧边栏
    #[arg(long)]
    pub no_sidebar: bool,

    /// 界面语言与工具标签统一开关（zh 中文 / en English）
    #[arg(long = "lang", alias = "language")]
    pub lang: Option<String>,

    /// 启动时强制启用微信接入异步守护（覆盖配置）
    #[arg(long, conflicts_with = "no_wechat")]
    pub wechat: bool,

    /// 启动时禁用微信接入异步守护（覆盖配置）
    #[arg(long = "no-wechat", conflicts_with = "wechat")]
    pub no_wechat: bool,

    /// 附着到本机运行中的 `sai serve` 守护进程或 Winc 内嵌远程网关
    #[arg(long)]
    pub attach: bool,

    /// 显式使用本地独立内嵌模式启动（与 `--bot` 配合时跳过守护进程同屏附着）
    #[arg(long)]
    pub local: bool,

    /// 启动时启用实验性 FreeHand 模型上下文自管理（替换内置自动压缩，由模型自主裁剪与交接上下文）
    #[arg(long)]
    pub freehand: bool,

    /// 开启 FreeHand 时保留内置阈值自动压缩作为回退（默认关闭，超限急救压缩始终可用）
    #[arg(long = "freehand-auto-compact")]
    pub freehand_auto_compact: bool,

    /// 离线预览渲染效果（不启动后端，直接展示复杂表格/代码块/思考折叠样例）
    #[arg(long)]
    pub demo: bool,
}

/// 【终端入口】【后端参数】验证两种大小写均将同一后端传给 ACP 启动流程。
#[test]
fn accepts_both_acp_spellings() {
    for flag in ["--acp", "--ACP"] {
        let cli = Cli::try_parse_from(["sai", flag, "codex"]).unwrap();
        assert_eq!(cli.acp.as_deref(), Some("codex"));
    }
}

/// 【终端入口】【FreeHand 参数】验证实验性 `--freehand` 与 `--freehand-auto-compact` 开关解析。
#[test]
fn accepts_freehand_cli_flags() {
    let default_cli = Cli::try_parse_from(["sai"]).unwrap();
    assert!(!default_cli.freehand);
    assert!(!default_cli.freehand_auto_compact);

    let cli = Cli::try_parse_from(["sai", "--freehand", "--freehand-auto-compact"]).unwrap();
    assert!(cli.freehand);
    assert!(cli.freehand_auto_compact);
}
