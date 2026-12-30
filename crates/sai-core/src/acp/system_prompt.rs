//! 【系统提示词检视】【协议快照】定义内置内核向 TUI 离屏阅读器导出的系统提示词、
//! 运行期增量上下文以及顶层直连/延迟工具定义快照结构。

/// 单个工具定义的结构化展示快照（用于 `/system-prompt` 离屏阅读器）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolDefinitionSnapshot {
    /// 工具名称（与发送给模型或 `invoke_tool` 的名称一致）
    pub name: String,
    /// 工具所属命名空间（如 `fs` / `search` / `exec` / `memory` / `skills` / `gateway` / `code_mode`）
    pub namespace: String,
    /// 发送给模型的完整工具说明文案
    pub description: String,
    /// 格式化后的参数 JSON Schema 字符串
    pub parameters_json: String,
    /// 该工具定义预估占用的前缀 Token 数量
    pub estimated_tokens: u64,
    /// 是否直接随每轮请求放入顶层 `tools` 数组（`false` 表示延迟按需发现）
    pub direct: bool,
    /// 若为延迟工具，当前会话是否已通过 `tool_search` / `request_capability` 解锁
    pub unlocked: bool,
}

/// 当前会话载入的系统提示词、运行期增量上下文与全部工具定义的完整只读快照。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SystemPromptSnapshot {
    /// 当前会话 ID
    pub session_id: String,
    /// 激活模型标识（如 `provider/model`）
    pub model_label: String,
    /// 底层模型协议（如 `anthropic` / `openai-responses`）
    pub api_protocol: String,
    /// 当前执行模式（`default` / `accept-edits` / `yolo` / `plan`）
    pub execution_mode: String,
    /// 当前工具暴露模式（`direct` / `code_mode` / `code_mode_only`）
    pub tool_mode: String,
    /// 当前会话工作目录
    pub cwd: String,
    /// 系统提示词是否已在首轮冻结（`false` 表示首轮前实时预览，尚未锁定 KV 前缀）
    pub frozen: bool,
    /// 显式配置的指令文件加载摘要（未配置时为 `None`）
    pub instruction_file: Option<String>,
    /// 实际发送给模型的静态系统提示词完整正文
    pub system_prompt: String,
    /// 静态系统提示词预估 Token 数
    pub system_prompt_tokens: u64,
    /// 顶层直连工具定义合计预估 Token 数
    pub direct_tools_tokens: u64,
    /// 当前激活分支中存在的内部运行期上下文消息（`<runtime-context>` / `<goal-context>` / `<jev-preselect>`），
    /// 首轮前则包含即将下发的初始 `<runtime-context>` 预览
    pub runtime_contexts: Vec<String>,
    /// 顶层直接暴露并随每轮请求下发的工具定义列表（按实际发送顺序）
    pub direct_tools: Vec<ToolDefinitionSnapshot>,
    /// 延迟按需发现的工具定义列表
    pub deferred_tools: Vec<ToolDefinitionSnapshot>,
    /// 当前 Skills 暴露策略统计摘要
    pub skills_summary: String,
}

impl SystemPromptSnapshot {
    /// 返回固定前缀总估算 Token 数（静态系统提示词 + 顶层直接暴露工具定义）。
    ///
    /// 返回:
    /// - 固定前缀总 Token 估算值
    pub const fn total_prefix_tokens(&self) -> u64 {
        self.system_prompt_tokens
            .saturating_add(self.direct_tools_tokens)
    }
}
