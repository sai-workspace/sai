//! 【Worker 编排】【运行时与原生工具单元测试】覆盖多后端派生、Group Fan-in 等待、
//! 权限审批挂起与人工放行、并发/深度上限校验、以及内置原生 `worker` 工具的风险分级与调用。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::mpsc;

use crate::acp::{
    AcpCommand, AcpEvent, BackendHandle, PermissionOption, PermissionRequest, SessionUpdate,
};
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::tools::worker::WorkerTool;
use crate::kernel::tools::{
    BoxFuture, ElicitationAnswer, InteractiveHost, KernelTool, ToolContext, ToolRisk,
};
use crate::worker::runtime::{
    WorkerBackendFactory, WorkerRuntimeConfig, WorkerRuntimeEvent, WorkerRuntimeHandle,
};
use crate::worker::{WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse};

struct NoopHost;

impl InteractiveHost for NoopHost {
    fn request_permission<'a>(&'a self, _req: PermissionRequest) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { Some("allow_once".into()) })
    }

    fn request_elicitation<'a>(
        &'a self,
        _req: crate::acp::ElicitationRequest,
    ) -> BoxFuture<'a, Option<ElicitationAnswer>> {
        Box::pin(async { None })
    }

    fn update_plan(&self, _session_id: &str, _items: Vec<crate::acp::PlanItem>) {}
}

/// 构造确定性模拟后端工厂：自动完成握手与会话创建，按配置回传文本或先发起权限审批。
pub(crate) fn fake_backend_factory(require_permission: bool) -> WorkerBackendFactory {
    Arc::new(move |spec, _cwd, _env, _launch, ev_tx| {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<AcpCommand>();
        let label = spec.label.clone();
        tokio::spawn(async move {
            let _ = ev_tx.send(AcpEvent::Initialized {
                agent_name: format!("mock-{label}"),
                agent_version: "1.0".into(),
            });
            let mut active_sid = String::new();
            let mut pending_prompt_id: Option<u64> = None;
            let mut pending_text = String::new();
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    AcpCommand::NewSession { .. } => {
                        active_sid = format!("sid-{label}-{}", rand::random::<u16>());
                        let _ = ev_tx.send(AcpEvent::SessionReady {
                            session_id: active_sid.clone(),
                            config_options: vec![crate::acp::ConfigOption {
                                id: "model".into(),
                                name: "Model".into(),
                                category: "model".into(),
                                current_value: "initial".into(),
                                options: vec![crate::acp::ConfigChoice {
                                    value: "fast".into(),
                                    name: "Fast".into(),
                                    description: String::new(),
                                }],
                            }],
                            modes: Vec::new(),
                            current_mode: None,
                            current_model_name: Some(format!("{label}-model")),
                            tier: None,
                            is_load: false,
                        });
                    }
                    AcpCommand::Prompt {
                        prompt_id,
                        session_id,
                        text,
                        ..
                    } => {
                        if require_permission {
                            pending_prompt_id = Some(prompt_id);
                            pending_text = text;
                            let _ = ev_tx.send(AcpEvent::PermissionRequested(PermissionRequest {
                                rpc_id: json!(99),
                                session_id,
                                tool_call_id: "tc-1".into(),
                                title: "edit src/lib.rs".into(),
                                kind: "edit".into(),
                                raw_input: Some(json!({"path": "src/lib.rs"})),
                                options: vec![PermissionOption {
                                    option_id: "allow_once".into(),
                                    name: "Allow once".into(),
                                    kind: "allow_once".into(),
                                }],
                                audit_escalation: None,
                            }));
                        } else {
                            let _ = ev_tx.send(AcpEvent::Update {
                                session_id,
                                update: SessionUpdate::AgentMessageChunk(format!(
                                    "[{label}] 完成: {text}"
                                )),
                            });
                            let _ = ev_tx.send(AcpEvent::PromptFinished {
                                prompt_id,
                                stop_reason: "end_turn".into(),
                                usage: None,
                            });
                        }
                    }
                    AcpCommand::AnswerPermission { option_id, .. } => {
                        if let Some(pid) = pending_prompt_id.take() {
                            let reply = if option_id.is_some() {
                                format!("[{label}] 审批通过: {pending_text}")
                            } else {
                                format!("[{label}] 审批被拒")
                            };
                            let _ = ev_tx.send(AcpEvent::Update {
                                session_id: active_sid.clone(),
                                update: SessionUpdate::AgentMessageChunk(reply),
                            });
                            let _ = ev_tx.send(AcpEvent::PromptFinished {
                                prompt_id: pid,
                                stop_reason: "end_turn".into(),
                                usage: None,
                            });
                        }
                    }
                    AcpCommand::Shutdown => break,
                    _ => {}
                }
            }
        });
        Ok(BackendHandle::dummy_for_test(cmd_tx))
    })
}

