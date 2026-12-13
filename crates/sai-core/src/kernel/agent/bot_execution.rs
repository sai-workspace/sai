//! 【个人助手】【让出前台】限制 Bot 主循环中的等待，保留独立 Worker 及普通会话的执行语义。

use std::future::Future;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::watch;

use crate::kernel::tools::{KernelTool, ToolContext, ToolOutput, UserSteerSignal};

/// 【个人助手】【工具参数】接收工具名称和已审批的参数，只缩短等待时间，不改动命令、目标或硬超时。
fn nonblocking_args(name: &str, mut args: Value) -> Value {
    if !args.is_object() {
        return args;
    }
    let action = args["action"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match name {
        "bash" => {
            // 1. 快命令直接返回，超时交给原有后台管理器，显式 timeout 仍是进程总时限
            args["background"] = json!(true);
            let wait = args["wait_seconds"].as_f64().unwrap_or(0.15);
            args["wait_seconds"] = json!(wait.min(0.15));
        }
        "worker" => {
            args["wait"] = json!(false);
            if action == "wait" {
                args["action"] = if args["target"]
                    .as_str()
                    .is_some_and(|t| !t.trim().is_empty())
                {
                    json!("status")
                } else {
                    json!("list")
                };
            }
        }
        "manage_task" if action == "wait" => args["action"] = json!("status"),
        "exec" | "wait" => {
            args["yield_time_ms"] = json!(args["yield_time_ms"].as_u64().unwrap_or(100).min(100));
        }
        _ => {}
    }
    args
}

/// 【个人助手】【可中断等待】接收异步操作、插话信号、取消信号和总时限，返回操作结果或中断原因。
pub(super) async fn responsive<T>(
    task: impl Future<Output = T>,
    mut steer: UserSteerSignal,
    mut cancel: watch::Receiver<bool>,
    limit: Duration,
) -> Result<T, &'static str> {
    tokio::select! {
        biased;
        _ = cancel.wait_for(|v| *v) => Err("当前操作已取消"),
        _ = steer.wait_triggered(Duration::ZERO) => Err("已收到新消息，结束等待并优先处理用户输入"),
        result = tokio::time::timeout(limit, task) => result.map_err(|_| "操作等待超时，请检查状态，勿重复提交"),
    }
}

/// 【个人助手】【执行工具】接收工具、编号、参数、上下文和预检时选定的隔离方式，返回即时结果或后台任务。
pub(super) async fn execute(
    tool: &dyn KernelTool,
    call_id: &str,
    args: Value,
    ctx: ToolContext,
    isolated_shell: bool,
) -> ToolOutput {
    let name = tool.name();
    let args = nonblocking_args(name, args);
    // 1. Bash 自己管理进程组、取消和后台移交，不能直接丢弃执行进程的 Future
    if name == "bash" {
        if ctx.background_tasks.is_none() {
            return ToolOutput::err_text("后台管理器未就绪，未启动命令");
        }
        return crate::kernel::tools::bash::BashTool::run(call_id, args, ctx, isolated_shell).await;
    }
    // 2. 工具交互时保持输入通道畅通，切换话题不会默认批准任何操作
    let limit = Duration::from_secs(if name == "ask_user" { 300 } else { 30 });
    let cancel = ctx.cancel.clone();
    let Some(steer) = ctx.user_steer.clone() else {
        return ToolOutput::err_text("插话监听未就绪，未启动工具");
    };
    responsive(tool.execute(call_id, args, ctx), steer, cancel, limit)
        .await
        .unwrap_or_else(ToolOutput::err_text)
}

/// 【个人助手】【准备回合】接收准备任务、Bot 标记及队列，插话或取消时返回默认值，普通会话正常执行。
pub(super) async fn prepare<T: Default>(
    task: impl Future<Output = T>,
    is_bot: bool,
    queues: &super::TurnQueues,
    cancel: &watch::Receiver<bool>,
) -> T {
    if !is_bot {
        return task.await;
    }
    let steer = UserSteerSignal::new(
        queues.subscribe_user_steer(),
        queues.has_pending_user_steer(),
    );
    responsive(task, steer, cancel.clone(), Duration::from_secs(30))
        .await
        .unwrap_or_default()
}

