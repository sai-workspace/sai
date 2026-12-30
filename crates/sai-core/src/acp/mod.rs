//! ACP v1 JSON-RPC 2.0 异步协议模型与客户端（stdio 子进程传输与统一后端句柄）。

#![allow(missing_docs)]

pub mod backend;
mod client;
pub mod config;
#[cfg(test)]
mod config_tests;
mod elicitation_parse;
pub mod env;
mod export_result;
mod forms;
mod incoming;
#[cfg(test)]
mod incoming_tests;
mod parse;
mod process;
pub mod quota;
pub mod session_tree;
pub mod system_prompt;
pub mod tool_images;
pub mod tool_norm;
#[cfg(test)]
mod tool_norm_tests;
mod tool_title;
pub mod types;

pub use backend::{
    BackendHandle, ResolvedAcpSpec, binary_exists_in_path, program_exists, resolve_acp_spec,
    resolve_acp_spec_with_config, split_command_tokens,
};
pub use client::AcpClient;
pub use config::{
    AcpBackendEntry, AcpConfig, BUILTIN_ACP_PRESET_IDS, EffectiveAcpBackend,
    builtin_acp_preset_defaults, combine_entry_and_launch, format_command_preview,
    is_builtin_kernel_alias, is_builtin_preset_id, normalize_backend_key,
};
pub use env::{
    format_acp_env_inline, format_acp_env_multiline, merge_acp_env, normalize_acp_env_map,
    parse_acp_env_text, validate_acp_env_map,
};
pub use parse::decode_acp_cwd;
pub use session_tree::{
    SessionTreeNavigated, SessionTreeNode, SessionTreeNodeKind, SessionTreeSnapshot,
};
pub use system_prompt::{SystemPromptSnapshot, ToolDefinitionSnapshot};
pub use types::*;

/// 挂起等待 ACP 后端响应的请求类别。
pub(super) enum PendingKind {
    Initialize,
    Authenticate {
        agent_name: String,
        agent_version: String,
    },
    NewSession,
    LoadSession {
        session_id: String,
    },
    ListSessions,
    Prompt {
        prompt_id: u64,
    },
    SetConfigOption,
    QuotaStatus(quota::QuotaReply),
    SetLegacyModel {
        model_id: String,
    },
    SetMode,
}
