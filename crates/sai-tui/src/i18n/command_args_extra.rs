//! 【TUI】【扩展斜杠子命令规格】存放标题、重命名、布局宽度、速览与实验性 FreeHand 等
//! 子命令双语补全表，保持 `command_args.rs` 精简在单文件行数上限内。

use super::command_args::SlashArgSpec;

pub(super) const TITLE_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "on",
        "开启首轮后自动命名会话标题",
        "Enable auto session naming",
    ),
    SlashArgSpec::leaf(
        "off",
        "关闭自动命名（仅用首句占位或手动改名）",
        "Disable auto session naming",
    ),
    SlashArgSpec::leaf(
        "toggle",
        "切换会话自动命名开关",
        "Toggle auto session naming",
    ),
    SlashArgSpec::leaf("model", "打开标题模型选择器", "Open title model picker"),
    SlashArgSpec::leaf(
        "model auto",
        "标题模型恢复为跟随当前会话模型",
        "Follow active session model for titles",
    ),
    SlashArgSpec::leaf(
        "status",
        "查看自动命名与标题模型配置",
        "Show title config status",
    ),
    SlashArgSpec::leaf(
        "reset",
        "重置标题配置为默认",
        "Reset title config to defaults",
    ),
];

pub(super) const RENAME_ARGS: &[SlashArgSpec] = &[SlashArgSpec::leaf(
    "--auto",
    "按最近 3 轮对话重新生成会话标题",
    "Regenerate title from last 3 turns",
)];

pub(super) const WIDTH_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf("narrow", "较窄", "Narrow"),
    SlashArgSpec::leaf("wide", "稍宽", "Wide"),
    SlashArgSpec::leaf("full", "铺满", "Full width"),
];

pub(super) const OVERVIEW_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf("on", "开启右侧消息速览", "Show message overview"),
    SlashArgSpec::leaf("off", "关闭右侧消息速览", "Hide message overview"),
];

pub(super) const FREEHAND_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "status",
        "查看实验性 FreeHand 上下文自管理状态与遥测",
        "Show FreeHand context status and telemetry",
    ),
    SlashArgSpec::leaf(
        "on",
        "开启 FreeHand（替换核心自动压缩，由模型自管理上下文）",
        "Enable FreeHand (model self-manages context)",
    ),
    SlashArgSpec::leaf(
        "off",
        "关闭 FreeHand（恢复 sai 核心自动压缩）",
        "Disable FreeHand (restore sai core compaction)",
    ),
    SlashArgSpec::leaf("toggle", "切换 FreeHand 开关状态", "Toggle FreeHand mode"),
    SlashArgSpec::leaf(
        "auto-compact on",
        "开启 FreeHand 期间保留阈值自动压缩作为回退",
        "Keep threshold auto-compact fallback alongside FreeHand",
    ),
    SlashArgSpec::leaf(
        "auto-compact off",
        "开启 FreeHand 期间关闭阈值自动压缩（仅保留超限急救）",
        "Disable threshold auto-compact while FreeHand is enabled",
    ),
];
