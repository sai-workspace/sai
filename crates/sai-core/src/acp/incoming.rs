//! ACP 服务端推送通知、RPC 响应与反向请求处理器。

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::PendingKind;
use super::quota::{QuotaError, QuotaStatus, QuotaTransport};
use super::elicitation_parse::parse_elicitation_request;
use super::parse::{decode_acp_cwd, extract_timestamp_field, parse_config_options, parse_session_update};
use super::process::send_json;
use super::tool_norm::{extract_locations, extract_raw_tool_name, normalize_tool_call};
use super::types::*;

/// 分发从 ACP 后端 stdout 读取的单条 JSON-RPC 2.0 报文。
pub(super) async fn handle_incoming(
    msg: &Value,
    pending: &mut HashMap<u64, PendingKind>,
    legacy_model_option: &mut Option<ConfigOption>,
    writer: &mut tokio::process::ChildStdin,
    event_tx: &mpsc::UnboundedSender<AcpEvent>,
    quota: &QuotaTransport,
) {
    let method = msg.get("method").and_then(Value::as_str);
    let id = msg.get("id");

    match (method, id) {
        (Some("quota/status_update"), None) => quota.publish(&msg["params"]),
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
        (Some(m), Some(req_id)) => {
            handle_server_request(m, req_id, &msg["params"], writer, event_tx).await;
        }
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
                    PendingKind::QuotaStatus(reply) => {
                        let _ = reply.send(Err(QuotaError::from_rpc(err)));
                    }
                    PendingKind::Prompt { prompt_id } => {
                        let _ = event_tx.send(AcpEvent::PromptRejected { prompt_id, message });
                    }
                    _ => {
                        let _ = event_tx.send(AcpEvent::Error(message));
                    }
                }
                return;
            }
            if matches!(kind, PendingKind::Initialize) {
                quota.initialize(&msg["result"]);
            }
            handle_rpc_result(kind, &msg["result"], legacy_model_option, event_tx);
        }
        _ => {}
    }
}

fn handle_rpc_result(
    kind: PendingKind,
    result: &Value,
    legacy_model_option: &mut Option<ConfigOption>,
    event_tx: &mpsc::UnboundedSender<AcpEvent>,
) {
    match kind {
        PendingKind::Initialize => {
            let info = &result["agentInfo"];
            let agent_name = info["name"].as_str().unwrap_or("ACP Agent").to_string();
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
                            let backend = s["backend"]
                                .as_str()
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            let parent_session_id = s["parentSessionId"]
                                .as_str()
                                .or_else(|| s["parent_session_id"].as_str())
                                .or_else(|| s["parentSession"].as_str())
                                .map(str::trim)
                                .filter(|v| !v.is_empty())
                                .map(ToOwned::to_owned);
                            Some(SessionSummary {
                                session_id,
                                cwd,
                                title,
                                updated_at,
                                backend,
                                parent_session_id,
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
        PendingKind::QuotaStatus(reply) => {
            let status = QuotaStatus::deserialize(result).map_err(|_| QuotaError::InvalidResponse);
            let _ = reply.send(status);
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
                let value = m["modelId"]
                    .as_str()
                    .or_else(|| m["id"].as_str())?
                    .to_string();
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
