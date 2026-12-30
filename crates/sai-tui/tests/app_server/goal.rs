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
