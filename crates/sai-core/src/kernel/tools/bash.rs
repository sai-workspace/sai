//! 【内置内核】【Bash 工具】以独立进程组运行 Shell 命令（Windows 隐藏窗口，
//! Unix `setsid` 进程组隔离），支持 100ms 节流实时输出、尾部滚动落盘日志（无 4MB 丢尾）、
//! 显式后台 / 守护进程托管、长命令自动转后台以及超时/取消强杀整棵进程树。

use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use super::background::AdoptRunningCommand;
use super::shell::{ShellSpec, StreamOutputDecoder, decode_shell_output, kill_process_tree};
use super::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, RollingOutputCapture};
use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

const STREAM_THROTTLE_MS: u64 = 100;
/// 同步未传 `timeout` 时的默认前台等待上限（秒），超期后自动转入后台继续运行而不是强杀。
const DEFAULT_FOREGROUND_WAIT_SECS: f64 = 120.0;
/// 显式 `background=true` 时的默认启动观察窗口（秒），用于捕获秒级启动报错或瞬时退出结果。
const DEFAULT_BG_OBSERVE_SECS: f64 = 1.0;
/// 显式 `is_daemon=true` 时的默认启动观察窗口（秒）。
const DEFAULT_DAEMON_OBSERVE_SECS: f64 = 1.5;
/// 非守护后台任务的默认安全硬超时（1 小时），防止失控死循环无限驻留。
const DEFAULT_BG_MAX_TIMEOUT_SECS: f64 = 3600.0;

/// 【Shell】【命令工具】将解释器绑定到工具快照，避免切换配置影响已提交的命令。
pub struct BashTool {
    shell: ShellSpec,
}

impl Default for BashTool {
    /// 【Shell】【默认工具】返回使用平台默认程序的独立命令工具。
    fn default() -> Self {
        Self::new(ShellSpec::resolve(None))
    }
}

impl KernelTool for BashTool {
    fn name(&self) -> &'static str {
        "bash"
    }

    fn description(&self) -> &'static str {
        "Execute a command in the current working directory. Captures stdout and stderr with rolling disk spill, streams incremental output, and returns up to the last 2000 lines or 50KB. For long builds or tests use `background: true` or `wait_seconds`. For servers and watchers use `is_daemon: true`. Commands without `timeout` automatically move to the background after `wait_seconds` (default 120s) and notify on completion. Use `manage_task` to inspect, wait for, or stop background tasks. Avoid shell background jobs and polling."
    }

    /// 【Shell】【工具说明】返回直接调用与 Code Mode 共用的命令语法和任务管理说明。
    fn resolved_description(&self) -> std::borrow::Cow<'_, str> {
        format!("{} {}", self.shell.guidance(), self.description()).into()
    }

    fn parameters(&self) -> Value {
        let cmd_desc = format!("Script to execute directly in `{}`", self.shell.label());
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": cmd_desc
                },
                "timeout": {
                    "type": "number",
                    "description": "Optional hard timeout in seconds (0, 86400]. When set without background/wait_seconds, kills the process tree if exceeded; when used with background, caps total background runtime."
                },
                "background": {
                    "type": "boolean",
                    "description": "Set true to run a long command in the background (briefly observes startup, then returns task_id and log path immediately and notifies on completion)."
                },
                "is_daemon": {
                    "type": "boolean",
                    "description": "Set true for long-lived servers/watchers (dev servers, tunnels) that are not expected to exit on their own. Implies background=true and disables default timeout."
                },
                "wait_seconds": {
                    "type": "number",
                    "description": "Optional foreground wait threshold in seconds (0, 600] before automatically moving a running command to the background (default 120s for sync commands, ~1s for background=true)."
                }
            },
            "required": ["command"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Execute
    }

    fn title_for_args(&self, args: &Value) -> String {
        command_title(args)
    }

    fn execute<'a>(
        &'a self,
        call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Self::run(call_id, args, ctx, Some(self.shell.clone()))
    }
}

impl BashTool {
    /// 【Shell】【配置工具】接收解释器快照 shell，返回绑定该程序的工具实例。
    pub fn new(shell: ShellSpec) -> Self {
        Self { shell }
    }

    /// 【个人助手】【隔离执行】接收调用编号、参数与工具环境，返回仅在隔离副本内执行的结果。
    pub(crate) fn run_isolated(
        call_id: &str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'static, ToolOutput> {
        Self::run(call_id, args, ctx, None)
    }

