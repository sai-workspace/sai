//! 【内置内核】【发送文件】校验模型参数并将本地文件请求交给当前会话的出站运行时。

use std::path::Path;

use serde_json::{Value, json};

use super::{ImFileKind, ImFileReceipt, ImFileRequest};
use crate::kernel::tools::exposure::{ToolExposure, ToolSearchMeta};
use crate::kernel::tools::{
    BoxFuture, KernelTool, ToolContext, ToolExecutionMode, ToolOutput, ToolRisk, resolve_tool_path,
};

pub const SEND_FILE_TOOL_NAME: &str = "send_file";

pub struct SendFileTool;

impl ImFileRequest {
    /// 【内置内核】【校验外发参数】按会话目录 `cwd` 解析工具参数 `args`，返回请求或字段错误。
    pub(crate) fn parse(args: &Value, cwd: &Path) -> Result<Self, &'static str> {
        // 1. 【内置内核】【校验外发参数】拒绝额外字段，禁止模型指定接收人或通道
        let obj = args.as_object().ok_or("send_file 参数必须是对象")?;
        if obj
            .keys()
            .any(|key| !matches!(key.as_str(), "path" | "caption" | "kind"))
        {
            return Err("send_file 只接受 path、caption 和 kind");
        }
        let path = obj
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.trim_start_matches('@').is_empty() && !s.contains(char::is_control))
            .ok_or("path 必须是非空的本地文件路径")?;

        // 2. 【内置内核】【校验外发参数】仅在省略可选字段时使用默认值
        let caption = match obj.get("caption") {
            None => None,
            Some(Value::String(s)) => Some(s.trim()).filter(|s| !s.is_empty()).map(str::to_owned),
            _ => return Err("caption 必须是字符串"),
        };
        let kind = match obj.get("kind") {
            None => ImFileKind::Auto,
            Some(Value::String(value)) => match value.as_str() {
                "auto" => ImFileKind::Auto,
                "file" => ImFileKind::File,
                "image" => ImFileKind::Image,
                "video" => ImFileKind::Video,
                _ => return Err("kind 必须是 auto、file、image 或 video"),
            },
            _ => return Err("kind 必须是字符串"),
        };
        Ok(Self {
            path: resolve_tool_path(cwd, path),
            caption,
            kind,
        })
    }
}

impl KernelTool for SendFileTool {
    /// 返回模型调用的工具名称。
    fn name(&self) -> &'static str {
        SEND_FILE_TOOL_NAME
    }

    /// 返回文件外发工具的用途和会话限制。
    fn description(&self) -> &'static str {
        "Send a local file to the current IM conversation. Only use when requested. A queued result does not confirm delivery."
    }

    /// 返回仅含路径、说明和媒体类型的参数定义。
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1, "description": "Local file path, absolute or relative to the session working directory."},
                "caption": {"type": "string", "description": "Optional text sent with the file."},
                "kind": {"type": "string", "enum": ["auto", "file", "image", "video"], "default": "auto"}
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    /// 返回执行级风险，确保外发经过权限检查且不参与只读预执行。
    fn risk(&self) -> ToolRisk {
        ToolRisk::Execute
    }

    /// 返回串行策略，避免同批文件在生成完成前就提交发送。
    fn execution_mode(&self) -> ToolExecutionMode {
        ToolExecutionMode::Sequential
    }

    /// 返回仅供模型直接调用的暴露方式，使文件审批与顶层调用一一对应。
    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::DirectModelOnly
    }

    /// 返回延迟加载时使用的检索信息。
    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "im",
            keywords: &[
                "send",
                "file",
                "attachment",
                "image",
                "video",
                "发送文件",
                "附件",
            ],
        }
    }

    /// 从调用参数 `args` 提取文件路径作为工具标题，缺失时返回工具名。
    fn title_for_args(&self, args: &Value) -> String {
        args["path"]
            .as_str()
            .unwrap_or(SEND_FILE_TOOL_NAME)
            .to_owned()
    }

    /// 【内置内核】【发送文件】按调用标识 `_call_id` 对应的参数 `args` 与会话上下文 `ctx` 提交文件，返回文本回执或错误。
    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            // 1. 【内置内核】【发送文件】校验请求并确认宿主已绑定当前会话
            let request = match ImFileRequest::parse(&args, &ctx.cwd) {
                Ok(request) => request,
                Err(error) => return ToolOutput::err_text(error),
            };
            let Some(runtime) = ctx.im_runtime else {
                return ToolOutput::err_text("当前会话没有可用的文件发送通道");
            };
            if *ctx.cancel.borrow() {
                return ToolOutput::err_text("文件发送已取消");
            }

            // 2. 【内置内核】【发送文件】按通道实际返回的进度区分排队与发送成功
            match runtime.send_file(request).await {
                Ok(ImFileReceipt::Queued) => {
                    ToolOutput::ok_text("文件已加入当前会话的发送队列，尚未确认送达")
                }
                Ok(ImFileReceipt::Sent) => ToolOutput::ok_text("文件已发送到当前会话"),
                Err(error) => ToolOutput::err_text(error),
            }
        })
    }
}
