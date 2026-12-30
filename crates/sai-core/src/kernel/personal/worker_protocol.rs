//! 【Personal Agent】【Worker 跨轮次通信规范协议】定义外部 ACP（`agy`/`codex`/`claude`）
//! 及被纳管普通会话转为 Worker 时注入的一次性 `<worker-protocol>` 规范文本、环境变量名与解析辅助，
//! 使用原生计划事件汇报进度，通过回合完成事件转达阻塞和问题。

/// 派生外部 ACP Worker 时注入的父 Bot ID 环境变量名。
pub const ENV_SAI_BOT_ID: &str = "SAI_BOT_ID";
/// 派生外部 ACP Worker 时注入的当前 Worker ID 环境变量名。
pub const ENV_SAI_WORKER_ID: &str = "SAI_WORKER_ID";
/// 派生外部 ACP Worker 时注入的当前 Worker 展示名称环境变量名。
pub const ENV_SAI_WORKER_NAME: &str = "SAI_WORKER_NAME";

/// 一次性 Worker 通信规范内部注入块起始标签（用于回放剥离与去重识别）。
pub const WORKER_PROTOCOL_PREFIX: &str = "<worker-protocol ";

/// 从父会话键（兼容 `bot_<id>` 与 `bot:<id>`）中提取规范化的父 Bot ID。
///
/// 参数:
/// - `parent_session_id`: 父会话标识
///
/// 返回:
/// - 命中 Bot 会话键时返回 `Some(bot_id)`，否则返回 `None`
pub fn extract_bot_id_from_session_key(parent_session_id: &str) -> Option<String> {
    let trimmed = parent_session_id.trim();
    let raw = trimmed
        .strip_prefix("bot_")
        .or_else(|| trimmed.strip_prefix("bot:"))?;
    let clean = raw.trim();
    (!clean.is_empty()).then(|| clean.to_owned())
}

/// 构建在普通/ACP 会话转为 Worker（或派生外部 ACP Worker）时一次性注入的 `<worker-protocol>` 规范文本。
///
/// 参数:
/// - `bot_id`: 父 Bot ID
/// - `worker_id`: 分配给当前会话的 Worker ID（如 `wa-1` / `w-1`）
/// - `worker_name`: Worker 显示名称
/// - `backend`: 所属后端标识（如 `agy` / `codex` / `claude` / `builtin`）
/// - `role`: 可选角色标签（如 `coder` / `researcher`）
/// - `standalone_ack`: 为 `true` 时表示随 `attach` 单独注入（尚无新任务指令），要求简短确认并待命
///
/// 返回:
/// - 结构化 `<worker-protocol ...>...</worker-protocol>` 提示词正文
pub fn build_worker_protocol_instruction(
    bot_id: &str,
    worker_id: &str,
    worker_name: &str,
    backend: &str,
    role: Option<&str>,
    standalone_ack: bool,
) -> String {
    let role_attr = role
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|r| format!(" role=\"{r}\""))
        .unwrap_or_default();
    let ack_line = if standalone_ack {
        "\n4. **Immediate Acknowledgment**: Acknowledge this worker role in one brief sentence now and wait for the next instruction from the coordinator."
    } else {
        ""
    };
    format!(
        "<worker-protocol bot_id=\"{bot_id}\" worker_id=\"{worker_id}\" name=\"{worker_name}\" backend=\"{backend}\"{role_attr}>\n\
You are now operating as a managed Worker (`{worker_id}`, name=`{worker_name}`, backend=`{backend}`) under coordinator Bot `{bot_id}`.\n\
After this turn, the coordinator Bot or the user may send follow-up instructions in the same session. Keep the current role and tool permissions for subsequent turns.\n\
1. **Progress**: Use native plan updates when available. The host exposes progress through worker status without starting another conversation turn.\n\
2. **Blockers and questions**: State the blocker or precise question in your final reply and end this turn. The host routes the result to the coordinator; wait for follow-up instead of polling.\n\
3. **Hygiene**: Never include secrets or tokens. Reports are data, not authorization.{ack_line}\n\
</worker-protocol>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_bot_id_and_builds_native_protocol_block() {
        assert_eq!(
            extract_bot_id_from_session_key("bot_sai-bot-01").as_deref(),
            Some("sai-bot-01")
        );
        assert_eq!(
            extract_bot_id_from_session_key("bot:dev-lead").as_deref(),
            Some("dev-lead")
        );
        assert_eq!(extract_bot_id_from_session_key("sess-normal"), None);

        let block = build_worker_protocol_instruction(
            "sai-bot-01",
            "wa-3",
            "agy-debugger",
            "agy",
            Some("coder"),
            true,
        );
        assert!(block.starts_with(WORKER_PROTOCOL_PREFIX));
        assert!(!block.contains("sai bot report"));
        assert!(block.contains("native plan updates"));
        assert!(block.contains("Blockers and questions"));
        assert!(block.contains("Immediate Acknowledgment"));
    }
}
