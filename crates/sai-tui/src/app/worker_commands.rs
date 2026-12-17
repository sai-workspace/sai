//! 【Worker 编排】【TUI `/worker` 斜杠命令】解析并分发 `/worker attach`、`/worker detach`、
//! `/worker list` 与 `/worker help` 本地交互指令。

use crate::transcript::short_id;
use crate::worker::{
    WorkerControlCall, WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse, WorkerSummary,
    worker_slot_key,
};

use super::App;
use super::sidebar_scope::parent_matches_bot;
use super::worker_convert::AttachSessionParams;

impl App {
    /// 【Worker 编排】【处理 TUI `/worker` 斜杠命令】支持 `/worker attach`、`/worker detach` 与 `/worker list`。
    ///
    /// 参数:
    /// - `arg`: `/worker` 之后的用户原始参数字符串
    pub(super) fn handle_worker_command(&mut self, arg: &str) {
        let tokens = split_command_tokens(arg);
        let sub = tokens
            .first()
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        match sub.as_str() {
            "" | "help" | "-h" | "--help" => {
                let usage = "用法: /worker send <target> <prompt> | /worker detach [target] | /worker attach [session_id] [--parent <id>] [--name <名>] [--role <角色>] [--group <组>] [--permission ask|readonly|auto|deny] [--readonly] [--scope <目录>] [--timeout <秒>] [--oneshot] [--prompt <指令>] | /worker list";
                self.transcript.push_notice(usage.to_string(), false);
                self.toast("已输出 /worker 命令用法", false);
            }
            "send" => self.worker_send_command(arg),
            "detach" => {
                let target = tokens.get(1).map(String::as_str);
                if let WorkerRpcResponse::Err { message } = self.detach_worker_to_session(target) {
                    self.toast(message, true);
                }
            }
            "list" => {
                let list = self.collect_worker_summaries(false);
                if list.is_empty() {
                    self.toast("当前暂无 Worker 会话", false);
                } else {
                    let lines: Vec<String> = list
                        .iter()
                        .map(|w| {
                            format!(
                                "{} [{}] {} backend={} perm={} parent={}",
                                w.worker_id,
                                w.status,
                                w.name,
                                w.acp,
                                w.permission.as_str(),
                                short_id(&w.parent_session_id)
                            )
                        })
                        .collect();
                    self.transcript
                        .push_notice(format!("当前 Worker 列表:\n{}", lines.join("\n")), false);
                    self.toast(format!("共 {} 个 Worker 会话", list.len()), false);
                }
            }
            "attach" => match parse_tui_attach_args(&tokens[1..], self.active_slot_key()) {
                Ok(params) => {
                    if let WorkerRpcResponse::Err { message } =
                        self.handle_worker_attach(params, None)
                    {
                        self.toast(message, true);
                    }
                }
                Err(err) => self.toast(err, true),
            },
            other => {
                self.toast(
                    format!(
                        "未知 /worker 子命令 `{other}`，支持: send | attach | detach | list | help"
                    ),
                    true,
                );
            }
        }
    }

    /// 【Worker 编排】【命令发送】从 arg 读取目标与指令原文，按当前会话选择守护进程或本地运行时
    fn worker_send_command(&mut self, arg: &str) {
        // 1. 【Worker 编排】【解析指令】保留消息中的引号、换行和空格
        let args = arg
            .trim_start()
            .split_once(char::is_whitespace)
            .map_or("", |(_, rest)| rest.trim_start());
        let Some((target, prompt)) = args
            .split_once(char::is_whitespace)
            .filter(|(_, s)| !s.trim().is_empty())
        else {
            self.toast("用法: /worker send <target> <prompt>", true);
            return;
        };
        let prompt = prompt.trim_start().to_owned();
        // 2. 【常驻 Bot】【限定目标】优先精确编号，名称重复时要求指定编号
        let bot = self.current_bot_id();
        let local;
        let workers = if let Some(id) = &bot {
            self.personal_live
                .cached_bot_workers
                .get(id)
                .map_or(&[][..], Vec::as_slice)
        } else {
            local = self.collect_worker_summaries(false);
            &local
        };
        let mut owned = workers.iter().filter(|w| {
            bot.as_deref()
                .is_none_or(|id| parent_matches_bot(&w.parent_session_id, id))
        });
        let mut names = owned
            .clone()
            .filter(|w| w.name.eq_ignore_ascii_case(target));
        let worker = owned
            .find(|w| w.worker_id.eq_ignore_ascii_case(target))
            .or_else(|| {
                if WorkerSummary::is_reserved_id(target) {
                    return None;
                }
                let first = names.next()?;
                names.next().is_none().then_some(first)
            });
        let Some(worker) = worker.filter(|w| w.is_interactive()) else {
            self.toast("请指定当前会话下唯一且未关闭的 Worker 编号", true);
            return;
        };
        if let Some(bot) = bot {
            self.send_daemon_worker(bot, worker.worker_id.clone(), prompt, None);
            return;
        }
        let target = worker_slot_key(&worker.worker_id);
        // 3. 【Worker 编排】【本地发送】复用非阻塞控制请求，不修改主会话正文
        let (reply, mut rx) = tokio::sync::oneshot::channel();
        self.handle_worker_control_call(WorkerControlCall {
            request: WorkerRpcRequest::Send {
                target,
                prompt,
                timeout_secs: None,
                wait: false,
            },
            reply,
        });
        match rx.try_recv() {
            Ok(WorkerRpcResponse::Ok { message, .. }) => self.toast(message, false),
            Ok(WorkerRpcResponse::Err { message }) => self.toast(message, true),
            _ => self.toast("未收到 Worker 发送结果", true),
        }
    }
}

