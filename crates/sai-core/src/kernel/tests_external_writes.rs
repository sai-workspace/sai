//! 【文件工具】【跨目录回归】在独立的同级目录中验证审批、路径绑定和落盘结果。

use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use tokio::sync::mpsc;

use super::agent::hooks::ExecutionMode;
use super::tests_e2e_helpers::{MockStep, ScriptedLlm, recv_event, temp_workspace};
use super::{BuiltinBackend, BuiltinLaunchConfig};
use crate::acp::{AcpCommand, AcpEvent, PermissionRequest};

/// 【文件工具】【模拟回合】按 launch 在 cwd 执行 steps，交给 answer 处理审批，返回请求总数。
async fn run(
    cwd: &Path,
    mut launch: BuiltinLaunchConfig,
    mut steps: Vec<MockStep>,
    mut answer: impl FnMut(&PermissionRequest) -> &'static str,
) -> usize {
    // 1. 只启动内置会话，所有操作均通过正常的工具调度和权限检查
    launch.ephemeral = true;
    steps.push(ScriptedLlm::text_reply("完成"));
    let count = steps.len();
    let llm = Arc::new(ScriptedLlm::new(steps));
    let (tx, mut events) = mpsc::unbounded_channel();
    let cwd = cwd.to_string_lossy().into_owned();
    let backend = BuiltinBackend::spawn_with_client(cwd.clone(), vec![], launch, llm.clone(), tx);
    backend.send(AcpCommand::NewSession { cwd });
    let session_id = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut events).await {
            break session_id;
        }
    };
    backend.send(AcpCommand::Prompt {
        session_id,
        prompt_id: 1,
        text: "更新同级仓库".into(),
        images: vec![],
    });
    // 2. 统计审批次数，验证每个工具调用都进入了下一次模型请求
    let mut approvals = 0;
    loop {
        match recv_event(&mut events).await {
            AcpEvent::PermissionRequested(req) => {
                approvals += 1;
                let option_id = Some(answer(&req).to_owned());
                backend.send(AcpCommand::AnswerPermission {
                    rpc_id: req.rpc_id,
                    option_id,
                });
            }
            AcpEvent::PromptFinished { prompt_id: 1, .. } => break,
            AcpEvent::Error(msg) => panic!("内核运行失败 {msg}"),
            _ => {}
        }
    }
    backend.shutdown().await;
    assert_eq!(llm.seen_contexts.lock().unwrap().len(), count);
    approvals
}

/// 【文件工具】【跨仓库编辑】验证主会话直接写入、绝对路径编辑以及补丁移动和删除。
#[tokio::test]
async fn yolo_writes_edits_and_moves_across_sibling_directories() {
    let root = temp_workspace("external-yolo");
    let ws = root.join("Winc");
    fs::create_dir_all(&ws).unwrap();
    let target = root.join("sai/src/test.rs");
    let steps = vec![
        ScriptedLlm::tool_call_reply(
            "create",
            "write",
            json!({"path":"../sai/src/test.rs", "content":"one\n"}),
        ),
        ScriptedLlm::tool_call_reply(
            "replace",
            "edit",
            json!({"path":target, "oldText":"one", "newText":"two"}),
        ),
        ScriptedLlm::tool_call_reply(
            "move",
            "apply_patch",
            json!({"patch": "*** Begin Patch\n*** Add File: local\n+local\n*** Update File: ../sai/src/test.rs\n*** Move to: ../sai/src/moved.rs\n@@\n-two\n+three\n*** End Patch"}),
        ),
        ScriptedLlm::tool_call_reply(
            "remove",
            "apply_patch",
            json!({"patch":"*** Begin Patch\n*** Delete File: ../sai/delete\n*** End Patch"}),
        ),
    ];
    fs::create_dir(root.join("sai")).unwrap();
    fs::write(root.join("sai/delete"), "old").unwrap();
    let launch = BuiltinLaunchConfig {
        default_mode: Some(ExecutionMode::Yolo),
        ..Default::default()
    };
    run(&ws, launch, steps, |_| panic!("全自动模式不应弹出审批")).await;
    assert_eq!(
        fs::read_to_string(root.join("sai/src/moved.rs"))
            .unwrap()
            .trim(),
        "three"
    );
    assert_eq!(
        fs::read_to_string(ws.join("local")).unwrap().trim(),
        "local"
    );
    assert!(!target.exists() && !root.join("sai/delete").exists());
    fs::remove_dir_all(root).unwrap();
}

