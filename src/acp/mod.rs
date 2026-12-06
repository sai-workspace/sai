//! ACP v1 JSON-RPC 2.0 异步客户端（stdio 子进程传输）。

mod elicitation_parse;
mod parse;
pub mod session_tree;
pub mod system_prompt;
mod tool_images;
pub mod tool_norm;
#[cfg(test)]
mod tool_norm_tests;
mod tool_title;
pub mod types;

use std::collections::HashMap;
use std::process::Stdio;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use elicitation_parse::parse_elicitation_request;
pub use parse::decode_acp_cwd;
use parse::{extract_timestamp_field, parse_config_options, parse_session_update};
use tool_norm::{extract_locations, extract_raw_tool_name, normalize_tool_call};
pub use session_tree::{
    SessionTreeNavigated, SessionTreeNode, SessionTreeNodeKind, SessionTreeSnapshot,
};
pub use system_prompt::{SystemPromptSnapshot, ToolDefinitionSnapshot};
pub use types::*;

enum PendingKind {
    Initialize,
    NewSession,
    LoadSession { session_id: String },
    ListSessions,
    Prompt { prompt_id: u64 },
    SetConfigOption,
    SetLegacyModel { model_id: String },
    SetMode,
}

pub struct AcpClient {
    cmd_tx: mpsc::UnboundedSender<AcpCommand>,
    #[cfg_attr(not(unix), allow(dead_code))]
    child_pid: Option<u32>,
}

impl AcpClient {
    #[allow(dead_code)]
    pub fn spawn(
        program: String,
        args: Vec<String>,
        cwd: String,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
    ) -> Result<Self> {
        Self::spawn_with_env(program, args, cwd, Vec::new(), event_tx)
    }