    /// 【Shell】【执行命令】接收调用编号、参数、工具环境和解释器，未传解释器时只允许隔离执行。
    fn run(
        call_id: &str,
        args: Value,
        ctx: ToolContext,
        shell: Option<ShellSpec>,
    ) -> BoxFuture<'static, ToolOutput> {
        let call_id_owned = call_id.to_string();
        Box::pin(async move {
            let Some(command_str) = args["command"].as_str().filter(|s| !s.trim().is_empty())
            else {
                return ToolOutput::err_text("bash 参数缺失: command 不能为空");
            };
            let timeout_secs = args["timeout"].as_f64();
            if let Some(t) = timeout_secs
                && (!t.is_finite() || t <= 0.0 || t > 86_400.0)
            {
                return ToolOutput::err_text(
                    "bash 参数无效: timeout 必须为 (0, 86400] 范围内的有限正数",
                );
            }
            let wait_seconds = args["wait_seconds"].as_f64();
            if let Some(w) = wait_seconds
                && (!w.is_finite() || w <= 0.0 || w > 600.0)
            {
                return ToolOutput::err_text(
                    "bash 参数无效: wait_seconds 必须为 (0, 600] 范围内的有限正数",
                );
            }
            let is_daemon = args["is_daemon"].as_bool().unwrap_or(false);
            let explicit_bg = is_daemon || args["background"].as_bool().unwrap_or(false);

            // 1. 【Shell】【创建子进程】只使用已绑定的命令解释器，隔离任务不继承宿主 Shell 和环境
            let mut cmd = if let Some(shell) = shell {
                if !shell.available() {
                    return ToolOutput::err_text(format!(
                        "找不到可执行的 Shell 程序 {}",
                        shell.program.to_string_lossy()
                    ));
                }
                let mut command = shell.command(command_str);
                command.envs(ctx.extra_env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
                if shell.is_git_bash() {
                    command.env("CHERE_INVOKING", "1");
                }
                command
            } else {
                let Some(command) = super::bot_shell::isolated(&args, &ctx.cwd) else {
                    return ToolOutput::err_text("无法创建隔离工作区，未执行命令");
                };
                command
            };
            cmd.current_dir(&ctx.cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);

            let started_at = Instant::now();
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(err) => return ToolOutput::err_text(format!("无法启动命令进程: {err}")),
            };
            let child_pid = child.id();
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();

            // 2. 并发采集 stdout 与 stderr：尾部环形缓冲 + 超限自动流式落盘 + 100ms 节流增量推送
            // 【个人助手】【命令回执】私有通道只保留有界内存输出，禁止在守卫脱敏前生成原始日志
            let capture = Arc::new(Mutex::new(
                if ctx
                    .background_tasks
                    .as_ref()
                    .is_some_and(|manager| manager.private_output)
                {
                    RollingOutputCapture::private()
                } else {
                    RollingOutputCapture::new("bash", explicit_bg)
                },
            ));
            let pending_delta = Arc::new(Mutex::new(String::new()));
            let last_emit = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1)));

            let out_task = spawn_pipe_reader(
                stdout,
                Arc::clone(&capture),
                Arc::clone(&pending_delta),
                Arc::clone(&last_emit),
                Arc::clone(&ctx.on_output_delta),
            );
            let err_task = spawn_pipe_reader(
                stderr,
                Arc::clone(&capture),
                Arc::clone(&pending_delta),
                Arc::clone(&last_emit),
                Arc::clone(&ctx.on_output_delta),
            );

            // 3. 决定前台等待上限与到期动作（硬超时强杀 vs 无缝转入后台托管）
            let has_bg_mgr = ctx.background_tasks.is_some();
            let should_auto_bg =
                has_bg_mgr && (explicit_bg || wait_seconds.is_some() || timeout_secs.is_none());

            let bg_after_secs = if should_auto_bg {
                let threshold = if explicit_bg {
                    wait_seconds.unwrap_or(if is_daemon {
                        DEFAULT_DAEMON_OBSERVE_SECS
                    } else {
                        DEFAULT_BG_OBSERVE_SECS
                    })
                } else {
                    wait_seconds.unwrap_or(DEFAULT_FOREGROUND_WAIT_SECS)
                };
                // 若同时设置了更短的硬 timeout，则先由硬 timeout 触发强杀
                if timeout_secs.is_some_and(|hard| hard <= threshold) {
                    None
                } else {
                    Some(threshold)
                }
            } else {
                None
            };

            let mut cancel_rx = ctx.cancel.clone();
            let mut user_steer = ctx.user_steer.clone();
            let mut timed_out = false;
            let mut cancelled = false;
            let mut steer_yielded = false;
            let mut move_to_bg = false;
            let mut manual = ctx
                .background_tasks
                .as_ref()
                .filter(|mgr| mgr.manual_shell && !explicit_bg)
                .map(|mgr| mgr.foreground_call(&ctx.session_id, &call_id_owned));
            let mut requested = false;

            let hard_timeout_fut = async {
                match timeout_secs {
                    Some(s) => tokio::time::sleep(Duration::from_secs_f64(s)).await,
                    None => std::future::pending::<()>().await,
                }
            };
            let bg_handoff_fut = async {
                match bg_after_secs {
                    Some(s) => tokio::time::sleep(Duration::from_secs_f64(s)).await,
                    None => std::future::pending::<()>().await,
                }
            };
            let steer_fut = async {
                match user_steer.as_mut() {
                    // 运行中新到达的用户 Ctrl+S 立即 0ms 唤醒；启动前已排队的插话给予 500ms 宽限让快命令自然结束
                    Some(sig) => sig.wait_triggered(Duration::from_millis(500)).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::pin!(hard_timeout_fut);
            tokio::pin!(bg_handoff_fut);
            tokio::pin!(steer_fut);

            let exit_status = tokio::select! {
                biased;
                () = wait_for_cancel(&mut cancel_rx) => {
                    cancelled = true;
                    kill_process_tree(child_pid, &mut child).await;
                    None
                }
                () = &mut hard_timeout_fut => {
                    timed_out = true;
                    kill_process_tree(child_pid, &mut child).await;
                    None
                }
                () = &mut steer_fut => {
                    steer_yielded = true;
                    if has_bg_mgr {
                        move_to_bg = true;
                    } else {
                        kill_process_tree(child_pid, &mut child).await;
                    }
                    None
                }
                () = &mut bg_handoff_fut => {
                    move_to_bg = true;
                    None
                }
                res = child.wait() => res.ok(),
                () = async {
                    if let Some(call) = manual.as_mut() {
                        call.requested().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    requested = true;
                    move_to_bg = true;
                    None
                }
            };
            drop(manual);

            // 4. 移交后台托管分支：不终止子进程，保留前台工具为 in_progress 并立即返回 task_id 与日志路径
            if move_to_bg && let Some(mgr) = ctx.background_tasks.as_ref() {
                let total_bg_timeout = if is_daemon {
                    timeout_secs
                } else {
                    Some(timeout_secs.unwrap_or(DEFAULT_BG_MAX_TIMEOUT_SECS))
                };
                let elapsed = started_at.elapsed();
                let remaining_timeout = total_bg_timeout.map(|total| {
                    Duration::from_secs_f64(total)
                        .saturating_sub(elapsed)
                        .max(Duration::from_secs(1))
                });
                let title = command_title(&args);
                let adopted = mgr.adopt_shell(
                    AdoptRunningCommand {
                        session_id: ctx.session_id.clone(),
                        call_id: call_id_owned,
                        command: command_str.to_string(),
                        title,
                        cwd: ctx.cwd.clone(),
                        is_daemon,
                        started_at,
                        child,
                        pid: child_pid,
                        out_task,
                        err_task,
                        capture: Arc::clone(&capture),
                        pending_delta: Arc::clone(&pending_delta),
                        on_output_delta: Arc::clone(&ctx.on_output_delta),
                        remaining_timeout,
                        total_timeout_secs: total_bg_timeout,
                    },
                    args.clone(),
                );

                let preview = capture
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .render_tail_output(decode_shell_output, 80, DEFAULT_MAX_BYTES / 2);
                let mut msg = if steer_yielded {
                    format!(
                        "Foreground wait was interrupted immediately because the user sent a live steering message (after {:.1}s); the command has been moved to the background (task_id: `{}`).\n\
                         IMPORTANT: Read the user's steering message immediately. If the user indicates this command is stuck, unwanted, or irrelevant, call `manage_task(action=\"stop\", task_id=\"{}\")` right away to terminate its process tree.",
                        elapsed.as_secs_f64(),
                        adopted.task_id,
                        adopted.task_id
                    )
                } else if explicit_bg || requested {
                    format!(
                        "Command is running in the background (task_id: `{}`).",
                        adopted.task_id
                    )
                } else {
                    format!(
                        "Command exceeded {:.0}s foreground wait and has been moved to the background (task_id: `{}`).",
                        bg_after_secs.unwrap_or(DEFAULT_FOREGROUND_WAIT_SECS),
                        adopted.task_id
                    )
                };
                if is_daemon {
                    msg.push_str(
                        "\nmode: daemon (runs until stopped via manage_task or session exit)",
                    );
                } else if let Some(cap_secs) = total_bg_timeout {
                    msg.push_str(&format!(
                        "\nauto_notify: true (will notify automatically upon completion; max timeout {:.0}s)",
                        cap_secs
                    ));
                }
                if let Some(pid) = adopted.pid {
                    msg.push_str(&format!("\npid: {pid}"));
                }
                if let Some(log_path) = adopted.log_path {
                    msg.push_str(&format!("\nlog_path: {}", log_path.display()));
                }
                msg.push_str(
                    "\nUse `manage_task` (action: status / wait / stop / list) to inspect or stop this task; do not poll in a loop.",
                );
                if !preview.trim().is_empty() {
                    msg.push_str(&format!("\n\nInitial output:\n{preview}"));
                }
                return ToolOutput::backgrounded(msg);
            }

            // 5. 同步完成 / 超时强杀 / 取消分支：等待管道收尾、冲刷增量并渲染尾部截断日志
            if let Some(t) = out_task {
                let _ = tokio::time::timeout(Duration::from_millis(200), t).await;
            }
            if let Some(t) = err_task {
                let _ = tokio::time::timeout(Duration::from_millis(200), t).await;
            }
            {
                let mut rem = pending_delta
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !rem.is_empty() {
                    let chunk = std::mem::take(&mut *rem);
                    (ctx.on_output_delta)(chunk);
                }
            }
            let output_text = capture
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .render_tail_output(decode_shell_output, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);

            if cancelled {
                let text = append_status_line(&output_text, "Command aborted");
                return ToolOutput::err_text(text);
            }
            if steer_yielded {
                let text = append_status_line(
                    &output_text,
                    "Command interrupted because the user sent a live steering message",
                );
                return ToolOutput::err_text(text);
            }
            if timed_out {
                let secs = timeout_secs.unwrap_or(0.0);
                let text =
                    append_status_line(&output_text, &format!("Command timed out after {secs}s"));
                return ToolOutput::err_text(text);
            }
            if let Some(status) = exit_status
                && !status.success()
            {
                let code = status.code().unwrap_or(-1);
                let text =
                    append_status_line(&output_text, &format!("Command exited with code {code}"));
                return ToolOutput::err_text(text);
            }
            if output_text.trim().is_empty() {
                ToolOutput::ok_text("(no output)")
            } else {
                ToolOutput::ok_text(output_text)
            }
        })
    }
}

