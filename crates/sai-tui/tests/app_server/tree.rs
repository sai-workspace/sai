//! 【共享服务】【分支模型】用独立服务和本地模型核对切换分支后的配置及实际请求。

use super::{BIN, C, Client, E, Model, Path, Session, isolated, start};
use sai_core::acp::{ConfigOption, SessionTreeNavigated, SessionTreeNodeKind, SessionUpdate};

/// 【会话树】【模型选择】将 session 的配置项 id 设为 key，等到服务确认该选择后再跳转。
async fn select(session: &mut Session, id: &str, key: &str) {
    session.handle.send(C::SetConfigOption {
        session_id: session.id.clone(),
        config_id: id.into(),
        value: key.into(),
    });
    session
        .until(|e| match e {
            E::ConfigUpdated(opts)
            | E::Update {
                update: SessionUpdate::ConfigOptions(opts),
                ..
            } if opts.iter().any(|o| o.id == id && o.current_value == key) => Some(()),
            _ => None,
        })
        .await;
}

/// 【会话树】【客户端显示】核对 options 的模型和思考等级与用户明确选择的值一致。
fn check_options(options: &[ConfigOption]) {
    for (id, expected) in [("model", "local/next"), ("thought_level", "high")] {
        assert_eq!(
            options.iter().find(|o| o.id == id).unwrap().current_value,
            expected
        );
    }
}

/// 【会话树】【导航确认】从 session 接收本次跳转的事件，核对显示名称、容量和当前配置后返回回放。
async fn navigation(session: &mut Session) -> SessionTreeNavigated {
    let nav = session
        .until(|event| match event {
            E::SessionTreeNavigated(n) => Some(n),
            _ => None,
        })
        .await;
    assert_eq!(nav.session_id, session.id);
    check_options(&nav.config_options);
    assert_eq!(nav.model_name.as_deref(), Some("Next"));
    assert_eq!(nav.context_window, 256_000);
    nav
}

/// 【会话树】【保留模型】历史消息保留原模型，跳转后界面与新请求继续使用刚选中的模型。
#[test]
fn tree_navigation_keeps_selected_model() {
    isolated(async {
        let model = Model::bind().await;
        let client = start().await;
        let mut s = Session::open(&client, None).await;
        // 1. 【会话树】【历史节点】旧模型生成的回复成为跳转目标
        s.prompt(1, "old input");
        model.receive().await.reply("old output").await;
        s.until(|e| matches!(e, E::PromptFinished { .. }).then_some(()))
            .await;
        s.handle.send(C::InspectSessionTree {
            session_id: s.id.clone(),
        });
        let node = s
            .until(|e| match e {
                E::SessionTreeSnapshot(tree) => Some(
                    tree.nodes
                        .into_iter()
                        .find(|n| n.kind == SessionTreeNodeKind::Assistant)
                        .unwrap(),
                ),
                _ => None,
            })
            .await;
        assert!(node.detail_markdown.contains("local/tester"));
        // 2. 【会话树】【跳转验证】先确认新模型，再选择历史节点并核对服务回放
        select(&mut s, "model", "local/next").await;
        select(&mut s, "thought_level", "high").await;
        s.handle.send(C::NavigateSessionTree {
            session_id: s.id.clone(),
            target_id: node.id.clone(),
        });
        let nav = navigation(&mut s).await;
        assert_eq!(nav.target_leaf_id.as_ref(), Some(&node.id));
        let observer = Session::open(&client, Some(&s.id)).await;
        check_options(&observer.options);
        assert_eq!(observer.history, ["old input", "old output"]);
        s.prompt(2, "new input");
        let request = model.receive_for("next").await;
        assert_eq!(request.1["reasoning_effort"], "high");
        request.reply("new output").await;
        s.until(|e| matches!(e, E::PromptFinished { .. }).then_some(()))
            .await;
        // 3. 【会话树】【历史编辑】回到第二条消息之前，再通过文本命令在空根和旧分支间切换
        s.handle.send(C::NavigateSessionTree {
            session_id: s.id.clone(),
            target_id: "__before_user_turn__:1".into(),
        });
        let rewind = navigation(&mut s).await;
        assert!(
            !rewind.updates.iter().any(
                |u| matches!(u, SessionUpdate::AgentMessageChunk(text) if text == "new output")
            )
        );
        s.prompt(3, "/tree root");
        let root = navigation(&mut s).await;
        assert!(root.target_leaf_id.is_none());
        assert_eq!(root.used_tokens, 0);
        s.until(|e| matches!(e, E::PromptFinished { .. }).then_some(()))
            .await;
        s.prompt(4, &format!("/tree {}", &node.id[..8]));
        assert_eq!(navigation(&mut s).await.target_leaf_id, Some(node.id));
        s.until(|e| matches!(e, E::PromptFinished { .. }).then_some(()))
            .await;

        // 4. 【会话树】【冷恢复】用另一会话更改全局默认值，确保恢复依据为本次跳转记录
        let mut other = Session::open(&client, None).await;
        select(&mut other, "model", "local/tester").await;
        let id = s.id.clone();
        drop((s, observer, other));
        let after = Client::restart(Path::new(BIN), &std::env::current_dir().unwrap())
            .await
            .unwrap();
        let mut restored = Session::open(&after, Some(&id)).await;
        check_options(&restored.options);
        assert_eq!(restored.history, ["old input", "old output"]);
        restored.prompt(5, "continued");
        let request = model.receive_for("next").await;
        assert_eq!(request.1["reasoning_effort"], "high");
        request.reply("done").await;
        restored
            .until(|e| matches!(e, E::PromptFinished { .. }).then_some(()))
            .await;
        assert!(Client::stop().await.unwrap());
    });
}
