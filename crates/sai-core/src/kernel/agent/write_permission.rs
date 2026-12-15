//! 【文件工具】【写入审批】提取本次调用涉及的实际文件，限制授权范围。

use std::path::Path;

use serde_json::Value;

use crate::kernel::tools::{apply_patch, path_guard::WriteScope};

/// 【文件工具】【预检写入】根据工具 name 和参数 args 获取 cwd 下的目标快照，子任务仅允许工作区内写入。
pub(super) fn inspect(
    cwd: &Path,
    name: &str,
    args: &Value,
    worker_depth: usize,
) -> Result<WriteScope, String> {
    // 1. 补丁与执行阶段使用同一个解析器，包含删除、移动及新增目标
    let paths = match name {
        "write" | "edit" => vec![
            args["path"]
                .as_str()
                .ok_or_else(|| format!("{name} 参数缺失: path"))?
                .trim()
                .to_owned(),
        ],
        "apply_patch" => apply_patch::review_paths(args)?.0,
        _ => return Ok(WriteScope::default()),
    };
    // 2. 子任务即使继承主会话的自动执行模式，也不能越出自己的工作目录
    let scope = WriteScope::inspect(cwd, paths)?;
    if worker_depth > 0 && !scope.external().is_empty() {
        return Err("子任务仅可写入自己的工作区，请由主会话处理外部文件".into());
    }
    Ok(scope)
}