    /// 【ACP 客户端】【带环境变量启动后端】启动 ACP 子进程并注入附加环境变量（用于传递本地控制通道与会话标识）。
    ///
    /// 参数:
    /// - `program`: ACP 后端可执行程序
    /// - `args`: 命令行参数
    /// - `cwd`: 工作目录
    /// - `extra_env`: 附加环境变量键值对
    /// - `event_tx`: ACP 异步事件发送端
    ///
    /// 返回:
    /// - 启动成功返回 `AcpClient`
    pub fn spawn_with_env(
        program: String,
        args: Vec<String>,
        cwd: String,
        extra_env: Vec<(String, String)>,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
    ) -> Result<Self> {
        let mut command = Command::new(&program);
        command
            .args(&args)
            .current_dir(&cwd)
            .envs(extra_env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Unix 下通过 setsid 让 ACP 后端及其派生的后台命令脱离控制终端 /dev/tty，
        // 防止后台子进程访问或争抢前端 TUI 的键盘与鼠标输入流。
        #[cfg(unix)]
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let mut child = command
            .spawn()
            .with_context(|| format!("无法启动 ACP 后端进程：{program} {}", args.join(" ")))?;
        let child_pid = child.id();

        let stdin = child.stdin.take().context("无法获取 ACP stdin")?;
        let stdout = child.stdout.take().context("无法获取 ACP stdout")?;
        let stderr = child.stderr.take().context("无法获取 ACP stderr")?;

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<AcpCommand>();

        // 收集 stderr 最后几行用于诊断
        let stderr_buf = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
        let stderr_clone = stderr_buf.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut guard = stderr_clone.lock().await;
                if guard.len() >= 20 {
                    guard.remove(0);
                }
                guard.push(line);
            }
        });

        tokio::spawn(async move {
            let mut writer = stdin;
            let mut reader = BufReader::new(stdout).lines();
            let mut next_id: u64 = 1;
            let mut pending: HashMap<u64, PendingKind> = HashMap::new();
            let mut legacy_model_option: Option<ConfigOption> = None;

            // 立即发送 initialize 握手
            let init_id = next_id;
            next_id += 1;
            pending.insert(init_id, PendingKind::Initialize);
            let init_req = json!({
                "jsonrpc": "2.0",
                "id": init_id,
                "method": "initialize",
                "params": {
                    "protocolVersion": 1,
                    "clientCapabilities": {
                        "fs": {
                            "readTextFile": true,
                            "writeTextFile": true
                        },
                        "terminal": false,
                        "elicitation": {
                            "form": {}
                        }
                    },
                    "clientInfo": {
                        "name": "sai",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            });
            if send_json(&mut writer, &init_req).await.is_err() {
                let _ = event_tx.send(AcpEvent::Disconnected("ACP 管道写入失败".into()));
                return;
            }

            loop {
                tokio::select! {
                    maybe_cmd = cmd_rx.recv() => {
                        let Some(cmd) = maybe_cmd else { break; };
                        match cmd {
                            AcpCommand::Shutdown => {
                                terminate_process_group(child_pid);
                                let _ = child.kill().await;
                                break;
                            }
                            AcpCommand::NewSession { cwd } => {
                                let id = next_id;
                                next_id += 1;
                                pending.insert(id, PendingKind::NewSession);
                                let req = json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "session/new",
                                    "params": {
                                        "cwd": cwd,
                                        "mcpServers": []
                                    }
                                });
                                let _ = send_json(&mut writer, &req).await;
                            }
                            AcpCommand::LoadSession { session_id, cwd } => {
                                let id = next_id;
                                next_id += 1;
                                pending.insert(id, PendingKind::LoadSession { session_id: session_id.clone() });
                                let req = json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "session/load",
                                    "params": {
                                        "sessionId": session_id,
                                        "cwd": cwd,
                                        "mcpServers": []
                                    }
                                });
                                let _ = send_json(&mut writer, &req).await;
                            }
                            AcpCommand::ListSessions { cwd } => {
                                let id = next_id;
                                next_id += 1;
                                pending.insert(id, PendingKind::ListSessions);
                                let params = match cwd {
                                    Some(c) => json!({ "cwd": c }),
                                    None => json!({}),
                                };
                                let req = json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "session/list",
                                    "params": params
                                });
                                let _ = send_json(&mut writer, &req).await;
                            }
                            AcpCommand::Prompt { prompt_id, session_id, text, images } => {
                                let id = next_id;
                                next_id += 1;
                                pending.insert(id, PendingKind::Prompt { prompt_id });
                                let mut prompt_blocks: Vec<Value> = Vec::with_capacity(images.len() + 1);
                                for img in images {
                                    prompt_blocks.push(json!({
                                        "type": "image",
                                        "mimeType": img.mime_type,
                                        "data": img.base64_data
                                    }));
                                }
                                if !text.trim().is_empty() || prompt_blocks.is_empty() {
                                    prompt_blocks.push(json!({ "type": "text", "text": text }));
                                }
                                let req = json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "session/prompt",
                                    "params": {
                                        "sessionId": session_id,
                                        "prompt": prompt_blocks
                                    }
                                });
                                let _ = send_json(&mut writer, &req).await;
                            }
                            AcpCommand::Cancel { session_id } => {
                                let notif = json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/cancel",
                                    "params": { "sessionId": session_id }
                                });
                                let _ = send_json(&mut writer, &notif).await;
                            }
                            AcpCommand::SetConfigOption { session_id, config_id, value } => {
                                let id = next_id;
                                next_id += 1;
                                // 兼容旧版仅暴露 `models.availableModels` 的 Codex/Claude ACP 后端
                                if config_id == "model" && legacy_model_option.is_some() {
                                    pending.insert(id, PendingKind::SetLegacyModel { model_id: value.clone() });
                                    let req = json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "method": "session/set_model",
                                        "params": {
                                            "sessionId": session_id,
                                            "modelId": value
                                        }
                                    });
                                    let _ = send_json(&mut writer, &req).await;
                                } else {
                                    pending.insert(id, PendingKind::SetConfigOption);
                                    let req = json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "method": "session/set_config_option",
                                        "params": {
                                            "sessionId": session_id,
                                            "configId": config_id,
                                            "value": value
                                        }
                                    });
                                    let _ = send_json(&mut writer, &req).await;
                                }
                            }
                            AcpCommand::SetMode { session_id, mode_id } => {
                                let id = next_id;
                                next_id += 1;
                                pending.insert(id, PendingKind::SetMode);
                                let req = json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": "session/set_mode",
                                    "params": {
                                        "sessionId": session_id,
                                        "modeId": mode_id
                                    }
                                });
                                let _ = send_json(&mut writer, &req).await;
                            }
                            AcpCommand::GoalOp { .. } => {
                                let _ = event_tx.send(AcpEvent::Error(
                                    "当前外部 ACP 后端不支持内置结构化 GoalOp（请直接使用 `/goal` 指令由后端处理）".into(),
                                ));
                            }
                            AcpCommand::InspectSystemPrompt { .. } => {
                                let _ = event_tx.send(AcpEvent::Error(
                                    "当前外部 ACP 后端未暴露内部系统提示词，仅内置内核支持 /system-prompt".into(),
                                ));
                            }
                            AcpCommand::InspectSessionTree { .. }
                            | AcpCommand::NavigateSessionTree { .. }
                            | AcpCommand::ForkSessionFromNode { .. } => {
                                let _ = event_tx.send(AcpEvent::Error(
                                    "当前外部 ACP 后端不支持会话分支树交互跳转，请切换至内置内核".into(),
                                ));
                            }
                            AcpCommand::AnswerPermission { rpc_id, option_id } => {
                                let outcome = match option_id {
                                    Some(opt) => json!({ "outcome": "selected", "optionId": opt }),
                                    None => json!({ "outcome": "cancelled" }),
                                };
                                let resp = json!({
                                    "jsonrpc": "2.0",
                                    "id": rpc_id,
                                    "result": { "outcome": outcome }
                                });
                                let _ = send_json(&mut writer, &resp).await;
                            }
                            AcpCommand::AnswerElicitation { rpc_id, action, content } => {
                                let mut result = serde_json::Map::new();
                                result.insert("action".into(), Value::String(action));
                                if let Some(c) = content {
                                    result.insert("content".into(), c);
                                }
                                let resp = json!({
                                    "jsonrpc": "2.0",
                                    "id": rpc_id,
                                    "result": Value::Object(result)
                                });
                                let _ = send_json(&mut writer, &resp).await;
                            }
                        }
                    }
                    line_res = reader.next_line() => {
                        match line_res {
                            Ok(Some(line)) => {
                                let trimmed = line.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                                    continue;
                                };
                                handle_incoming(
                                    &msg,
                                    &mut pending,
                                    &mut legacy_model_option,
                                    &mut writer,
                                    &event_tx,
                                )
                                .await;
                            }
                            Ok(None) => {
                                let tail = stderr_buf.lock().await.join(" | ");
                                let reason = if tail.is_empty() {
                                    "ACP 后端进程已退出".to_string()
                                } else {
                                    format!("ACP 后端进程已退出: {tail}")
                                };
                                let _ = event_tx.send(AcpEvent::Disconnected(reason));
                                break;
                            }
                            Err(err) => {
                                let _ = event_tx.send(AcpEvent::Disconnected(format!("读取 ACP 输出失败: {err}")));
                                break;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self { cmd_tx, child_pid })
    }

    pub fn send(&self, cmd: AcpCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    #[cfg(test)]
    pub fn dummy_for_test(cmd_tx: mpsc::UnboundedSender<AcpCommand>) -> Self {
        Self {
            cmd_tx,
            child_pid: None,
        }
    }

    /// 优雅终止 ACP 后端及其独立进程组，避免退出客户端后残留后台孤儿进程。
    pub async fn shutdown(&self) {
        // 1. 通知异步任务退出并优先向整个 Unix 进程组发送 SIGTERM
        let _ = self.cmd_tx.send(AcpCommand::Shutdown);
        #[cfg(unix)]
        if let Some(pid) = self.child_pid {
            send_signal_to_group(pid, libc::SIGTERM);
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            send_signal_to_group(pid, libc::SIGKILL);
        }
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        // 兜底释放孤儿 ACP 进程组，防止异常退出或提前丢弃句柄时遗留僵尸后台进程
        let _ = self.cmd_tx.send(AcpCommand::Shutdown);
        terminate_process_group(self.child_pid);
    }
}

