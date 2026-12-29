//! 【Shell】【请求回归】通过内置会话核对脚本、模型工具定义和提示词所使用的解释器。

use super::*;
use crate::kernel::tools::exposure::{ToolMode, ToolPolicyConfig};

/// 【Shell】【重载命令】在同一会话中切换实际解释器，核对首轮提示词、增量和命令执行结果。
#[tokio::test]
async fn agent_shell_reload_updates_schema_and_real_interpreter_together() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    // 1. 【Shell】【独立配置】先使用系统 sh，将另一个程序留给终端
    let ws = temp_ws("shell");
    let agent = ws.join("agent.json");
    let custom = ws.join("custom-shell");
    fs::write(
        &custom,
        "#!/bin/sh\nprintf 'interpreter=%s arg=%s\\n' \"$1\" \"$2\"\n",
    )
    .unwrap();
    fs::set_permissions(&custom, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        &agent,
        json!({"shell":{"agent":"/bin/sh", "terminal":"pwsh"}}).to_string(),
    )
    .unwrap();
    let llm = Arc::new(RecordingMockLlm::new(vec![
        RecordingMockLlm::text("first"),
        RecordingMockLlm::tool_calls(vec![("shell1", "bash", json!({"command":"test script"}))]),
        RecordingMockLlm::tool_calls(vec![(
            "shell2",
            "exec",
            json!({"code":"text(await tools.bash({command:'nested script'}))", "yield_time_ms":5000}),
        )]),
        RecordingMockLlm::text("second"),
    ]));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let cwd = ws.display().to_string();
    let backend = BuiltinBackend::spawn_with_client(
        cwd.clone(),
        vec![],
        BuiltinLaunchConfig {
            models_path: Some(ws.join("models.json")),
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            tool_policy: Some(ToolPolicyConfig {
                mode: ToolMode::CodeMode,
                ..Default::default()
            }),
            ..Default::default()
        },
        llm.clone(),
        tx,
    );
    backend.send(AcpCommand::NewSession { cwd });
    let sid = wait_session_ready(&mut rx).await;
    // 2. 【Shell】【热重载】第二轮通过与 /shell 相同的通知切换命令程序
    for prompt_id in [1, 2] {
        if prompt_id == 2 {
            fs::write(
                &agent,
                json!({"shell":{"agent":custom,"terminal":"cmd.exe"}}).to_string(),
            )
            .unwrap();
            backend.send(AcpCommand::SetConfigOption {
                session_id: sid.clone(),
                config_id: "__reload_shell__".into(),
                value: String::new(),
            });
        }
        backend.send(AcpCommand::Prompt {
            prompt_id,
            session_id: sid.clone(),
            text: "test".into(),
            images: vec![],
        });
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            collect_prompt_events(&mut rx, prompt_id),
        )
        .await
        .unwrap();
    }
    // 3. 【Shell】【请求内容】固定前缀保持不变，工具定义和增量说明都指向新程序
    let seen = llm.seen_calls();
    assert_eq!(seen.len(), 4);
    let first = &seen[0].1;
    let next = &seen[1].1;
    assert!(first.system_prompt.contains("shell=sh,"));
    assert!(first.system_prompt.contains("POSIX shell"));
    assert_eq!(first.system_prompt, next.system_prompt);
    for (ctx, name) in [(first, "`sh`"), (next, "`custom-shell`")] {
        let schema = ctx.tools.iter().find(|t| t.name == "bash").unwrap();
        assert!(schema.description.contains(name));
        assert!(
            schema.parameters["properties"]["command"]["description"]
                .as_str()
                .unwrap()
                .contains(name)
        );
    }
    let messages = &seen[3].1.messages;
    let updates: Vec<_> = messages
        .iter()
        .filter_map(|m| {
            let LlmMessage::User { content, .. } = m else {
                return None;
            };
            content.iter().find_map(|b| match b {
                ContentBlock::Text { text } if text.contains("supersedes earlier shell") => {
                    Some(text)
                }
                _ => None,
            })
        })
        .collect();
    assert_eq!(updates.len(), 1);
    let (_, catalog) = updates[0].split_once("<code-mode-catalog-delta>").unwrap();
    assert!(catalog.contains("tools.bash") && catalog.contains("`custom-shell`"));

    // 4. 【Shell】【执行结果】直接调用与 Code Mode 内嵌调用必须向同一解释器传递完整脚本
    for (tool, script) in [("bash", "test script"), ("exec", "nested script")] {
        let expected = format!("interpreter=-c arg={script}");
        assert!(
            messages.iter().any(|m| matches!(m,
                LlmMessage::ToolResult { tool_name, content, is_error: false, .. }
                    if tool_name == tool && content.iter().any(|b| matches!(b,
                        ContentBlock::Text { text } if text.contains(&expected)
                    ))
            )),
            "{tool} 没有使用自定义程序"
        );
    }
    backend.shutdown().await;
    fs::remove_dir_all(ws).unwrap();
}
