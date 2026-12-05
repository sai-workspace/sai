//! 【内置内核】【斜杠命令处理器】处理内置内核专属斜杠指令（`/compact`、`/tree`、`/fork`、`/session`），
//! 并向前端回报命令补全清单与执行结果。

use std::sync::Arc;

use tokio::sync::{Mutex as AsyncMutex, watch};

use crate::acp::{AcpEvent, SessionUpdate, SlashCommandInfo};

use super::agent::BuiltinSession;
use super::agent::loop_runner::{LoopRuntime, persist_entry_best_effort};
use super::agent::prompt::load_configured_instruction_file;
use super::context_budget::format_context_tokens;
use super::session::SessionEntryKind;
use super::session::compaction::run_compaction;
use super::session::jsonl_store::JsonlSessionStore;

/// 返回内置内核对外暴露的斜杠指令列表（用于补全提示）。
pub(super) fn kernel_slash_commands() -> Vec<SlashCommandInfo> {
    vec![
        SlashCommandInfo {
            name: "compact".into(),
            description: "手动压缩当前会话上下文（可选附带保留重点说明）".into(),
        },
        SlashCommandInfo {
            name: "tree".into(),
            description: "查看树状分支或跳转至历史节点 (/tree [节点ID前缀|root])".into(),
        },
        SlashCommandInfo {
            name: "fork".into(),
            description: "从当前或指定节点分叉出独立新会话 (/fork [节点ID前缀])".into(),
        },
        SlashCommandInfo {
            name: "session".into(),
            description: "查看当前内置会话统计、持久化路径与累计费用".into(),
        },
    ]
}

/// 判断用户输入的文本是否命中内置内核专属斜杠命令。
pub(super) fn is_kernel_slash_command(text: &str) -> bool {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix('/') else {
        return false;
    };
    let cmd = rest.split_whitespace().next().unwrap_or("");
    matches!(cmd, "compact" | "tree" | "fork" | "session")
}

