//! 【共享服务】【目标接管】真实客户端、独立服务进程和本机脚本模型之间的持续执行回归。

use super::{BIN, C, Client, E, Model, Path, Session, isolated, start, wait_for};
use sai_core::{
    acp::{
        GoalCommandOp as Op, GoalDraft, SessionUpdate as U, ThreadGoal, ThreadGoalStatus as Status,
    },
    kernel::goal::persistent,
};

/// 【共享服务】【等待目标】从 session 的事件中提取指定 status 的快照，不以投递成功代替执行完成。
async fn observe(session: &mut Session, status: Status) -> ThreadGoal {
    let id = session.id.clone();
    session
        .until(|event| match event {
            E::Update {
                session_id,
                update: U::GoalUpdated(Some(g)),
            } if session_id == id && g.status == status => Some(g),
            _ => None,
        })
        .await
}

/// 【共享服务】【持续任务】验证最后一个客户端退出后的续行、跨端限制和冷恢复，不调用外部服务。
#[test]
fn persistent_goal_survives_client_handoff_without_replaying_work() {
    isolated(async {
        let model = Model::bind().await;
        let client = start().await;
        let mut first = Session::open(&client, None).await;
        let id = first.id.clone();
        first.handle.send(C::SetConfigOption {
            session_id: id.clone(),
            config_id: persistent::CONFIG_ID.into(),
            value: "on".into(),
        });
        first
            .until(|event| match event {
                E::Update {
                    session_id,
                    update: U::ConfigOptions(opts),
                } if session_id == id && persistent::enabled(&opts) => Some(()),
                _ => None,
            })
            .await;
        // 1. 【共享服务】【目标创建】普通消息原样送达，客户端退出后继续推进同一目标
        first.prompt(1, "check-build");
        let goal = observe(&mut first, Status::Active).await;
        assert_eq!(goal.objective, "check-build");
        let request = model.receive().await;
        drop(first);
        wait_for(&client, &id, |s| s.clients == 0 && s.running).await;
        request.reply("reviewed").await;
        let automatic = model.receive().await;
        let mut second = Session::open(&client, Some(&id)).await;
        assert!(second.persistent);
        assert_eq!(second.history, ["check-build", "reviewed"]);
        let active = second.goal.as_ref().unwrap();
        assert_eq!(active.goal_id, goal.goal_id);
        assert_eq!(active.continuation.round, 1);
        assert_eq!(active.status, Status::Active);
        let turn = second
            .until(|ev| match ev {
                E::TurnJoined {
                    session_id,
                    prompt_id,
                } if session_id == id => Some(prompt_id),
                _ => None,
            })
            .await;
        assert!(turn >= 1 << 61);
        // 2. 【共享服务】【主动暂停】接管方暂停后，不因普通对话或连接重建而重启
        second.handle.send(C::GoalOp {
            session_id: id.clone(),
            op: Op::Control {
                goal_id: goal.goal_id.clone(),
                status: Some(Status::Paused),
            },
        });
        observe(&mut second, Status::Paused).await;
        second
            .until(|ev| match ev {
                E::PromptFinished {
                    prompt_id,
                    stop_reason,
                    ..
                } if prompt_id == turn => {
                    assert_eq!(stop_reason, "cancelled");
                    Some(())
                }
                _ => None,
            })
            .await;
        drop(automatic);
        second.prompt(2, "other-question");
        model.receive().await.reply("answer").await;
        wait_for(&client, &id, |s| !s.running).await;
        model.quiet().await;
        let third = Session::open(&client, Some(&id)).await;
        assert_eq!(third.goal.as_ref().unwrap().status, Status::Paused);
        assert!(third.persistent);
        // 3. 【共享服务】【表单与轮次】按编号编辑、恢复；另一端必须收到相同的限制与自动暂停快照
        third.handle.send(C::GoalOp {
            session_id: id.clone(),
            op: Op::Configure(GoalDraft {
                expected_goal_id: Some(goal.goal_id.clone()),
                replace: false,
                objective: "verify-build".into(),
                token_budget: Some(500_000),
                max_turns: Some(1),
                status: Status::Paused,
            }),
        });
        assert_eq!(
            observe(&mut second, Status::Paused).await.objective,
            "verify-build"
        );
        third.handle.send(C::GoalOp {
            session_id: id.clone(),
            op: Op::Control {
                goal_id: goal.goal_id.clone(),
                status: Some(Status::Active),
            },
        });
        model.receive().await.reply("verified").await;
        let paused = observe(&mut second, Status::Paused).await;
        assert_eq!(paused.continuation.round, 2);
        assert_eq!(paused.continuation.run_turns, 1);
        assert!(paused.continuation.at_limit());
        wait_for(&client, &id, |s| !s.running).await;
        model.quiet().await;
        drop((second, third));
        // 4. 【共享服务】【冷恢复】仅重启测试档案，目标历史保留，持续开关默认关闭
        let after = Client::restart(Path::new(BIN), &std::env::current_dir().unwrap())
            .await
            .unwrap();
        let restored = Session::open(&after, Some(&id)).await;
        assert!(!restored.persistent);
        let last = restored.goal.unwrap();
        assert_eq!(last.status, Status::Paused);
        assert_eq!(last.goal_id, goal.goal_id);
        assert_eq!(last.continuation, paused.continuation);
        model.quiet().await;
        assert!(Client::stop().await.unwrap());
    });
}

