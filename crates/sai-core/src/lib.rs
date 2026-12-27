//! `sai-core`：无头多协议 Agent 内核、ACP v1 客户端、Code Mode JS 沙盒、
//! Jev System One 路由/审计、Goal 长程自治、Worker 编排协议与树状 JSONL 会话存储。
//! 供 `sai` 终端前端（`sai-tui`）与 `Winc` 桌面端共享，零 GUI / TUI 渲染依赖。

#![allow(
    missing_docs,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::doc_markdown
)]

pub mod acp;
pub mod background;
pub mod completion;
pub mod kernel;
pub mod paths;
pub mod prefs;
pub mod session_discovery;
pub mod subagent;
pub mod todo;
pub mod transcript;
pub mod usage_stats;
pub mod worker;

pub use kernel::tools::image_norm::{
    DecodedRaster, NormalizedImage, RasterDecoderFn, normalize_image_for_llm, set_raster_decoder,
};
pub use kernel::{BuiltinBackend, BuiltinLaunchConfig, WincAiBridge};
pub use prefs::{AgentPrefs, QueuedMode, UserPrefs};
pub use session_discovery::{
    DEFAULT_MAX_SESSIONS_PER_BACKEND, DiscoveryRoots, backend_display_badge, canonical_backend_id,
    discover_all_backend_sessions, discover_sessions_from_roots, merge_backend_sessions,
};
pub use transcript::{ToolLabelStyle, Transcript};
pub use worker::bridge::WorkerHostBridge;
pub use worker::runtime::{
    DetachedWorkerTransfer, SessionRegistryBridge, WorkerBackendFactory, WorkerDetailSnapshot,
    WorkerRuntimeConfig, WorkerRuntimeEvent, WorkerRuntimeHandle, WorkerTranscriptLine,
};
pub use worker::{
    LiveSessionBrief, WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse, WorkerSummary,
};

/// 将原始字节编码为标准 Base64 字符串。
///
/// 参数:
/// - `bytes`: 待编码原始字节切片
///
/// 返回:
/// - 标准 Base64 编码字符串
pub fn encode_base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// 将标准 Base64 字符串解码为原始字节；格式非法时返回 `None`。
///
/// 参数:
/// - `input`: Base64 字符串
///
/// 返回:
/// - 解码后的字节数组，非法输入返回 `None`
pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(input.trim())
        .ok()
}

#[cfg(test)]
mod tests {
    use super::{decode_base64, encode_base64};

    #[test]
    fn base64_roundtrip_and_invalid_input() {
        for sample in [
            b"".as_slice(),
            b"a",
            b"ab",
            b"abc",
            &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A],
        ] {
            let encoded = encode_base64(sample);
            assert_eq!(decode_base64(&encoded).as_deref(), Some(sample));
        }
        assert_eq!(
            decode_base64("  YWJj \n").as_deref(),
            Some(b"abc".as_slice())
        );
        assert!(decode_base64("!!!not_base64!!!").is_none());
    }
}
