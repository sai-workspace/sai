//! 【个人助手】【操作审批】只提供当前操作的单次授权，不写入宿主的长期工具白名单。

use crate::acp::{PermissionOption, PermissionRequest};
use crate::kernel::tools::KernelTool;
use serde_json::Value;

/// 【个人助手】【生成审批】接收会话、调用编号、工具与完整参数，返回绑定该调用的审批请求。
pub(super) fn permission_request(
    session_id: &str,
    call_id: &str,
    tool: &dyn KernelTool,
    args: &Value,
) -> PermissionRequest {
    PermissionRequest {
        rpc_id: Value::String(format!("perm_{call_id}")),
        session_id: session_id.to_owned(),
        tool_call_id: call_id.to_owned(),
        title: format!("{}: {}", tool.name(), tool.title_for_args(args)),
        kind: tool.effective_risk(args).acp_kind().into(),
        raw_input: Some(args.clone()),
        options: [("allow_once", "本次允许"), ("reject_once", "拒绝")]
            .into_iter()
            .map(|(kind, name)| PermissionOption {
                kind: kind.into(),
                option_id: kind.into(),
                name: name.into(),
            })
            .collect(),
        audit_escalation: None,
    }
}
