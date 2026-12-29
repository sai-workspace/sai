//! 【内置内核】【工具联调】验证文件工具、命令执行和输出传递。

use super::*;

/// 【Shell】【缺失程序】用户指定的解释器失效时返回明确错误，避免将脚本交给其他程序执行。
#[tokio::test]
async fn missing_custom_shell_never_runs_the_script_with_default_shell() {
    let dir = temp_test_dir("missing-shell");
    let missing = dir.join("uninstalled-shell.exe");
    let spec = crate::kernel::tools::shell::ShellSpec::resolve(missing.to_str());
    let out = BashTool::new(spec)
        .execute(
            "missing",
            json!({"command":"echo unexpected"}),
            make_tool_ctx(dir.clone()),
        )
        .await;
    std::fs::remove_dir_all(dir).unwrap();
    assert!(out.is_error);
    assert!(out.display_output.contains("uninstalled-shell.exe"));
}

/// 【内置内核】【工具联调】验证文件修改、检索、脚本输出和截断边界。
#[tokio::test]
async fn core_tools_read_write_edit_bash_and_search_work_end_to_end() {
    let dir = temp_test_dir("tools");
    let ctx = make_tool_ctx(dir.clone());

    // 1. Write 带 CRLF 内容文件
    let w_out = WriteTool
        .execute(
            "c1",
            json!({ "path": "src/demo.txt", "content": "\u{feff}line1\r\nline2  \r\nline3\r\n" }),
            ctx.clone(),
        )
        .await;
    assert!(!w_out.is_error);
    assert_eq!(w_out.diffs.len(), 1);

    // 2. Edit 保留 BOM 与 CRLF 并支持跨行行尾空白宽松匹配与多块非重叠替换
    let e_out = EditTool
        .execute(
            "c2",
            json!({
                "path": "src/demo.txt",
                "edits": [
                    { "oldText": "line1", "newText": "LINE_ONE" },
                    { "oldText": "line2\nline3", "newText": "LINE_TWO\nline3" }
                ]
            }),
            ctx.clone(),
        )
        .await;
    assert!(!e_out.is_error, "edit failed: {}", e_out.display_output);
    assert_eq!(e_out.diffs.len(), 1);
    let disk = std::fs::read_to_string(dir.join("src/demo.txt")).unwrap();
    assert!(disk.starts_with('\u{feff}'));
    assert!(disk.contains("LINE_ONE\r\nLINE_TWO\r\nline3\r\n"));

    // 3. Edit 拒绝重叠区间
    let overlap = apply_edits_normalized(
        "abcdef",
        &[
            EditPatch {
                old_text: "abcd".into(),
                new_text: "1".into(),
            },
            EditPatch {
                old_text: "cdef".into(),
                new_text: "2".into(),
            },
        ],
        "f.txt",
    );
    assert!(overlap.is_err());

    // 4. Read 分页读取
    let r_out = ReadTool
        .execute(
            "c3",
            json!({ "path": "src/demo.txt", "offset": 2, "limit": 1 }),
            ctx.clone(),
        )
        .await;
    assert!(!r_out.is_error);
    assert!(r_out.display_output.contains("LINE_TWO"));
    assert!(r_out.display_output.contains("offset=3"));

    // 5. Grep / Find / Ls
    let g_out = GrepTool
        .execute(
            "c4",
            json!({ "pattern": "line_one", "ignoreCase": true, "glob": "*.txt" }),
            ctx.clone(),
        )
        .await;
    assert!(!g_out.is_error);
    assert!(g_out.display_output.contains("src/demo.txt:1:"));

    let f_out = FindTool
        .execute("c5", json!({ "pattern": "*.txt" }), ctx.clone())
        .await;
    assert!(f_out.display_output.contains("src/demo.txt"));

    let l_out = LsTool
        .execute("c6", json!({ "path": "." }), ctx.clone())
        .await;
    assert!(l_out.display_output.contains("src/"));

    // 6. Bash 执行与实时流式输出增量
    let streamed = Arc::new(std::sync::Mutex::new(String::new()));
    let streamed_c = Arc::clone(&streamed);
    let mut bash_ctx = ctx.clone();
    bash_ctx.on_output_delta = Arc::new(move |chunk| {
        streamed_c.lock().unwrap().push_str(&chunk);
    });
    let b_out = BashTool::default()
        .execute(
            "c7",
            json!({ "command": "echo hello_kernel_bash" }),
            bash_ctx,
        )
        .await;
    assert!(!b_out.is_error);
    assert!(b_out.display_output.contains("hello_kernel_bash"));
    assert!(streamed.lock().unwrap().contains("hello_kernel_bash"));

    // 7. 截断边界安全检查（中文多字节字符不 panic）
    let long_zh = "中文测试行\n".repeat(100);
    let head = truncate_head(&long_zh, 5, 40);
    assert!(head.truncated);
    let tail = truncate_tail(&long_zh, 5, 40);
    assert!(tail.truncated);

    let _ = std::fs::remove_dir_all(&dir);
}
