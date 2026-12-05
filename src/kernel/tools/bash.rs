//! 【内置内核】【Bash 工具】以独立进程组运行 Shell 命令，支持 100ms 节流实时输出增量、
//! 超时与取消强杀整组孤儿进程、以及尾部截断落盘完整日志。

use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use super::shell::{
    StreamOutputDecoder, build_shell_command, decode_shell_output, kill_process_tree,
};
use super::truncate::{
    DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, format_size, spill_full_output, truncate_tail,
};
use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

const STREAM_THROTTLE_MS: u64 = 100;

/// 内置 Shell 命令执行工具。
pub struct BashTool;

impl KernelTool for BashTool {
    fn name(&self) -> &'static str {
        "bash"
    }

    fn description(&self) -> &'static str {
        #[cfg(windows)]
        {
            "Execute a shell command in the current working directory. This host is Windows: the command field is already executed directly as non-interactive PowerShell (pwsh first, then Windows PowerShell, with cmd only as a last fallback). Write the PowerShell script directly; do not prefix it with pwsh/powershell, -Command, -File, or cmd /c, and do not create temporary .ps1 files for one-off queries. Quote Windows paths; prefer Get-ChildItem, Get-Content, Select-String, Get-Location, Get-Command, and $env:NAME instead of POSIX-only flags like ls -la, grep -n, sed, awk, export, or bash heredocs. Captures stdout/stderr, streams output, truncates to last 2000 lines or 50KB, and supports optional timeout in seconds."
        }
        #[cfg(not(windows))]
        {
            "Execute a shell command in the current working directory using the configured POSIX shell. Captures stdout and stderr, streams incremental output, truncates to the last 2000 lines or 50KB (saving full output to a temp file when truncated), and supports an optional timeout in seconds."
        }
    }

    fn parameters(&self) -> Value {
        let cmd_desc = if cfg!(windows) {
            "PowerShell script or command to execute directly (do not wrap with pwsh/powershell/cmd)"
        } else {
            "Shell command to execute"
        };
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": cmd_desc
                },
                "timeout": {
                    "type": "number",
                    "description": "Optional timeout in seconds"
                }
            },
            "required": ["command"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Execute
    }

    fn title_for_args(&self, args: &Value) -> String {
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

    fn execute<'a>(&'a self, _call_id: &'a str, args: Value, ctx: ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(command_str) = args["command"].as_str().filter(|s| !s.trim().is_empty()) else {
                return ToolOutput::err_text("bash 参数缺失: command 不能为空");
            };
            let timeout_secs = args["timeout"].as_f64();
            if let Some(t) = timeout_secs
                && (!t.is_finite() || t <= 0.0 || t > 86_400.0)
            {
                return ToolOutput::err_text("bash 参数无效: timeout 必须为 (0, 86400] 范围内的有限正数");
            }

            // 1. 按当前平台构造脱离控制终端的 Shell 子进程（Windows 自动优先 pwsh/powershell + UTF-8 编码 + 隐藏窗口）
            let mut cmd = build_shell_command(command_str);
            cmd.current_dir(&ctx.cwd)
                .envs(ctx.extra_env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(err) => return ToolOutput::err_text(format!("无法启动命令进程: {err}")),
            };
            let child_pid = child.id();
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();

            // 2. 并发采集 stdout 与 stderr，按 100ms 节流合并增量推给前端
            let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
            let pending_delta = Arc::new(Mutex::new(String::new()));
            let last_emit = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1)));

            let out_task = spawn_pipe_reader(
                stdout,
                Arc::clone(&captured),
                Arc::clone(&pending_delta),
                Arc::clone(&last_emit),
                Arc::clone(&ctx.on_output_delta),
            );
            let err_task = spawn_pipe_reader(
                stderr,
                Arc::clone(&captured),
                Arc::clone(&pending_delta),
                Arc::clone(&last_emit),
                Arc::clone(&ctx.on_output_delta),
            );

            // 3. 等待进程结束，期间同步监听取消通道与可选超时熔断
            let mut cancel_rx = ctx.cancel.clone();
            let mut timed_out = false;
            let mut cancelled = false;
            let timeout_fut = async {
                match timeout_secs {
                    Some(s) => tokio::time::sleep(Duration::from_secs_f64(s)).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::pin!(timeout_fut);

            let exit_status = tokio::select! {
                biased;
                () = wait_for_cancel(&mut cancel_rx) => {
                    cancelled = true;
                    kill_process_tree(child_pid, &mut child).await;
                    None
                }
                () = &mut timeout_fut => {
                    timed_out = true;
                    kill_process_tree(child_pid, &mut child).await;
                    None
                }
                res = child.wait() => res.ok(),
            };

            if let Some(t) = out_task {
                let _ = tokio::time::timeout(Duration::from_millis(200), t).await;
            }
            if let Some(t) = err_task {
                let _ = tokio::time::timeout(Duration::from_millis(200), t).await;
            }

            // 4. 冲刷尾段未推送的流式增量并做尾部截断与落盘
            {
                let mut rem = pending_delta
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !rem.is_empty() {
                    let chunk = std::mem::take(&mut *rem);
                    (ctx.on_output_delta)(chunk);
                }
            }
            let raw_bytes = captured
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let full_text = decode_shell_output(&raw_bytes);
            let trunc = truncate_tail(&full_text, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
            let mut output_text = trunc.text;

            if trunc.truncated {
                let spill_hint = spill_full_output("bash", &full_text)
                    .map(|p| format!(" Full output: {}", p.display()))
                    .unwrap_or_default();
                let start_line = trunc.total_lines.saturating_sub(trunc.output_lines) + 1;
                let end_line = trunc.total_lines;
                output_text.push_str(&format!(
                    "\n\n[Showing lines {start_line}-{end_line} of {} ({} limit).{spill_hint}]",
                    trunc.total_lines,
                    format_size(DEFAULT_MAX_BYTES)
                ));
            }

            if cancelled {
                let text = append_status_line(&output_text, "Command aborted");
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

fn spawn_pipe_reader<R>(
    pipe: Option<R>,
    captured: Arc<Mutex<Vec<u8>>>,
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
                    {
                        let mut cap = captured
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        // 单命令内存缓冲上限 4MB，防止极端刷屏耗尽内存
                        if cap.len() < 4 * 1024 * 1024 {
                            cap.extend_from_slice(slice);
                        }
                    }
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
