//! 【上下文自管理】【内核 `/freehand` 斜杠命令处理器】支持查询 FreeHand 完整遥测状态、
//! 开关实验性模型上下文自管理以及切换 `auto-compact` 阈值回退，并自动持久化至 `agent.json` 与热同步当前会话。

use std::sync::Arc;

use tokio::sync::Mutex as AsyncMutex;

use super::agent::BuiltinSession;
use super::agent::compaction_driver::current_fixed_prefix_tokens;
use super::agent::loop_runner::LoopRuntime;
use super::config_store::{agent_config_path, save_freehand_config};
use super::session::freehand::ContextFreehandConfig;
use super::session::freehand::config::parse_bool_toggle;
use super::session::freehand::status::status_with_settings;

/// 【上下文自管理】【分发 `/freehand` 命令】处理无参/`status`/`on`/`off`/`toggle`/`auto-compact on|off`。
///
/// 参数:
/// - `runtime`: 内核共享运行时依赖
/// - `session`: 当前内置会话状态锁
/// - `arg`: `/freehand` 后的原始参数文本
///
/// 返回:
/// - 面向用户展示的中文结果文本或完整状态报告
pub(super) async fn handle_freehand_slash(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    arg: &str,
) -> String {
    let trimmed = arg.trim();

    // 1. 无参或 `status`：返回当前会话完整 FreeHand 状态与压缩遥测报告
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("status") {
        let guard = session.lock().await;
        let fixed_prefix = current_fixed_prefix_tokens(&guard, runtime);
        return status_with_settings(
            &guard.tree,
            guard.model.effective_context_window(),
            fixed_prefix,
            guard.freehand,
            runtime.compaction,
        );
    }

    // 2. 解析开关或 `auto-compact` 子命令并计算目标配置
    let tokens: Vec<String> = trimmed
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let current_cfg = { session.lock().await.freehand };
    let next_cfg = match tokens.as_slice() {
        [single] if single == "toggle" => ContextFreehandConfig {
            enabled: !current_cfg.enabled,
            ..current_cfg
        },
        [single] => {
            let Some(enabled) = parse_bool_toggle(single) else {
                return usage_hint().into();
            };
            ContextFreehandConfig {
                enabled,
                ..current_cfg
            }
        }
        [first, second]
            if matches!(
                first.as_str(),
                "auto-compact" | "auto_compact" | "autocompact"
            ) =>
        {
            let Some(auto_compact) = parse_bool_toggle(second) else {
                return usage_hint().into();
            };
            ContextFreehandConfig {
                auto_compact,
                ..current_cfg
            }
        }
        _ => return usage_hint().into(),
    };

    // 3. 持久化至 `agent.json` 并原地热更新共享配置、会话路由器与运行期增量上下文标记
    let persist_note = persist_kernel_freehand_config(runtime, next_cfg);
    runtime.config.set_freehand_config(next_cfg);
    let direct_count = {
        let mut guard = session.lock().await;
        guard.set_freehand(next_cfg, &runtime.tools);
        guard.pending_disk_context_refresh = true;
        guard.tool_router.direct_names().len()
    };

    let state_desc = if next_cfg.enabled {
        if next_cfg.auto_compact {
            "已开启（模型通过 `context_freehand` 自管理上下文，同时保留阈值自动压缩回退）"
        } else {
            "已开启（已替换内置自动压缩与闲置微压缩，由模型通过 `context_freehand` 自管理上下文；超限急救与手动 `/compact` 保持可用）"
        }
    } else {
        "已关闭（已恢复 sai 内置自动压缩与闲置微压缩，隐藏 `context_freehand` 工具）"
    };

    format!(
        "实验性 FreeHand 上下文自管理{state_desc}（当前顶层工具 {direct_count} 个）{persist_note}。"
    )
}

/// 解析内置内核写回 `agent.json` 所依赖的 `models.json` 路径（遵循显式覆盖与临时模式隔离）。
fn resolve_kernel_models_save_path(runtime: &LoopRuntime) -> Option<std::path::PathBuf> {
    let launch = runtime.config.launch();
    launch.models_path.clone().or_else(|| {
        (!launch.ephemeral)
            .then(crate::paths::kernel_models_path)
            .flatten()
    })
}

/// 将 `ContextFreehandConfig` 持久化到共享 `agent.json`，返回附注文本。
fn persist_kernel_freehand_config(runtime: &LoopRuntime, cfg: ContextFreehandConfig) -> String {
    let Some(path) = resolve_kernel_models_save_path(runtime) else {
        return String::new();
    };
    match save_freehand_config(&path, cfg) {
        Ok(_) => {
            let _ = runtime.config.reload_from_disk(false);
            format!("，已持久化至 `{}`", agent_config_path(&path).display())
        }
        Err(err) => format!("（仅当前会话生效，写盘失败：{err}）"),
    }
}

const fn usage_hint() -> &'static str {
    "用法：`/freehand [status|on|off|toggle|auto-compact on|auto-compact off]`"
}