/// 解析 TUI `/worker attach` 参数序列为 `AttachSessionParams`。
///
/// 参数:
/// - `args`: 去掉 `attach` 子命令后的词法切片
/// - `current_slot_key`: 当前前台会话槽位键（用作默认父会话）
///
/// 返回:
/// - 合法参数返回 `Ok(AttachSessionParams)`，语法错误返回中文提示
fn parse_tui_attach_args(
    args: &[String],
    current_slot_key: Option<String>,
) -> Result<AttachSessionParams, String> {
    let mut target_pos: Option<String> = None;
    let mut parent: Option<String> = None;
    let mut name: Option<String> = None;
    let mut role: Option<String> = None;
    let mut group: Option<String> = None;
    let mut prompt: Option<String> = None;
    let mut permission: Option<WorkerPermissionPolicy> = None;
    let mut readonly = false;
    let mut scope: Option<String> = None;
    let mut timeout_secs: Option<u64> = None;
    let mut oneshot = false;

    let mut idx = 0usize;
    while idx < args.len() {
        let tok = &args[idx];
        match tok.as_str() {
            "--parent" | "-p" => {
                idx += 1;
                parent = Some(
                    args.get(idx)
                        .ok_or_else(|| "--parent 缺少父会话 ID".to_string())?
                        .clone(),
                );
            }
            "--name" | "-n" => {
                idx += 1;
                name = Some(
                    args.get(idx)
                        .ok_or_else(|| "--name 缺少 Worker 名称".to_string())?
                        .clone(),
                );
            }
            "--role" | "-r" => {
                idx += 1;
                role = Some(
                    args.get(idx)
                        .ok_or_else(|| "--role 缺少角色名称".to_string())?
                        .clone(),
                );
            }
            "--group" | "-g" => {
                idx += 1;
                group = Some(
                    args.get(idx)
                        .ok_or_else(|| "--group 缺少分组名称".to_string())?
                        .clone(),
                );
            }
            "--permission" => {
                idx += 1;
                let raw = args.get(idx).ok_or_else(|| {
                    "--permission 缺少策略值（ask|readonly|auto|deny）".to_string()
                })?;
                permission = Some(parse_permission_policy(raw)?);
            }
            "--readonly" => readonly = true,
            "--scope" => {
                idx += 1;
                scope = Some(
                    args.get(idx)
                        .ok_or_else(|| "--scope 缺少目录路径".to_string())?
                        .clone(),
                );
            }
            "--timeout" => {
                idx += 1;
                let raw = args
                    .get(idx)
                    .ok_or_else(|| "--timeout 缺少秒数".to_string())?;
                let secs = raw
                    .parse::<u64>()
                    .map_err(|_| format!("无效的超时秒数: {raw}"))?;
                timeout_secs = Some(secs);
            }
            "--oneshot" => oneshot = true,
            "--prompt" => {
                idx += 1;
                prompt = Some(
                    args.get(idx)
                        .ok_or_else(|| "--prompt 缺少任务文本".to_string())?
                        .clone(),
                );
            }
            flag if flag.starts_with('-') => {
                return Err(format!("未知选项 `{flag}`"));
            }
            positional => {
                if target_pos.is_some() {
                    return Err(format!(
                        "多余的位置参数 `{positional}`（请用 --prompt 传入指令）"
                    ));
                }
                target_pos = Some(positional.to_string());
            }
        }
        idx += 1;
    }

    // 1. 未传位置目标但指定了 `--parent`：纳管当前前台会话为该父会话的 Worker
    // 2. 传了位置目标且未指定 `--parent`：默认归属到当前前台会话
    let (target_session, parent_session_id) = match (target_pos, parent) {
        (None, Some(p)) => ("current".to_string(), Some(p)),
        (None, None) => {
            return Err(
                "用法: /worker attach <session_id> [--parent <id>] ... 或 /worker attach --parent <父会话ID> ...".into(),
            );
        }
        (Some(t), Some(p)) => (t, Some(p)),
        (Some(t), None) => (t, current_slot_key),
    };

    Ok(AttachSessionParams {
        target_session,
        parent_session_id,
        name,
        role,
        group,
        prompt,
        permission,
        readonly,
        scope,
        timeout_secs,
        oneshot,
        wait: false,
        caller_depth: 0,
        from_cli: false,
    })
}

fn parse_permission_policy(raw: &str) -> Result<WorkerPermissionPolicy, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ask" => Ok(WorkerPermissionPolicy::Ask),
        "readonly" | "ro" => Ok(WorkerPermissionPolicy::Readonly),
        "auto" => Ok(WorkerPermissionPolicy::Auto),
        "deny" => Ok(WorkerPermissionPolicy::Deny),
        other => Err(format!(
            "未知权限策略 `{other}`，可选值: ask / readonly / auto / deny"
        )),
    }
}

/// 按空白拆解命令参数，支持单引号、双引号与反斜杠转义（用于 `/worker attach --prompt "..."`）。
///
/// 参数:
/// - `input`: 命令参数原文
///
/// 返回:
/// - 切分后的参数列表
fn split_command_tokens(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in input.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}