/// 终止独立会话进程组（Unix 下 `setsid()` 后的子进程 PID 即为其进程组 ID）。
fn terminate_process_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(p) = pid {
        send_signal_to_group(p, libc::SIGTERM);
    }
    #[cfg(not(unix))]
    let _ = pid;
}

#[cfg(unix)]
fn send_signal_to_group(pid: u32, sig: libc::c_int) {
    if let Ok(pgid) = i32::try_from(pid)
        && pgid > 1
    {
        unsafe {
            let _ = libc::kill(-pgid, sig);
        }
    }
}

async fn send_json(writer: &mut tokio::process::ChildStdin, value: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

async fn handle_incoming(
    msg: &Value,
    pending: &mut HashMap<u64, PendingKind>,
    legacy_model_option: &mut Option<ConfigOption>,
    writer: &mut tokio::process::ChildStdin,
    event_tx: &mpsc::UnboundedSender<AcpEvent>,
) {
    let method = msg.get("method").and_then(Value::as_str);
    let id = msg.get("id");

    match (method, id) {
        // 服务端通知
        (Some("session/update"), None) => {
            let params = &msg["params"];
            let sid = params["sessionId"].as_str().unwrap_or("").to_string();
            if let Some(update) = parse_session_update(&params["update"]) {
                let _ = event_tx.send(AcpEvent::Update {
                    session_id: sid,
                    update,
                });
            }
        }
        // 服务端反向请求
        (Some(m), Some(req_id)) => {
            handle_server_request(m, req_id, &msg["params"], writer, event_tx).await;
        }
        // 对我们请求的响应
        (None, Some(resp_id)) => {
            let Some(num_id) = resp_id.as_u64() else {
                return;
            };
            let Some(kind) = pending.remove(&num_id) else {
                return;
            };
            if let Some(err) = msg.get("error") {
                let message = err["message"]
                    .as_str()
                    .unwrap_or("未知 RPC 错误")
                    .to_string();
                match kind {
                    PendingKind::Prompt { prompt_id } => {
                        let _ = event_tx.send(AcpEvent::PromptRejected { prompt_id, message });
                    }
                    _ => {
                        let _ = event_tx.send(AcpEvent::Error(message));
                    }
                }
                return;
            }
            let result = &msg["result"];
            match kind {
                PendingKind::Initialize => {
                    let info = &result["agentInfo"];
                    let agent_name = info["name"]
                        .as_str()
                        .unwrap_or("ACP Agent")
                        .to_string();
                    let agent_version = info["version"].as_str().unwrap_or("").to_string();
                    let _ = event_tx.send(AcpEvent::Initialized {
                        agent_name,
                        agent_version,
                    });
                }
                PendingKind::NewSession => {
                    let sid = result["sessionId"].as_str().unwrap_or("").to_string();
                    *legacy_model_option = emit_session_ready(sid, result, false, event_tx);
                }
                PendingKind::LoadSession { session_id } => {
                    *legacy_model_option = emit_session_ready(session_id, result, true, event_tx);
                }
                PendingKind::ListSessions => {
                    let sessions = result["sessions"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|s| {
                                    let session_id = s["sessionId"]
                                        .as_str()
                                        .or_else(|| s["id"].as_str())?
                                        .to_string();
                                    let raw_cwd = s["cwd"]
                                        .as_str()
                                        .or_else(|| s["workspace"].as_str())
                                        .or_else(|| s["directory"].as_str())
                                        .or_else(|| s["workingDirectory"].as_str())
                                        .unwrap_or("");
                                    let cwd = decode_acp_cwd(raw_cwd);
                                    let title = s["title"]
                                        .as_str()
                                        .or_else(|| s["name"].as_str())
                                        .unwrap_or("")
                                        .to_string();
                                    let updated_at = extract_timestamp_field(s);
                                    Some(SessionSummary {
                                        session_id,
                                        cwd,
                                        title,
                                        updated_at,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let _ = event_tx.send(AcpEvent::SessionsListed(sessions));
                }
                PendingKind::Prompt { prompt_id } => {
                    let stop_reason = result["stopReason"]
                        .as_str()
                        .unwrap_or("end_turn")
                        .to_string();
                    let usage = result.get("usage").map(|u| TurnUsage {
                        input_tokens: u["inputTokens"].as_u64().unwrap_or(0),
                        output_tokens: u["outputTokens"].as_u64().unwrap_or(0),
                        cached_read_tokens: u["cachedReadTokens"].as_u64().unwrap_or(0),
                        thought_tokens: u["thoughtTokens"].as_u64().unwrap_or(0),
                        total_tokens: u["totalTokens"].as_u64().unwrap_or(0),
                    });
                    let _ = event_tx.send(AcpEvent::PromptFinished {
                        prompt_id,
                        stop_reason,
                        usage,
                    });
                }
                PendingKind::SetConfigOption => {
                    let opts = parse_config_options(&result["configOptions"]);
                    let _ = event_tx.send(AcpEvent::ConfigUpdated(opts));
                }
                PendingKind::SetLegacyModel { model_id } => {
                    if let Some(opt) = legacy_model_option.as_mut() {
                        opt.current_value = model_id;
                        let _ = event_tx.send(AcpEvent::ConfigUpdated(vec![opt.clone()]));
                    }
                }
                PendingKind::SetMode => {}
            }
        }
        _ => {}
    }
}

fn emit_session_ready(
    session_id: String,
    result: &Value,
    is_load: bool,
    event_tx: &mpsc::UnboundedSender<AcpEvent>,
) -> Option<ConfigOption> {
    let mut config_options = parse_config_options(&result["configOptions"]);
    let modes = result["modes"]["availableModes"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    Some(ModeInfo {
                        id: m["id"].as_str()?.to_string(),
                        name: m["name"].as_str().unwrap_or("").to_string(),
                        description: m["description"].as_str().unwrap_or("").to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let current_mode = result["modes"]["currentModeId"]
        .as_str()
        .map(String::from)
        .or_else(|| {
            config_options
                .iter()
                .find(|c| c.id == "mode" || c.category == "mode")
                .map(|c| c.current_value.clone())
        });
    let current_model_id = result["models"]["currentModelId"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let current_model_name = result["models"]["availableModels"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|m| m["modelId"].as_str() == Some(current_model_id.as_str()))
                .and_then(|m| m["name"].as_str())
                .map(String::from)
        });
    // 若后端仅通过 `models.availableModels` 返回模型列表而未放入 `configOptions`，自动合成模型配置项
    let mut legacy_model_opt = None;
    let has_model_opt = config_options
        .iter()
        .any(|c| c.id == "model" || c.category == "model");
    if !has_model_opt
        && let Some(arr) = result["models"]["availableModels"].as_array()
    {
        let choices: Vec<ConfigChoice> = arr
            .iter()
            .filter_map(|m| {
                let value = m["modelId"].as_str().or_else(|| m["id"].as_str())?.to_string();
                let name = m["name"].as_str().unwrap_or(&value).to_string();
                let description = m["description"].as_str().unwrap_or("").to_string();
                Some(ConfigChoice {
                    value,
                    name,
                    description,
                })
            })
            .collect();
        if !choices.is_empty() {
            let opt = ConfigOption {
                id: "model".into(),
                name: "Model".into(),
                category: "model".into(),
                current_value: current_model_id,
                options: choices,
            };
            config_options.push(opt.clone());
            legacy_model_opt = Some(opt);
        }
    }
    let tier = result["_meta"]["antigravity"]["tier"]["name"]
        .as_str()
        .map(String::from);

    let _ = event_tx.send(AcpEvent::SessionReady {
        session_id,
        config_options,
        modes,
        current_mode,
        current_model_name,
        tier,
        is_load,
    });
    legacy_model_opt
}

async fn handle_server_request(
    method: &str,
    req_id: &Value,
    params: &Value,
    writer: &mut tokio::process::ChildStdin,
    event_tx: &mpsc::UnboundedSender<AcpEvent>,
) {
    match method {
        "session/request_permission" => {
            let session_id = params["sessionId"].as_str().unwrap_or("").to_string();
            let tc = &params["toolCall"];
            let tool_call_id = tc["toolCallId"].as_str().unwrap_or("").to_string();
            let raw_input = tc.get("rawInput").or_else(|| tc.get("args")).cloned();
            let locations = extract_locations(tc);
            let raw_name = extract_raw_tool_name(tc);
            let is_mcp_meta = tc
                .pointer("/_meta/is_mcp_tool_call")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let norm = normalize_tool_call(
                raw_name.as_deref(),
                tc["kind"].as_str(),
                tc["title"].as_str(),
                raw_input.as_ref(),
                &locations,
                &[],
                is_mcp_meta,
            );
            let title = if norm.title.trim().is_empty() || norm.title == "tool" {
                "工具权限确认".to_string()
            } else {
                norm.title
            };
            let kind = norm.kind;
            let options = params["options"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|o| {
                            Some(PermissionOption {
                                option_id: o["optionId"].as_str()?.to_string(),
                                name: o["name"].as_str().unwrap_or("").to_string(),
                                kind: o["kind"].as_str().unwrap_or("").to_string(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let _ = event_tx.send(AcpEvent::PermissionRequested(PermissionRequest {
                rpc_id: req_id.clone(),
                session_id,
                tool_call_id,
                title,
                kind,
                raw_input,
                options,
                audit_escalation: None,
            }));
        }
        "elicitation/create" => {
            let req = parse_elicitation_request(req_id, params);
            let _ = event_tx.send(AcpEvent::ElicitationRequested(req));
        }
        "fs/read_text_file" => {
            let path = params["path"].as_str().unwrap_or("");
            let resp = match tokio::fs::read_to_string(path).await {
                Ok(content) => json!({ "jsonrpc": "2.0", "id": req_id, "result": { "content": content } }),
                Err(e) => json!({ "jsonrpc": "2.0", "id": req_id, "error": { "code": -32000, "message": e.to_string() } }),
            };
            let _ = send_json(writer, &resp).await;
        }
        "fs/write_text_file" => {
            let path = params["path"].as_str().unwrap_or("");
            let content = params["content"].as_str().unwrap_or("");
            let resp = match tokio::fs::write(path, content).await {
                Ok(()) => json!({ "jsonrpc": "2.0", "id": req_id, "result": {} }),
                Err(e) => json!({ "jsonrpc": "2.0", "id": req_id, "error": { "code": -32000, "message": e.to_string() } }),
            };
            let _ = send_json(writer, &resp).await;
        }
        _ => {
            let resp = json!({ "jsonrpc": "2.0", "id": req_id, "error": { "code": -32601, "message": format!("Unsupported client method: {method}") } });
            let _ = send_json(writer, &resp).await;
        }
    }
}
