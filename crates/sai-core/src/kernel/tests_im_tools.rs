//! 【内置内核】【文件外发测试】使用内存通道验证参数、宿主错误和工具暴露策略。

use std::sync::{Arc, Mutex};

use serde_json::json;

use super::personal::{BotRunProfile, IrreversibleAction};
use super::tests_unit_helpers::make_tool_ctx;
use super::tools::exposure::{ToolExposure, ToolMode, ToolPolicyConfig};
use super::tools::im::{
    ImFileChannel, ImFileKind, ImFileReceipt, ImFileRequest, ImOutboundRuntime, SendFileTool,
};
use super::tools::router::ToolRouter;
use super::tools::{BoxFuture, KernelTool, ToolContext, ToolExecutionMode, ToolRegistry, ToolRisk};

#[derive(Default)]
struct RecordingChannel(Mutex<Vec<ImFileRequest>>);

impl ImFileChannel for RecordingChannel {
    /// 记录请求 `request`，按文件名模拟入队、发送和通道错误，返回对应结果。
    fn push_file(&self, request: ImFileRequest) -> BoxFuture<'_, Result<ImFileReceipt, String>> {
        Box::pin(async move {
            let result = if request.path.ends_with("missing") {
                Err("目标文件不可用".into())
            } else if request.path.ends_with("photo.png") {
                Ok(ImFileReceipt::Sent)
            } else {
                Ok(ImFileReceipt::Queued)
            };
            self.0.lock().unwrap().push(request);
            result
        })
    }
}

/// 返回绑定内存通道的独立工具上下文和请求记录。
fn recording_context() -> (ToolContext, Arc<RecordingChannel>) {
    let mut ctx = make_tool_ctx(std::env::temp_dir());
    let channel = Arc::new(RecordingChannel::default());
    ctx.im_runtime = Some(Arc::new(ImOutboundRuntime::new(channel.clone())));
    (ctx, channel)
}

/// 验证参数定义与逐字段拒绝行为，错误请求不得进入宿主通道。
#[tokio::test]
async fn send_file_rejects_invalid_fields_and_route_overrides() {
    let (ctx, channel) = recording_context();
    let schema = SendFileTool.parameters();
    assert_eq!(schema["required"], json!(["path"]));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"].as_object().unwrap().len(), 3);
    for args in [
        json!(null),
        json!({}),
        json!({"path": 1}),
        json!({"path": "   "}),
        json!({"path": "a\u{0000}b"}),
        json!({"path": "a", "caption": 1}),
        json!({"path": "a", "caption": null}),
        json!({"path": "a", "kind": true}),
        json!({"path": "a", "kind": {"image": null}}),
        json!({"path": "a", "kind": "audio"}),
        json!({"path": "a", "recipient": "another"}),
        json!({"path": "a", "channel": "another"}),
    ] {
        let out = SendFileTool.execute("invalid", args, ctx.clone()).await;
        assert!(out.is_error);
    }
    assert!(channel.0.lock().unwrap().is_empty());
}

/// 验证工作目录解析、媒体类型和说明传递，区分发送成功与异步入队。
#[tokio::test]
async fn send_file_delegates_resolved_requests_and_reports_progress() {
    let (ctx, channel) = recording_context();
    let queued = SendFileTool
        .execute("auto", json!({"path":"report.pdf"}), ctx.clone())
        .await;
    assert!(!queued.is_error && queued.display_output.contains("队列"));
    let path = ctx.cwd.join("photo.png");
    let sent = SendFileTool
        .execute(
            "photo",
            json!({"path": path, "kind":"image", "caption":" 预览 "}),
            ctx.clone(),
        )
        .await;
    assert!(!sent.is_error && sent.display_output.contains("已发送"));
    assert_eq!(
        *channel.0.lock().unwrap(),
        vec![
            ImFileRequest {
                path: ctx.cwd.join("report.pdf"),
                caption: None,
                kind: ImFileKind::Auto
            },
            ImFileRequest {
                path,
                caption: Some("预览".into()),
                kind: ImFileKind::Image
            },
        ]
    );
}

/// 验证通道缺失、任务取消及宿主失败均返回可识别的工具错误。
#[tokio::test]
async fn send_file_handles_unavailable_channel_cancellation_and_errors() {
    let (mut ctx, channel) = recording_context();
    let args = json!({"path": "missing", "kind": "file"});
    let failed = SendFileTool
        .execute("fail", args.clone(), ctx.clone())
        .await;
    assert!(failed.is_error && failed.display_output.contains("不可用"));
    let (_tx, cancel) = tokio::sync::watch::channel(true);
    ctx.cancel = cancel;
    assert!(
        SendFileTool
            .execute("cancel", args.clone(), ctx.clone())
            .await
            .is_error
    );
    ctx.im_runtime = None;
    let absent = SendFileTool.execute("absent", args, ctx).await;
    assert!(absent.is_error && absent.display_output.contains("通道"));
    assert_eq!(channel.0.lock().unwrap().len(), 1);
}