fn temp_test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai_worker_rt_{tag}_{}_{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 【子任务】【回报路由】验证异步回报只进入派发会话，显式等待不会再次发送相同内容。
#[tokio::test]
async fn worker_reply_routes_only_unclaimed_results_to_parent() {
    use crate::worker::bridge::WorkerHostBridge;
    let tmp = temp_test_dir("reply");
    let handle = WorkerRuntimeHandle::spawn(WorkerRuntimeConfig {
        runs_root: Some(tmp.join("runs")),
        backend_factory: Some(fake_backend_factory(false)),
        ..Default::default()
    });
    let (tx, mut replies) = mpsc::unbounded_channel();
    let (other, mut unrelated) = mpsc::unbounded_channel();
    handle.bind_parent("parent", tx);
    handle.bind_parent("other", other);
    let response = handle
        .dispatch_rpc(WorkerRpcRequest::Spawn {
            cwd: tmp.to_string_lossy().into_owned(),
            acp: Some("builtin".into()),
            model: None,
            effort: None,
            mode: None,
            name: Some("child".into()),
            role: None,
            group: None,
            prompt: Some("异步检查".into()),
            permission: None,
            readonly: true,
            scope: None,
            timeout_secs: Some(10),
            worktree: false,
            oneshot: false,
            wait: false,
            parent_session_id: Some("parent".into()),
            depth: 0,
        })
        .await;
    let WorkerRpcResponse::Ok {
        worker: Some(child),
        ..
    } = response
    else {
        panic!("{response:?}")
    };
    let (sid, text) = tokio::time::timeout(std::time::Duration::from_secs(3), replies.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sid, "parent");
    assert!(text.contains("异步检查"));
    let waited = handle
        .dispatch_rpc(WorkerRpcRequest::Send {
            target: child.worker_id,
            prompt: "同步检查".into(),
            timeout_secs: Some(5),
            wait: true,
        })
        .await;
    assert!(
        matches!(waited, WorkerRpcResponse::Ok { reply: Some(body), .. } if body.contains("同步检查"))
    );
    assert!(replies.try_recv().is_err() && unrelated.try_recv().is_err());
    handle.shutdown_all();
    let _ = std::fs::remove_dir_all(tmp);
}

/// 【子代理】【并行配额】无参数，验证竞争派发、拒绝追加、取消释放、配置更新和暂停派发，无返回值。
#[tokio::test]
async fn parallel_limit_serializes_dispatch_and_releases_slots() {
    let tmp = temp_test_dir("parallel");
    let path = tmp.join("models.json");
    let configure = |limit: usize| {
        std::fs::write(
            tmp.join("agent.json"),
            json!({"subagent":{"maxParallel":limit}}).to_string(),
        )
        .unwrap();
    };
    configure(1);
    let handle = WorkerRuntimeHandle::spawn(WorkerRuntimeConfig {
        launch: crate::kernel::BuiltinLaunchConfig {
            models_path: Some(path),
            ..Default::default()
        },
        runs_root: Some(tmp.join("runs")),
        backend_factory: Some(fake_backend_factory(true)),
        ..Default::default()
    });
    let spawn = || {
        serde_json::from_value::<WorkerRpcRequest>(json!({
            "op":"spawn", "cwd":tmp, "acp":"builtin", "prompt":"检查任务", "wait":false
        }))
        .unwrap()
    };
    let rejected = |response: &WorkerRpcResponse| matches!(response, WorkerRpcResponse::Err {message} if message.starts_with("SUBAGENT_PARALLEL_LIMIT"));
    // 1. 两次派发同一时刻到达，等待审批的任务继续占用名额
    let (a, b) = tokio::join!(handle.dispatch_rpc(spawn()), handle.dispatch_rpc(spawn()));
    assert_ne!(rejected(&a), rejected(&b), "{a:?} {b:?}");
    let WorkerRpcResponse::Ok {
        worker: Some(worker),
        ..
    } = (if rejected(&a) { b } else { a })
    else {
        panic!()
    };
    let send = WorkerRpcRequest::Send {
        target: worker.worker_id.clone(),
        prompt: "追加".into(),
        timeout_secs: None,
        wait: false,
    };
    assert!(rejected(&handle.dispatch_rpc(send).await));
    assert_eq!(handle.snapshots().len(), 1);
    // 2. 已取消但未关闭的会话不再占用并行名额，降低上限不会阻止管理请求
    let cancel = WorkerRpcRequest::Cancel {
        target: worker.worker_id.clone(),
    };
    assert!(matches!(
        handle.dispatch_rpc(cancel).await,
        WorkerRpcResponse::Ok { .. }
    ));
    assert!(matches!(
        handle.dispatch_rpc(spawn()).await,
        WorkerRpcResponse::Ok { .. }
    ));
    configure(2);
    assert!(matches!(
        handle.dispatch_rpc(spawn()).await,
        WorkerRpcResponse::Ok { .. }
    ));
    configure(0);
    assert!(matches!(
        handle
            .dispatch_rpc(WorkerRpcRequest::Close {
                target: None,
                all: true
            })
            .await,
        WorkerRpcResponse::Ok { .. }
    ));
    assert!(rejected(&handle.dispatch_rpc(spawn()).await));
    handle.shutdown_all();
    let _ = std::fs::remove_dir_all(tmp);
}

#[tokio::test]
async fn spawns_heterogeneous_workers_and_waits_group_fan_in() {
    let tmp = temp_test_dir("group");
    let handle = WorkerRuntimeHandle::spawn(WorkerRuntimeConfig {
        runs_root: Some(tmp.join("runs")),
        worktrees_root: Some(tmp.join("wt")),
        backend_factory: Some(fake_backend_factory(false)),
        ..WorkerRuntimeConfig::default()
    });

    // 1. 并发派发 builtin 与 codex 两个异构 Worker 到同一分组
    let r1 = handle
        .dispatch_rpc(WorkerRpcRequest::Spawn {
            cwd: tmp.to_string_lossy().into_owned(),
            acp: Some("builtin".into()),
            model: None,
            effort: None,
            mode: None,
            name: Some("scan-a".into()),
            role: Some("researcher".into()),
            group: Some("audit".into()),
            prompt: Some("检查模块 A".into()),
            permission: None,
            readonly: true,
            scope: None,
            timeout_secs: Some(30),
            worktree: false,
            oneshot: false,
            wait: false,
            parent_session_id: Some("main-sess".into()),
            depth: 0,
        })
        .await;
    assert!(matches!(r1, WorkerRpcResponse::Ok { .. }));

    let r2 = handle
        .dispatch_rpc(WorkerRpcRequest::Spawn {
            cwd: tmp.to_string_lossy().into_owned(),
            acp: Some("codex".into()),
            model: None,
            effort: None,
            mode: None,
            name: Some("scan-b".into()),
            role: Some("reviewer".into()),
            group: Some("audit".into()),
            prompt: Some("检查模块 B".into()),
            permission: None,
            readonly: true,
            scope: None,
            timeout_secs: Some(30),
            worktree: false,
            oneshot: false,
            wait: false,
            parent_session_id: Some("main-sess".into()),
            depth: 0,
        })
        .await;
    assert!(matches!(r2, WorkerRpcResponse::Ok { .. }));

    // 2. 通过 group 屏障一次性等待两个异构 Worker 完成并取回回复
    let waited = handle
        .dispatch_rpc(WorkerRpcRequest::Wait {
            targets: Vec::new(),
            group: Some("audit".into()),
            timeout_secs: Some(10),
        })
        .await;
    match waited {
        WorkerRpcResponse::Ok { workers, .. } => {
            assert_eq!(workers.len(), 2);
            assert!(workers.iter().any(|w| {
                w.acp == "builtin"
                    && w.last_reply
                        .as_deref()
                        .is_some_and(|s| s.contains("检查模块 A"))
            }));
            assert!(workers.iter().any(|w| {
                w.acp == "codex"
                    && w.last_reply
                        .as_deref()
                        .is_some_and(|s| s.contains("检查模块 B"))
            }));
        }
        other => panic!("预期 Wait 成功，实际: {other:?}"),
    }

    handle.shutdown_all();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn suspends_ask_permission_for_manual_approval_and_resumes() {
    let tmp = temp_test_dir("perm");
    let perm_events: Arc<Mutex<Vec<(String, serde_json::Value)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let perm_sink = Arc::clone(&perm_events);
    let handle = WorkerRuntimeHandle::spawn(WorkerRuntimeConfig {
        runs_root: Some(tmp.join("runs")),
        worktrees_root: Some(tmp.join("wt")),
        backend_factory: Some(fake_backend_factory(true)),
        on_event: Some(Arc::new(move |ev| {
            if let WorkerRuntimeEvent::PermissionRequested { worker_id, request } = ev {
                perm_sink.lock().unwrap().push((worker_id, request.rpc_id));
            }
        })),
        ..WorkerRuntimeConfig::default()
    });

    let waiter_handle = handle.clone();
    let spawn_cwd = tmp.to_string_lossy().into_owned();
    let spawn_task = tokio::spawn(async move {
        waiter_handle
            .dispatch_rpc(WorkerRpcRequest::Spawn {
                cwd: spawn_cwd,
                acp: Some("builtin".into()),
                model: None,
                effort: None,
                mode: None,
                name: Some("editor".into()),
                role: None,
                group: None,
                prompt: Some("修改 lib.rs".into()),
                permission: Some(WorkerPermissionPolicy::Ask),
                readonly: false,
                scope: None,
                timeout_secs: Some(15),
                worktree: false,
                oneshot: false,
                wait: true,
                parent_session_id: Some("main-sess".into()),
                depth: 0,
            })
            .await
    });

    // 等待权限事件挂起并通过人工审批接口放行
    let mut approved = false;
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let maybe = perm_events.lock().unwrap().pop();
        if let Some((wid, rpc_id)) = maybe {
            let snaps = handle.snapshots();
            assert!(
                snaps
                    .iter()
                    .any(|s| s.summary.worker_id == wid && s.pending_permission.is_some())
            );
            // 【子会话】【审批回归】旧审批与无效模型不影响当前挂起操作
            let worker = snaps.iter().find(|w| w.summary.worker_id == wid).unwrap();
            let sid = worker.summary.session_id.clone().unwrap();
            handle.answer_permission(wid.clone(), json!(98), Some("allow_once".into()));
            assert!(
                !handle
                    .set_worker_option(wid.clone(), sid.clone(), "model".into(), "missing".into())
                    .await
            );
            assert!(
                handle
                    .set_worker_option(wid.clone(), sid, "model".into(), "fast".into())
                    .await
            );
            assert!(handle.snapshots().iter().any(|w| {
                w.pending_permission
                    .as_ref()
                    .is_some_and(|p| p.rpc_id == rpc_id)
            }));
            handle.answer_permission(wid, rpc_id, Some("allow_once".into()));
            approved = true;
            break;
        }
    }
    assert!(approved, "应收到挂起权限请求并成功人工放行");

    let resp = spawn_task.await.unwrap();
    match resp {
        WorkerRpcResponse::Ok { reply, .. } => {
            assert!(
                reply.as_deref().is_some_and(|s| s.contains("审批通过")),
                "应收到审批通过后的回复: {reply:?}"
            );
        }
        other => panic!("预期审批后完成，实际: {other:?}"),
    }

    handle.shutdown_all();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn enforces_depth_limit_and_native_tool_risk_classification() {
    // 1. 验证原生 WorkerTool 按参数分级风险（PLAN 模式安全放行只读、拦截可写与 merge）
    let tool = WorkerTool;
    assert_eq!(
        tool.effective_risk(&json!({"action": "backends"})),
        ToolRisk::Read
    );
    assert_eq!(
        tool.effective_risk(&json!({"action": "spawn", "role": "researcher", "prompt": "查代码"})),
        ToolRisk::Read
    );
    assert_eq!(
        tool.effective_risk(&json!({"action": "spawn", "readonly": true, "prompt": "查代码"})),
        ToolRisk::Execute
    );
    assert_eq!(
        tool.effective_risk(&json!({"action": "spawn", "role": "coder", "prompt": "改代码"})),
        ToolRisk::Execute
    );
    assert_eq!(
        tool.effective_risk(&json!({"action": "merge", "target": "w-1"})),
        ToolRisk::Write
    );

    for key in ["permission", "mode", "readonly"] {
        assert!(tool.parameters()["properties"].get(key).is_none());
    }

    // 2. 验证通过原生 WorkerTool 触发超深度派发会被运行时拦截
    let tmp = temp_test_dir("depth");
    let handle = WorkerRuntimeHandle::spawn(WorkerRuntimeConfig {
        max_depth: 1,
        runs_root: Some(tmp.join("runs")),
        worktrees_root: Some(tmp.join("wt")),
        backend_factory: Some(fake_backend_factory(false)),
        ..WorkerRuntimeConfig::default()
    });
    let (_tx, cancel) = tokio::sync::watch::channel(false);
    let ctx = ToolContext {
        session_id: "sess-nested".into(),
        cwd: tmp.clone(),
        extra_env: Vec::new(),
        file_locks: Arc::new(FileLockTable::default()),
        cancel,
        user_steer: None,
        on_output_delta: Arc::new(|_| {}),
        host: Arc::new(NoopHost),
        background_tasks: None,
        goal_runtime: None,
        session_history: None,
        memories_dir: None,
        runtime_bridge: None,
        worker_bridge: Some(Arc::new(handle.clone())),
        web_runtime: None,
        im_runtime: None,
        write_scope: Default::default(),
        worker_depth: 1,
    };

    // 3. 【子代理】【继承回归】用同一宿主派发不同权限的任务，旧参数不能改变会话权限
    use crate::kernel::agent::hooks::ExecutionMode;
    use crate::worker::bridge::{SessionPermissions, SessionWorkers};
    let (tx, mut launches) = mpsc::unbounded_channel();
    let runtime = WorkerRuntimeHandle::spawn(WorkerRuntimeConfig {
        runs_root: Some(tmp.join("permissions")),
        backend_factory: Some(Arc::new(move |spec, cwd, env, launch, events| {
            tx.send((launch.default_mode, launch.worker_allowed_kinds.clone()))
                .unwrap();
            fake_backend_factory(false)(spec, cwd, env, launch, events)
        })),
        ..Default::default()
    });
    for mode in [
        ExecutionMode::Default,
        ExecutionMode::Yolo,
        ExecutionMode::AcceptEdits,
        ExecutionMode::Plan,
    ] {
        let mut child = ctx.clone();
        child.worker_depth = 0;
        child.worker_bridge = Some(Arc::new(SessionWorkers {
            bridge: Arc::new(runtime.clone()),
            permissions: SessionPermissions {
                mode,
                allowed_kinds: ["execute".to_owned()].into(),
            },
        }));
        let args = json!({"action":"spawn", "mode":"yolo", "permission":"auto", "readonly":true});
        let result = tool.execute("spawn", args, child).await;
        assert!(!result.is_error, "{}", result.display_output);
        let (actual, allowed) = launches.try_recv().unwrap();
        assert_eq!(actual, Some(mode));
        assert_eq!(allowed.contains("execute"), mode != ExecutionMode::Plan);
        assert!(
            runtime
                .snapshots()
                .iter()
                .all(|w| w.summary.permission != WorkerPermissionPolicy::Auto)
        );
    }
    runtime.shutdown_all();

    let out = tool
        .execute(
            "call-1",
            json!({"action": "spawn", "readonly": true, "prompt": "深层嵌套"}),
            ctx,
        )
        .await;
    assert!(out.is_error);
    assert!(out.display_output.contains("max_depth=1"));

    handle.shutdown_all();
    let _ = std::fs::remove_dir_all(&tmp);
}

/// 【Worker 编排】【验证追加指令】使用模拟后端检查同一会话复用、工具权限和两种关闭路径
#[tokio::test]
async fn send_reuses_readonly_session_and_rejects_closed_workers() {
    let tmp = temp_test_dir("send");
    let handle = WorkerRuntimeHandle::spawn(WorkerRuntimeConfig {
        runs_root: Some(tmp.join("runs")),
        backend_factory: Some(fake_backend_factory(false)),
        ..WorkerRuntimeConfig::default()
    });
    assert_eq!(
        WorkerTool.effective_risk(&json!({"action":"send"})),
        ToolRisk::Interactive
    );
    for (role, oneshot) in [
        ("researcher", false),
        ("reviewer", false),
        ("qa", false),
        ("qa", true),
    ] {
        // 1. 【Worker 编排】【启动会话】显式指定一次性任务时仍然关闭后端
        let first = handle
            .dispatch_rpc(WorkerRpcRequest::Spawn {
                cwd: tmp.to_string_lossy().into_owned(),
                acp: Some("builtin".into()),
                model: None,
                effort: None,
                mode: None,
                name: Some("w-999".into()),
                role: Some(role.into()),
                group: None,
                prompt: Some("初次检查".into()),
                permission: None,
                readonly: false,
                scope: None,
                timeout_secs: Some(5),
                worktree: false,
                oneshot,
                wait: true,
                parent_session_id: Some("main-sess".into()),
                depth: 0,
            })
            .await;
        let WorkerRpcResponse::Ok {
            worker: Some(w), ..
        } = first
        else {
            panic!("{first:?}")
        };
        assert_eq!(w.permission, WorkerPermissionPolicy::Readonly);
        assert_eq!(w.is_interactive(), !oneshot);
        assert!(matches!(handle.dispatch_rpc(WorkerRpcRequest::Send {
            target: "w-999".into(), prompt: "不能误投".into(), timeout_secs: None, wait: false,
        }).await, WorkerRpcResponse::Err {message} if message.starts_with("WORKER_CLOSED")));
        let send = || WorkerRpcRequest::Send {
            target: w.worker_id.clone(),
            prompt: "追加检查".into(),
            timeout_secs: Some(5),
            wait: true,
        };
        // 2. 【Worker 编排】【继续对话】复用会话并返回第二轮结果
        if !oneshot {
            let next = handle.dispatch_rpc(send()).await;
            let WorkerRpcResponse::Ok {
                worker: Some(next),
                reply,
                ..
            } = next
            else {
                panic!("{next:?}")
            };
            assert_eq!(next.session_id, w.session_id);
            assert_eq!(next.turns_completed, 2);
            assert!(reply.unwrap().contains("追加检查"));
            handle
                .dispatch_rpc(WorkerRpcRequest::Close {
                    target: Some(w.worker_id.clone()),
                    all: false,
                })
                .await;
        }
        assert!(
            matches!(handle.dispatch_rpc(send()).await, WorkerRpcResponse::Err {message} if message.starts_with("WORKER_CLOSED"))
        );
    }
    handle.shutdown_all();
    let _ = std::fs::remove_dir_all(tmp);
}

/// 【个人助手】【继承授权测试】无参数，验证请求自动模式不能突破只读上限，且同一 Bot 的并发限制生效。
#[tokio::test]
async fn bot_spawn_restricts_mode_and_keeps_scope() {
    use crate::kernel::agent::hooks::ExecutionMode;
    use crate::kernel::personal::{
        AutomationKind, BotConfig, BotPermissionMode, BotRuntimeScheduler, BotStore, InboxStore,
        SecretsBroker,
    };
    use crate::worker::bridge::WorkerHostBridge;
    let root = temp_test_dir("worker-limits");
    let workspace = root.join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    let scheduler = BotRuntimeScheduler::new(
        BotStore::new(root.join("bots")),
        InboxStore::new(root.join("inbox.json")),
        SecretsBroker::new(root.join("vault.json")),
    );
    let mut config = BotConfig::new_workspace("owner", "Owner", "").unwrap();
    config.max_concurrent_workers = 1;
    config.permission_mode = BotPermissionMode::ReadOnly;
    let profile = scheduler.bots.create_bot(config, "", "").unwrap();
    let guard =
        Arc::new(scheduler.build_guard_for_run(&profile, AutomationKind::Routine, None, false));
    let fake = fake_backend_factory(false);
    let handle = WorkerRuntimeHandle::spawn(WorkerRuntimeConfig {
        backend_factory: Some(Arc::new(move |spec, cwd, env, launch, tx| {
            let ceiling = launch.worker_guard.as_ref().unwrap();
            assert_eq!(launch.default_mode, Some(ExecutionMode::Plan));
            assert_eq!(ceiling.policy.mode, BotPermissionMode::ReadOnly);
            assert_eq!(ceiling.workspaces, vec![PathBuf::from(&cwd)]);
            assert!(launch.worker_bridge.is_none());
            fake(spec, cwd, env, launch, tx)
        })),
        runs_root: Some(root.join("runs")),
        worktrees_root: Some(root.join("wt")),
        ..Default::default()
    });
    let spawn = || WorkerRpcRequest::Spawn {
        cwd: workspace.to_string_lossy().into_owned(),
        acp: Some("builtin".into()),
        model: None,
        effort: None,
        mode: Some("yolo".into()),
        name: None,
        role: None,
        group: None,
        prompt: None,
        permission: Some(WorkerPermissionPolicy::Auto),
        readonly: false,
        scope: None,
        timeout_secs: None,
        worktree: false,
        oneshot: false,
        wait: false,
        parent_session_id: Some("bot_owner".into()),
        depth: 0,
    };
    assert!(matches!(
        handle.spawn_for_bot(spawn(), guard.clone()).await,
        WorkerRpcResponse::Ok { .. }
    ));
    assert!(matches!(
        handle.spawn_for_bot(spawn(), guard).await,
        WorkerRpcResponse::Err { .. }
    ));
    handle.shutdown_all();
    let _ = std::fs::remove_dir_all(root);
}