/// 【内置内核】【执行内核斜杠命令】处理 `/session`、`/tree`、`/fork`、`/compact` 并结算 `prompt_id`。
pub(super) async fn handle_kernel_slash_command(
    runtime: LoopRuntime,
    session: Arc<AsyncMutex<BuiltinSession>>,
    store: Option<JsonlSessionStore>,
    session_id: String,
    prompt_id: u64,
    raw_text: String,
) {
    let trimmed = raw_text.trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let arg = parts.next().map(str::trim).unwrap_or("");

    let reply = match cmd {
        "/session" => {
            let guard = session.lock().await;
            let base = guard.tree.stats_summary(guard.file_path.as_deref());
            let eff_thinking = guard.model.clamp_thinking(guard.thinking);
            let wire_preview = guard.model.thinking_wire_preview(eff_thinking);
            let instr = match runtime.instruction_file.as_deref() {
                Some(cfg_path) => match load_configured_instruction_file(
                    cfg_path,
                    std::path::Path::new(&guard.cwd),
                ) {
                    Some((resolved, text)) => {
                        format!("`{}`（{} 字符）", resolved.display(), text.chars().count())
                    }
                    None => format!("`{}`（文件不存在或为空）", cfg_path.display()),
                },
                None => "未配置".to_string(),
            };
            let bg_summary = runtime.background_tasks.running_summary_for_session(&session_id);
            let eff_ctx = guard.model.effective_context_window();
            let ctx_summary = match guard.model.context_limit.filter(|&v| v > 0) {
                Some(_) if eff_ctx < guard.model.context_window => format!(
                    "`{}`（上限覆盖 · 模型容量 `{}`）",
                    format_context_tokens(eff_ctx),
                    format_context_tokens(guard.model.context_window)
                ),
                _ => format!("`{}`（模型最大容量）", format_context_tokens(eff_ctx)),
            };
            format!(
                "{base}\n- 激活模型：`{}`（协议 `{}` · reasoning={}）\n- 思考等级：`{}`（请求字段：{wire_preview}）\n- 上下文窗口：{ctx_summary}\n- 执行模式：`{}`\n- 后台任务：{bg_summary}\n- 指令注入文件：{instr}",
                guard.model.full_key(),
                guard.model.api.as_str(),
                guard.model.reasoning,
                eff_thinking.as_str(),
                guard.mode.as_str()
            )
        }
        "/tree" => {
            let mut guard = session.lock().await;
            if arg.is_empty() {
                guard.tree.render_tree_outline()
            } else {
                match guard.tree.navigate_to(arg) {
                    Ok(leaf_entry) => {
                        persist_entry_best_effort(&store, guard.file_path.as_deref(), &leaf_entry);
                        let est = guard.tree.estimate_context_tokens();
                        let _ = runtime.event_tx.send(AcpEvent::Update {
                            session_id: session_id.clone(),
                            update: SessionUpdate::Usage {
                                used: est,
                                size: guard.model.effective_context_window(),
                            },
                        });
                        format!(
                            "已切换当前激活分支至节点 `{}`。\n\n{}",
                            guard.tree.leaf_id.as_deref().unwrap_or("root"),
                            guard.tree.render_tree_outline()
                        )
                    }
                    Err(err) => format!("分支切换失败：{err}"),
                }
            }
        }
        "/fork" => {
            let guard = session.lock().await;
            let cwd = guard.cwd.clone();
            match guard.tree.fork_from((!arg.is_empty()).then_some(arg), cwd) {
                Ok(forked) => {
                    let forked_id = forked.header.id.clone();
                    match store.as_ref().map(|s| s.create(&forked)) {
                        Some(Ok(path)) => {
                            let list = store
                                .as_ref()
                                .map(|s| s.list(None))
                                .unwrap_or_default();
                            let _ = runtime.event_tx.send(AcpEvent::SessionsListed(list));
                            format!(
                                "已分叉生成新会话 `{forked_id}`（已落盘至 {}）。\n可执行 `/resume` 切换进入该分叉会话。",
                                path.display()
                            )
                        }
                        Some(Err(err)) => format!("分叉落盘失败：{err}"),
                        None => "当前为临时内存模式，未启用磁盘会话持久化，无法落盘分叉。".into(),
                    }
                }
                Err(err) => format!("分叉失败：{err}"),
            }
        }
        "/compact" => {
            let (model, snapshot) = {
                let guard = session.lock().await;
                (guard.model.clone(), guard.tree.clone())
            };
            let (_cancel_tx, cancel_rx) = watch::channel(false);
            let instructions = (!arg.is_empty()).then_some(arg);
            match run_compaction(
                runtime.llm.as_ref(),
                &model,
                &snapshot,
                runtime.compaction,
                instructions,
                cancel_rx,
            )
            .await
            {
                Ok(output) => {
                    let mut guard = session.lock().await;
                    let before = output.tokens_before;
                    let entry = guard.tree.append(SessionEntryKind::Compaction {
                        summary: output.summary.clone(),
                        first_kept_entry_id: output.first_kept_entry_id,
                        tokens_before: before,
                        read_files: output.read_files,
                        modified_files: output.modified_files,
                    });
                    persist_entry_best_effort(&store, guard.file_path.as_deref(), &entry);
                    let after = guard.tree.estimate_context_tokens();
                    let _ = runtime.event_tx.send(AcpEvent::Update {
                        session_id: session_id.clone(),
                        update: SessionUpdate::Usage {
                            used: after,
                            size: guard.model.effective_context_window(),
                        },
                    });
                    format!(
                        "上下文压缩完成：约 {before} tokens -> ~{after} tokens。\n\n{}",
                        output.summary
                    )
                }
                Err(err) => format!("上下文压缩未执行：{err}"),
            }
        }
        _ => String::new(),
    };

    if !reply.is_empty() {
        let _ = runtime.event_tx.send(AcpEvent::Update {
            session_id,
            update: SessionUpdate::AgentMessageChunk(reply),
        });
    }
    let _ = runtime.event_tx.send(AcpEvent::PromptFinished {
        prompt_id,
        stop_reason: "end_turn".into(),
        usage: None,
    });
}