/// 【共享服务】【撤销交互】暂停、清除或切换计划模式都必须结束自动回合，不代答也不影响其他会话。
#[test]
fn stopping_goal_withdraws_only_its_own_pending_interaction() {
    isolated(async {
        let model = Model::bind().await;
        let client = start().await;
        // 1. 【共享服务】【会话隔离】另一会话使用相同的模型工具编号，等待独立审批
        let mut other = Session::open(&client, None).await;
        other.prompt(1, "ordinary");
        let command = super::json!({"command":"printf x >> unexpected"});
        model.receive().await.tool("bash", command.clone()).await;
        let keep = super::permission(&mut other).await;
        for operation in ["pause", "clear", "plan"] {
            let mut session = Session::open(&client, None).await;
            let id = session.id.clone();
            session.handle.send(C::GoalOp {
                session_id: id.clone(),
                op: Op::Set {
                    objective: format!("check {operation}"),
                    token_budget: None,
                },
            });
            let goal = observe(&mut session, Status::Active).await;
            // 2. 【共享服务】【等待交互】从真实的审批或提问卡片中取得本轮唯一编号
            let request = model.receive().await;
            let rpc = if operation == "clear" {
                request
                    .tool(
                        "ask_user",
                        super::json!({"questions":[{"question":"Choose"}]}),
                    )
                    .await;
                session
                    .until(|ev| match ev {
                        E::ElicitationRequested(req) if req.session_id == id => Some(req.rpc_id),
                        _ => None,
                    })
                    .await
            } else {
                request.tool("bash", command.clone()).await;
                super::permission(&mut session).await
            };
            assert_ne!(rpc, keep);
            let mut controller = Session::open(&client, Some(&id)).await;
            controller.handle.send(if operation == "plan" {
                C::SetMode {
                    session_id: id.clone(),
                    mode_id: "plan".into(),
                }
            } else {
                C::GoalOp {
                    session_id: id.clone(),
                    op: Op::Control {
                        goal_id: goal.goal_id,
                        status: (operation == "pause").then_some(Status::Paused),
                    },
                }
            });
            // 3. 【共享服务】【真实结束】必须撤销对应卡片，不能仅把目标显示为已暂停
            let mut removed = false;
            loop {
                let event = tokio::time::timeout(std::time::Duration::from_secs(5), session.next())
                    .await
                    .unwrap_or_else(|_| panic!("{operation}: 回合未结束，卡片已撤销: {removed}"));
                match event {
                    E::PermissionResolved { session_id, rpc_id } => {
                        assert_eq!((session_id, rpc_id), (id.clone(), rpc.clone()));
                        assert!(!removed);
                        removed = true;
                    }
                    E::PromptFinished { stop_reason, .. } => {
                        assert_eq!(stop_reason, "cancelled", "{operation}");
                        assert!(removed, "{operation}");
                        break;
                    }
                    E::Error(message) => panic!("{operation}: {message}"),
                    _ => {}
                }
            }
            wait_for(&client, &id, |s| !s.running && s.pending == 0).await;
            let observer = Session::open(&client, Some(&id)).await;
            assert_eq!(
                observer.goal.map(|g| g.status),
                match operation {
                    "pause" => Some(Status::Paused),
                    "plan" => Some(Status::Active),
                    _ => None,
                }
            );
            if operation != "clear" {
                controller.handle.send(C::AnswerPermission {
                    rpc_id: rpc,
                    option_id: Some("allow_once".into()),
                });
                super::rejection(&mut controller).await;
            }
            model.quiet().await;
        }
        // 4. 【共享服务】【原请求保留】只有原会话仍然在等待，取消前后没有文件写入
        let mut attached = Session::open(&client, Some(&other.id)).await;
        assert_eq!(super::permission(&mut attached).await, keep);
        other.handle.send(C::Cancel {
            session_id: other.id.clone(),
        });
        wait_for(&client, &other.id, |s| !s.running && s.pending == 0).await;
        assert!(!Path::new("unexpected").exists());
        assert!(Client::stop().await.unwrap());
    });
}