/// 【文件工具】【单次授权】验证工作区内记忆不扩展到外部，拒绝混合补丁后保留所有原文件。
#[tokio::test]
async fn external_permission_is_per_call_and_covers_all_patch_paths() {
    for mode in [ExecutionMode::Default, ExecutionMode::AcceptEdits] {
        let root = temp_workspace("external-ask");
        let ws = root.join("work");
        fs::create_dir(&ws).unwrap();
        let steps = vec![
            ScriptedLlm::tool_call_reply(
                "inside",
                "write",
                json!({"path":"source", "content":"before\n"}),
            ),
            ScriptedLlm::tool_call_reply(
                "first",
                "write",
                json!({"path":"../external", "content":"accepted"}),
            ),
            ScriptedLlm::tool_call_reply(
                "again",
                "write",
                json!({"path":"../external", "content":"denied"}),
            ),
            ScriptedLlm::tool_call_reply(
                "mixed",
                "apply_patch",
                json!({"patch":"*** Begin Patch\n*** Add File: local\n+no\n*** Update File: source\n*** Move to: ../destination\n@@\n-before\n+after\n*** Delete File: ../external\n*** End Patch"}),
            ),
        ];
        let launch = BuiltinLaunchConfig {
            default_mode: Some(mode),
            ..Default::default()
        };
        let approvals = run(&ws, launch, steps, |req| {
            if req.tool_call_id == "inside" {
                assert_eq!(mode, ExecutionMode::Default);
                return "allow_always";
            }
            assert!(req.title.contains("工作区外写入") && req.title.contains("external"));
            assert_eq!(req.options.len(), 2);
            assert!(
                !req.options
                    .iter()
                    .any(|item| item.option_id == "allow_always")
            );
            match req.tool_call_id.as_str() {
                "first" => "allow_once",
                "again" => "allow_always",
                "mixed" => {
                    assert!(req.title.contains("destination"));
                    "reject_once"
                }
                _ => panic!("未知审批请求"),
            }
        })
        .await;
        assert_eq!(approvals, 3 + usize::from(mode == ExecutionMode::Default));
        assert_eq!(
            fs::read_to_string(root.join("external")).unwrap(),
            "accepted"
        );
        assert_eq!(fs::read_to_string(ws.join("source")).unwrap(), "before\n");
        assert!(!ws.join("local").exists() && !root.join("destination").exists());
        fs::remove_dir_all(root).unwrap();
    }
}

/// 【文件工具】【受限会话】验证只读主会话和自动执行子任务都不能修改外部文件。
#[tokio::test]
async fn plan_and_workers_keep_workspace_boundary() {
    for (mode, worker_depth) in [(ExecutionMode::Plan, 0), (ExecutionMode::Yolo, 1)] {
        let root = temp_workspace("external-restricted");
        let ws = root.join("work");
        fs::create_dir(&ws).unwrap();
        let launch = BuiltinLaunchConfig {
            default_mode: Some(mode),
            worker_depth,
            ..Default::default()
        };
        let step = ScriptedLlm::tool_call_reply(
            "outside",
            "write",
            json!({"path":"../external", "content":"test"}),
        );
        run(&ws, launch, vec![step], |_| {
            panic!("受限会话不能请求外部写入")
        })
        .await;
        assert!(!root.join("external").exists());
        fs::remove_dir_all(root).unwrap();
    }
}

/// 【文件工具】【授权绑定】验证工作区链接不能隐式外写，批准期间替换链接不能改变目标。
#[cfg(unix)]
#[tokio::test]
async fn symlink_changes_do_not_extend_a_grant() {
    use std::os::unix::fs::symlink;
    let root = temp_workspace("external-link");
    let ws = root.join("work");
    fs::create_dir(&ws).unwrap();
    symlink(&root, ws.join("alias")).unwrap();
    symlink(root.join("before"), root.join("link")).unwrap();
    let steps = vec![
        ScriptedLlm::tool_call_reply(
            "implicit",
            "write",
            json!({"path":"alias/hidden", "content":"no"}),
        ),
        ScriptedLlm::tool_call_reply(
            "explicit",
            "write",
            json!({"path":"../link", "content":"no"}),
        ),
    ];
    let count = run(&ws, Default::default(), steps, |req| {
        assert_eq!(req.tool_call_id, "explicit");
        assert!(req.title.contains("before"));
        fs::remove_file(root.join("link")).unwrap();
        symlink(root.join("after"), root.join("link")).unwrap();
        "allow_once"
    })
    .await;
    assert_eq!(count, 1);
    for file in ["hidden", "before", "after"] {
        assert!(!root.join(file).exists());
    }
    fs::remove_dir_all(root).unwrap();
}
