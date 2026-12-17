//! 【内置内核】【Write 工具】原子化新建或覆写文件，自动创建父目录并通过文件写锁防并发覆盖，同时生成前端 Diff。

use serde_json::{Value, json};

use crate::acp::ToolDiff;
use crate::kernel::ai::ContentBlock;

use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

/// 内置文件写入工具。
pub struct WriteTool;

impl KernelTool for WriteTool {
    fn name(&self) -> &'static str {
        "write"
    }

    fn description(&self) -> &'static str {
        "Write content to a file. Creates the file if it doesn't exist, overwrites if it does, and automatically creates parent directories."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the file to write (relative or absolute)"
                },
                "content": {
                    "type": "string",
                    "description": "Complete content to write to the file"
                }
            },
            "required": ["path", "content"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Write
    }

    fn title_for_args(&self, args: &Value) -> String {
        args["path"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("write")
            .to_string()
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(raw_path) = args["path"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ToolOutput::err_text("write 参数缺失: path 不能为空");
            };
            let Some(content) = args["content"].as_str() else {
                return ToolOutput::err_text("write 参数缺失: content 必须为字符串");
            };
            let abs = match ctx.write_scope.resolve(&ctx.cwd, raw_path) {
                Ok(p) => p,
                Err(msg) => return ToolOutput::err_text(format!("write 路径校验失败: {msg}")),
            };

            // 1. 获取目标路径写锁，避免并发工具交错覆写同一文件
            let file_lock = ctx.file_locks.lock_for(&abs);
            let _guard = file_lock.lock().await;
            if *ctx.cancel.borrow() {
                return ToolOutput::err_text("操作已取消");
            }

            if let Some(parent) = abs.parent()
                && !parent.as_os_str().is_empty()
                && let Err(err) = tokio::fs::create_dir_all(parent).await
            {
                return ToolOutput::err_text(format!("创建父目录失败: {err}"));
            }

            let old_text = tokio::fs::read_to_string(&abs).await.unwrap_or_default();
            if ctx.write_scope.resolve(&ctx.cwd, raw_path).as_ref() != Ok(&abs) {
                return ToolOutput::err_text("写入目标已变化，请重新发起操作");
            }
            if let Err(err) = tokio::fs::write(&abs, content).await {
                return ToolOutput::err_text(format!("写入文件 `{raw_path}` 失败: {err}"));
            }

            let msg = format!("Successfully wrote {} bytes to {raw_path}", content.len());
            ToolOutput {
                content: vec![ContentBlock::Text { text: msg.clone() }],
                is_error: false,
                display_output: msg,
                diffs: vec![ToolDiff {
                    path: raw_path.to_string(),
                    old_text,
                    new_text: content.to_string(),
                }],
                images: Vec::new(),
                terminate: false,
                keep_open: false,
            }
        })
    }
}
