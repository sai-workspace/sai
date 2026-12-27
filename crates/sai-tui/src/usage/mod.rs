//! 【账号额度】【异步采集】Codex 通过现有 ACP 连接查询，AGY 兼容 CLI 的 JSON 与文本输出。

pub mod codex;
#[cfg(test)]
mod codex_tests;

pub mod format;
pub mod parse;
#[cfg(test)]
pub(crate) mod tests;

use std::process::Stdio;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Utc};
use tokio::process::Command;

/// 单次额度查询子进程超时上限（避免网络异常时永久挂起）。
const USAGE_QUERY_TIMEOUT: Duration = Duration::from_secs(15);

/// Windows 进程创建标志：禁止后台查询子进程弹出可见控制台窗口。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 当前额度查询来源，保持非 Codex 会话原有的 AGY 查询路径。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UsageProvider {
    #[default]
    Agy,
    Codex,
}

/// 额度数据采集来源（便于诊断和底栏展示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageSource {
    /// 当前 Codex ACP 会话的账号额度
    CodexAcp,
    /// 优先路径：`agy usage --json`
    JsonSubcommand,
    /// 次级回退：`agy -p "/usage" --output-format json`
    PrintJson,
    /// 兼容回退：`agy -p "/usage"` 纯文本表格解析
    PrintText,
}

/// 额度统计周期类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageWindow {
    /// 每周周期额度
    Weekly,
    /// 5 小时滑动周期额度
    FiveHour,
    Monthly,
    Primary,
    Secondary,
    /// 其他服务端扩展周期
    Other(String),
}

/// 单个额度桶（如每周余量或 5 小时余量）。
#[derive(Debug, Clone, PartialEq)]
pub struct UsageBucket {
    /// 服务端桶标识（如 `gemini-weekly`）
    pub id: String,
    /// 原始桶名称（如 `Weekly Limit Remaining`）
    pub name: String,
    /// 规范化周期类别
    pub window: UsageWindow,
    /// 剩余比例（`0.0..=1.0`）
    pub remaining_fraction: f64,
    /// 有效 UTC 重置时间；若服务端返回 1970 纪元零点占位则为 `None`
    pub reset_at: Option<DateTime<Utc>>,
    /// 文本回退路径中无法直接转 UTC 时的清洗后原始重置时间字符串
    pub raw_reset: Option<String>,
    /// 服务端返回的补充文案
    pub description: Option<String>,
}

/// 额度组的补充信息，余额与用量不使用百分比进度条。
#[derive(Debug, Clone, PartialEq)]
pub enum UsageDetail {
    Balance(f64, String),
    Spend(f64, Option<f64>, String),
    Available,
    Exhausted,
    Unavailable,
}

/// 按模型家族聚合的额度分组。
#[derive(Debug, Clone, PartialEq)]
pub struct UsageGroup {
    /// 分组标题（如 `Gemini Models`、`Claude and GPT models`）
    pub name: String,
    /// 该组覆盖的模型名称列表（从 JSON 描述自动拆分）
    pub models: Vec<String>,
    /// 该组下的各个周期额度桶
    pub buckets: Vec<UsageBucket>,
    pub details: Vec<UsageDetail>,
}

/// 一次完整的账号额度快照。
#[derive(Debug, Clone)]
pub struct UsageSnapshot {
    /// 分组后的额度清单
    pub groups: Vec<UsageGroup>,
    /// 本次数据采集路径
    pub source: UsageSource,
    /// 本次查询完成时的单调时钟（用于 SWR 缓存有效期判断）
    pub fetched_at: Instant,
    /// 本次查询完成时的本地墙钟时间（用于界面展示）
    pub fetched_wall: DateTime<Local>,
    /// 端到端查询耗时（毫秒）
    pub elapsed_ms: u64,
}

/// 解析当前环境应调用的 `agy` 可执行程序名或自定义路径。
///
/// 优先尊重共享 `acp.json` 中针对 `agy` 配置的自定义入口命令，未配置时回退 `"agy"`。
///
/// 返回:
/// - 可执行程序名或完整路径字符串
pub fn resolve_agy_program() -> String {
    let spec = crate::backend::resolve_acp_spec(Some("agy"), "agy");
    let prog = spec.program.trim();
    if prog.is_empty() || spec.is_builtin {
        "agy".to_string()
    } else {
        prog.to_string()
    }
}

