//! 【内置内核】【Code Mode 嵌套调用追踪与失败归因】记录单次 Cell 内的嵌套工具调用状态，
//! 当包含多次工具调用的脚本中途报错时，输出失败调用定位及已完成调用数量，避免模型误判为整体回滚而重复写入。

use serde_json::Value;

/// 失败归因摘要中单条参数预览的最大字符数。
const MAX_ARGS_PREVIEW_CHARS: usize = 300;

/// 单次嵌套工具调用的执行终态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NestedCallStatus {
    Running,
    Completed,
    Error,
}

/// 单次嵌套工具调用的精简审计记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedCallRecord {
    pub id: u64,
    pub tool_name: String,
    pub args_preview: String,
    pub status: NestedCallStatus,
}

/// 将嵌套工具入参压缩为单行紧凑 JSON 并在安全 UTF-8 字符边界截断。
///
/// 参数:
/// - `args`: 原始工具入参 JSON
///
/// 返回:
/// - 截断后的参数预览字符串
pub fn format_args_preview(args: &Value) -> String {
    let raw = serde_json::to_string(args).unwrap_or_else(|_| "{}".into());
    if raw.chars().count() <= MAX_ARGS_PREVIEW_CHARS {
        return raw;
    }
    let head: String = raw.chars().take(MAX_ARGS_PREVIEW_CHARS).collect();
    format!("{head}…")
}

/// 【内置内核】【生成多步脚本失败归因摘要】仅当脚本执行了至少 2 次嵌套调用且最终失败时生效，
/// 指明失败的具体调用及此前已成功完成的调用数量（提醒副作用不会自动回滚）。
///
/// 参数:
/// - `records`: 按发起顺序记录的本次 Cell 嵌套调用列表
///
/// 返回:
/// - 需要附加到错误输出尾部的诊断文本；不满足条件时返回 `None`
pub fn format_failure_attribution(records: &[NestedCallRecord]) -> Option<String> {
    if records.len() < 2 {
        return None;
    }

    let failed: Vec<&NestedCallRecord> = records
        .iter()
        .filter(|r| r.status == NestedCallStatus::Error)
        .collect();
    let completed = records
        .iter()
        .filter(|r| r.status == NestedCallStatus::Completed)
        .count();

    if failed.is_empty() && completed == 0 {
        return None;
    }

    let mut lines: Vec<String> = Vec::new();

    // 1. 精确定位失败的工具调用及其紧凑入参摘要
    if failed.len() == 1 {
        let call = failed[0];
        lines.push(format!(
            "Failed call: {}({})",
            call.tool_name, call.args_preview
        ));
    } else if failed.len() > 1 {
        let brief: Vec<String> = failed
            .iter()
            .take(3)
            .map(|c| format!("{}({})", c.tool_name, c.args_preview))
            .collect();
        let suffix = if failed.len() > 3 {
            format!(" (+{} more)", failed.len() - 3)
        } else {
            String::new()
        };
        lines.push(format!(
            "Failed calls ({}): {}{suffix}",
            failed.len(),
            brief.join("; ")
        ));
    }

    // 2. 明确提示此前已完成调用的副作用未被自动撤销
    if completed > 0 {
        lines.push(format!(
            "Other calls completed: {completed}. A failed script doesn't undo them."
        ));
    }

    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn skips_single_call_and_formats_multi_call_partial_failure() {
        let single = vec![NestedCallRecord {
            id: 1,
            tool_name: "read".into(),
            args_preview: r#"{"path":"missing.rs"}"#.into(),
            status: NestedCallStatus::Error,
        }];
        assert!(format_failure_attribution(&single).is_none());

        let multi = vec![
            NestedCallRecord {
                id: 1,
                tool_name: "write".into(),
                args_preview: format_args_preview(&json!({ "path": "a.txt" })),
                status: NestedCallStatus::Completed,
            },
            NestedCallRecord {
                id: 2,
                tool_name: "edit".into(),
                args_preview: format_args_preview(&json!({ "path": "b.txt" })),
                status: NestedCallStatus::Completed,
            },
            NestedCallRecord {
                id: 3,
                tool_name: "bash".into(),
                args_preview: format_args_preview(&json!({ "command": "cargo test" })),
                status: NestedCallStatus::Error,
            },
        ];
        let summary = format_failure_attribution(&multi).expect("should emit attribution");
        assert!(summary.contains(r#"Failed call: bash({"command":"cargo test"})"#));
        assert!(summary.contains("Other calls completed: 2. A failed script doesn't undo them."));
    }

    #[test]
    fn truncates_long_multibyte_args_preview_safely() {
        let long = json!({ "content": "中文字符测试".repeat(80) });
        let preview = format_args_preview(&long);
        assert!(preview.ends_with('…'));
        assert!(preview.chars().count() <= MAX_ARGS_PREVIEW_CHARS + 1);
    }
}
