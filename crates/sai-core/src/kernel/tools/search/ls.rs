//! 【代码检索】【目录列举工具】提供单层目录排序列举（`ls`）与头截断输出。

use serde_json::{Value, json};

use crate::kernel::tools::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, truncate_head};
use crate::kernel::tools::{
    BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk, resolve_tool_path,
};

/// 内置目录列举工具（`ls`）。
pub struct LsTool;

impl KernelTool for LsTool {
    fn name(&self) -> &'static str {
        "ls"
    }

    fn description(&self) -> &'static str {
        "List files and subdirectories in a directory, sorted alphabetically with trailing '/' on directories."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Directory path to list (defaults to current working directory)"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of entries to return (default: 500)"
                }
            }
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn title_for_args(&self, args: &Value) -> String {
        args["path"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(".")
            .to_string()
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let dir = args["path"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|p| resolve_tool_path(&ctx.cwd, p))
                .unwrap_or_else(|| ctx.cwd.clone());
            let limit = args["limit"].as_u64().unwrap_or(500).clamp(1, 2000) as usize;

            // 1. 异步读取目标目录条目，为子目录追加尾斜杠
            let mut entries = match tokio::fs::read_dir(&dir).await {
                Ok(rd) => rd,
                Err(err) => {
                    return ToolOutput::err_text(format!(
                        "无法读取目录 `{}`: {err}",
                        dir.display()
                    ));
                }
            };
            let mut names = Vec::new();
            while let Ok(Some(entry)) = entries.next_entry().await {
                let mut name = entry.file_name().to_string_lossy().into_owned();
                if let Ok(ft) = entry.file_type().await
                    && ft.is_dir()
                {
                    name.push('/');
                }
                names.push(name);
            }

            // 2. 按忽略大小写字母序排列并执行条数与字节头截断
            names.sort_by_key(|a| a.to_ascii_lowercase());
            let total = names.len();
            let truncated_by_limit = total > limit;
            names.truncate(limit);
            if names.is_empty() {
                return ToolOutput::ok_text("(empty directory)");
            }
            let joined = names.join("\n");
            let trunc = truncate_head(&joined, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
            let mut out = trunc.text;
            if truncated_by_limit {
                out.push_str(&format!("\n\n[Showing {limit} of {total} entries]"));
            }
            ToolOutput::ok_text(out)
        })
    }
}