/// 【个人助手】【等待模型】接收模型请求、插话信号和取消信号，返回模型回复或需要重新调度的原因。
pub(super) async fn stream<T>(
    task: impl Future<Output = T>,
    mut steer: UserSteerSignal,
    mut cancel: watch::Receiver<bool>,
) -> Result<T, &'static str> {
    // 1. 新消息先于旧模型流的下一个片段生效，旧回复不能被拼到插话之后
    tokio::select! {
        biased;
        _ = cancel.wait_for(|v| *v) => Err("已停止生成"),
        _ = steer.wait_triggered(Duration::ZERO) => Err("已收到新消息"),
        result = tokio::time::timeout(Duration::from_secs(180), task) => result.map_err(|_| "模型响应超时"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【个人助手】【等待上限】无参数，验证显式长等待不能占用主循环且不丢失进程硬超时。
    #[test]
    fn bot_waits_are_bounded() {
        let args = nonblocking_args(
            "bash",
            json!({"command":"echo hello","timeout":120,"wait_seconds":600,"background":false}),
        );
        assert_eq!(
            args,
            json!({"command":"echo hello","timeout":120,"wait_seconds":0.15,"background":true})
        );
        for action in ["spawn", "send", "attach"] {
            let args = nonblocking_args("worker", json!({"action":action,"wait":true}));
            assert_eq!(args["wait"], false);
        }
        assert_eq!(
            nonblocking_args("worker", json!({"action":" WAIT ","target":"w-1"}))["action"],
            "status"
        );
        assert_eq!(
            nonblocking_args("worker", json!({"action":"wait","group":"x"}))["action"],
            "list"
        );
        assert_eq!(
            nonblocking_args("manage_task", json!({"action":"wait","task_id":"bg-1"}))["action"],
            "status"
        );
        assert_eq!(
            nonblocking_args("wait", json!({"yield_time_ms":99999}))["yield_time_ms"],
            100
        );
    }

    /// 【个人助手】【插话测试】无参数，验证挂起请求收到真实用户消息后立即让出执行权。
    #[tokio::test]
    async fn steer_releases_blocked_request() {
        let (tx, rx) = watch::channel(0);
        let (_cancel, cancel) = watch::channel(false);
        let signal = UserSteerSignal::new(rx, false);
        tx.send_modify(|n| *n += 1);
        let wait = responsive(
            std::future::pending::<()>(),
            signal,
            cancel,
            Duration::from_secs(300),
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(1), wait)
                .await
                .unwrap()
                .is_err()
        );
    }

    /// 【个人助手】【后台命令】无参数，实际启动长命令，验证前台快速返回、可查询并可停止。
    #[cfg(unix)]
    #[tokio::test]
    async fn explicit_timeout_does_not_block_bot() {
        use crate::kernel::tests_unit_helpers::make_tool_ctx;
        use crate::kernel::tools::{background::BackgroundTaskManager, bash::BashTool};
        let (events, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (done, _done_rx) = tokio::sync::mpsc::unbounded_channel();
        let manager = BackgroundTaskManager::new(events, done);
        let mut ctx = make_tool_ctx(std::env::temp_dir());
        let (_cancel, cancel) = watch::channel(false);
        ctx.cancel = cancel;
        ctx.background_tasks = Some(manager.clone());
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            execute(
                &BashTool,
                "long",
                json!({"command":"sleep 10","timeout":30,"wait_seconds":10}),
                ctx,
                false,
            ),
        )
        .await
        .unwrap();
        assert!(
            result.keep_open && !result.is_error,
            "{:?}",
            result.display_output
        );
        manager.stop_all().await;
    }
}

/// 【个人助手】【图文顺序】把尾部内核提示放在图片消息前，确保最后一条用户消息包含图片
///
/// 参数 messages 是本次调用的上下文副本，不改变持久化记录
pub(super) fn keep_image_prompt_last(messages: &mut [crate::kernel::ai::LlmMessage]) {
    use super::runtime_context::is_internal_context_message;
    use crate::kernel::ai::{ContentBlock, LlmMessage};

    // 1. 只跨过连续的内部说明，遇到助手回复、工具结果或用户新问题时停止
    for (index, message) in messages.iter().enumerate().rev() {
        let LlmMessage::User { content, .. } = message else {
            return;
        };
        if content
            .iter()
            .any(|block| matches!(block, ContentBlock::Image { .. }))
        {
            messages[index..].rotate_left(1);
            return;
        }
        if !matches!(content.as_slice(), [ContentBlock::Text { text }] if is_internal_context_message(text))
        {
            return;
        }
    }
}

/// 【个人助手】【多模态请求】验证路由提示不占据最后一条图文输入，用户追问保持原顺序
#[test]
fn image_prompt_follows_routing_hints_but_not_later_questions() {
    use crate::kernel::ai::{ContentBlock, LlmMessage};
    use crate::kernel::build_user_llm_message;
    let image = build_user_llm_message(
        "识别".into(),
        vec![crate::acp::ImagePayload {
            mime_type: "image/png".into(),
            base64_data: "AQID".into(),
        }],
    );
    let route = build_user_llm_message("<jev-preselect>tips</jev-preselect>".into(), vec![]);
    let mut inputs = vec![image.clone(), route.clone()];
    keep_image_prompt_last(&mut inputs);
    assert!(
        matches!(&inputs[1],LlmMessage::User{content,..} if matches!(content.last(),Some(ContentBlock::Image{..})))
    );
    let follow = build_user_llm_message("新的问题".into(), vec![]);
    let mut inputs = vec![image, route, follow];
    keep_image_prompt_last(&mut inputs);
    assert!(
        matches!(&inputs[2],LlmMessage::User{content,..} if matches!(&content[0],ContentBlock::Text{text} if text=="新的问题"))
    );
}