/// 验证外发风险、只读隔离、模型直调与允许及拒绝名单的优先级。
#[test]
fn send_file_respects_policy_and_exposure() {
    assert!(
        ToolRegistry::coding_tools_with_im(false)
            .get("send_file")
            .is_none()
    );
    let registry = ToolRegistry::default_coding_tools();
    let tool = registry.get("send_file").unwrap();
    assert_eq!(tool.risk(), ToolRisk::Execute);
    assert_eq!(tool.execution_mode(), ToolExecutionMode::Sequential);
    assert!(!tool.is_read_only_prefetch_safe());
    assert!(!BotRunProfile::LookAroundReadOnly.allows_tool_risk(tool.risk()));
    assert_eq!(
        IrreversibleAction::detect(tool.name(), "report.pdf"),
        Some(IrreversibleAction::ExternalSend)
    );

    let mut policy = ToolPolicyConfig {
        mode: ToolMode::CodeMode,
        ..Default::default()
    };
    let router = ToolRouter::build(&registry, &policy, false);
    assert!(router.direct_names().contains(&"send_file"));
    assert_eq!(
        router.get(tool.name()).unwrap().exposure,
        ToolExposure::DirectModelOnly
    );
    assert_eq!(
        ToolRouter::build(&registry, &policy, true)
            .get(tool.name())
            .unwrap()
            .exposure,
        ToolExposure::DeferredModelOnly
    );
    policy.allow_tools.push("read".into());
    assert!(
        ToolRouter::build(&registry, &policy, false)
            .get(tool.name())
            .is_none()
    );
    policy.allow_tools.push(tool.name().into());
    assert!(
        ToolRouter::build(&registry, &policy, false)
            .get(tool.name())
            .is_some()
    );
    policy.deny_tools.push(tool.name().into());
    assert!(
        ToolRouter::build(&registry, &policy, false)
            .get(tool.name())
            .is_none()
    );
}

/// 验证文件路径参与拒绝规则与作用域授权匹配，随附说明不影响审批。
#[test]
fn send_file_policy_matches_only_the_target_path() {
    use super::personal::{
        BotConfig, BotExecutionGuard, BotPreflightOutcome, GrantScope, InboxStore, PolicyAction,
        PolicyRule, ScopedGrant, SecretsBroker,
    };

    let config = BotConfig::new_safe("files", "文件助手", "").unwrap();
    let mut policy = config.policy_engine();
    policy.rules.push(PolicyRule {
        id: "private".into(),
        tool_pattern: "send_file".into(),
        target_contains: Some("private/".into()),
        action: PolicyAction::Deny,
        reason: "禁止外发".into(),
    });
    policy.grants.push(ScopedGrant {
        id: "reports".into(),
        tool_pattern: "send_file".into(),
        target_contains: Some("reports/".into()),
        scope: GrantScope::Session {
            session_id: "active".into(),
        },
        granted_at: chrono::Utc::now(),
    });
    let guard = BotExecutionGuard {
        bot_store: None,
        state_root: None,
        task_key: String::new(),
        owner_request: true,
        max_concurrent_workers: config.max_concurrent_workers,
        max_daily_worker_spawns: config.max_daily_worker_spawns,
        workspaces: Vec::new(),
        bot_id: config.id,
        bot_name: config.name,
        policy,
        routine_id: None,
        run_profile: BotRunProfile::Interactive,
        secrets: SecretsBroker::new(std::env::temp_dir().join("unused-vault")),
        inbox: InboxStore::new(std::env::temp_dir().join("unused-inbox")),
        unattended: false,
    };
    let check = |path: &str, caption: &str| {
        guard.preflight_tool(
            "active",
            &SendFileTool,
            &json!({"path":path,"caption":caption}),
        )
    };
    assert_eq!(
        check("reports/a.pdf", "private/"),
        BotPreflightOutcome::FallbackInteractive
    );
    assert_eq!(
        check("other/a.pdf", "reports/"),
        BotPreflightOutcome::FallbackInteractive
    );
    assert!(matches!(
        check("private/a.pdf", "reports/"),
        BotPreflightOutcome::Deny(_)
    ));
}