/// 【Shell】【命令标题】根据 args 中的命令原文返回单行预览。
fn command_title(args: &Value) -> String {
    let cmd = args["command"].as_str().unwrap_or("").trim();
    let single_line: String = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.is_empty() {
        "bash".into()
    } else {
        let mut out: String = single_line.chars().take(72).collect();
        if single_line.chars().count() > 72 {
            out.push('…');
        }
        out
    }
}

fn spawn_pipe_reader<R>(
    pipe: Option<R>,
    capture: Arc<Mutex<RollingOutputCapture>>,
    pending_delta: Arc<Mutex<String>>,
    last_emit: Arc<Mutex<Instant>>,
    emit: Arc<dyn Fn(String) + Send + Sync>,
) -> Option<tokio::task::JoinHandle<()>>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let mut reader = pipe?;
    Some(tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        let mut decoder = StreamOutputDecoder::default();
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let slice = &buf[..n];
                    capture
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push_bytes(slice);
                    let text_chunk = decoder.push(slice);
                    if text_chunk.is_empty() {
                        continue;
                    }
                    let to_send = {
                        let mut pend = pending_delta
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        pend.push_str(&text_chunk);
                        let mut last = last_emit
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if last.elapsed() >= Duration::from_millis(STREAM_THROTTLE_MS) {
                            *last = Instant::now();
                            Some(std::mem::take(&mut *pend))
                        } else {
                            None
                        }
                    };
                    if let Some(chunk) = to_send
                        && !chunk.is_empty()
                    {
                        emit(chunk);
                    }
                }
            }
        }
        let tail = decoder.finish();
        if !tail.is_empty() {
            pending_delta
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push_str(&tail);
        }
    }))
}

fn append_status_line(output: &str, status: &str) -> String {
    if output.trim().is_empty() {
        status.to_string()
    } else {
        format!("{output}\n\n{status}")
    }
}

async fn wait_for_cancel(rx: &mut tokio::sync::watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await
}