/// 【AGY 额度查询】【异步采集】依次尝试 `agy usage --json` 与 `agy -p "/usage"` 回退链路并组装快照。
///
/// 参数:
/// - `program`: `agy` 可执行程序名或路径
///
/// 返回:
/// - 成功返回结构化 [`UsageSnapshot`]，失败返回面向用户的可读中文/通用错误原因
pub async fn fetch_agy_usage(program: String) -> Result<UsageSnapshot, String> {
    let started = Instant::now();

    // 1. 首选直接调用 `agy usage --json`（无需启动完整会话，输出结构化 JSON 与精确浮点比例）
    match run_agy_command(&program, &["usage", "--json"], USAGE_QUERY_TIMEOUT).await {
        Ok(stdout) => {
            if let Ok(parsed) = parse::parse_usage_json(&stdout) {
                return Ok(build_snapshot(parsed, UsageSource::JsonSubcommand, started));
            }
            if let Ok(parsed) = parse::parse_usage_text(&stdout) {
                return Ok(build_snapshot(parsed, UsageSource::PrintText, started));
            }
        }
        Err(CmdError::NotFound(msg)) => return Err(msg),
        Err(CmdError::Timeout(msg)) => return Err(msg),
        Err(CmdError::Failed(_)) => {}
    }

    // 2. 兼容旧版 CLI：回退 `agy -p "/usage" --output-format json`
    match run_agy_command(
        &program,
        &["-p", "/usage", "--output-format", "json"],
        USAGE_QUERY_TIMEOUT,
    )
    .await
    {
        Ok(stdout) => {
            if let Ok(parsed) = parse::parse_usage_json(&stdout) {
                return Ok(build_snapshot(parsed, UsageSource::PrintJson, started));
            }
            if let Ok(parsed) = parse::parse_usage_text(&stdout) {
                return Ok(build_snapshot(parsed, UsageSource::PrintText, started));
            }
        }
        Err(CmdError::NotFound(msg)) => return Err(msg),
        Err(CmdError::Timeout(msg)) => return Err(msg),
        Err(CmdError::Failed(_)) => {}
    }

    // 3. 最终兜底：执行 `agy -p "/usage"` 纯文本模式并剥离 spinner / ANSI 后解析
    match run_agy_command(&program, &["-p", "/usage"], USAGE_QUERY_TIMEOUT).await {
        Ok(stdout) => {
            let parsed = parse::parse_usage_text(&stdout)?;
            Ok(build_snapshot(parsed, UsageSource::PrintText, started))
        }
        Err(err) => Err(err.into_message()),
    }
}

/// 将解析结果封装为带时间戳与耗时统计的 [`UsageSnapshot`]。
fn build_snapshot(
    parsed: parse::ParsedUsage,
    source: UsageSource,
    started: Instant,
) -> UsageSnapshot {
    UsageSnapshot {
        groups: parsed.groups,
        source,
        fetched_at: Instant::now(),
        fetched_wall: Local::now(),
        elapsed_ms: started.elapsed().as_millis() as u64,
    }
}

/// 内部命令执行错误分类，用于区分「程序不存在/超时」与「旧版参数不支持需降级」。
enum CmdError {
    NotFound(String),
    Timeout(String),
    Failed(String),
}

impl CmdError {
    fn into_message(self) -> String {
        match self {
            Self::NotFound(m) | Self::Timeout(m) | Self::Failed(m) => m,
        }
    }
}

/// 异步运行单次 `agy` 命令并带超时与跨平台无弹窗保护。
///
/// 参数:
/// - `program`: 可执行程序名或路径
/// - `args`: 命令行参数切片
/// - `timeout`: 单次执行最大等待时长
///
/// 返回:
/// - 成功返回标准输出文本，失败返回分类后的 [`CmdError`]
async fn run_agy_command(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<String, CmdError> {
    let mut cmd = build_command(program, args);
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // Windows 环境下 npm/shim 安装的 CLI 可能仅以 `.cmd` 暴露，按需补试一次
            #[cfg(windows)]
            if !program.contains('.') && !program.contains('\\') && !program.contains('/') {
                let fallback = format!("{program}.cmd");
                let mut retry = build_command(&fallback, args);
                if let Ok(c) = retry.spawn() {
                    return await_child_output(c, timeout).await;
                }
            }
            return Err(CmdError::NotFound(format!(
                "未找到 `{program}` 命令，请确认已安装 AGY CLI 或在 /acp config 中配置入口路径"
            )));
        }
        Err(err) => {
            return Err(CmdError::Failed(format!("无法启动 `{program}`：{err}")));
        }
    };
    await_child_output(child, timeout).await
}

/// 构造隔离标准输入、抑制 Windows 弹窗并开启 `kill_on_drop` 的异步子进程命令。
fn build_command(program: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.as_std_mut().creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// 在限定时间内等待子进程结束并校验退出码与输出内容。
async fn await_child_output(
    child: tokio::process::Child,
    timeout: Duration,
) -> Result<String, CmdError> {
    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(err)) => {
            return Err(CmdError::Failed(format!("读取 agy 额度输出失败：{err}")));
        }
        Err(_) => {
            return Err(CmdError::Timeout(format!(
                "查询 AGY 额度超时（超过 {} 秒），请检查网络后按 R 重试",
                timeout.as_secs()
            )));
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success() {
        Ok(stdout)
    } else {
        let cleaned_err = parse::strip_ansi_and_cr(&stderr);
        let cleaned_out = parse::strip_ansi_and_cr(&stdout);
        let detail = cleaned_err
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .or_else(|| cleaned_out.lines().map(str::trim).find(|l| !l.is_empty()))
            .unwrap_or("命令返回非零退出码")
            .to_string();
        Err(CmdError::Failed(format!("AGY 额度查询失败：{detail}")))
    }
}
