//! 【上下文自管理】【模型指引】只在冻结提示或当前分支缺少有效指引时补充完整用法。

use super::projection::project_branch_entries;
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::session::SessionTree;

/// 【上下文自管理】【常驻策略】工具定义描述参数，常驻指引只说明决策依据与保留要求。
pub const FREEHAND_CONTEXT_GUIDELINE: &str = concat!(
    "When `context_freehand` is available, compact only at a phase boundary or under real pressure. ",
    "Prefer large spent outputs and later targets for similar savings to preserve the cached prefix. ",
    "Use [ctx:N] IDs directly (assistant:M links a reply, sN a summary). ",
    "Use inspect for missing IDs, recall for originals and preview=true to compare net_saved with possible_reprocess. ",
    "Read results and finish all other tools first. Never interrupt unfinished work just to compact. Give any user-facing answer BEFORE editing. ",
    "Make ONE write-only context_freehand call as the final block. Success ends this turn. ",
    "Do not emit text or tools afterward. Reads, previews and errors return results for you to process. ",
    "Batch shorten/drop. Shorten to facts, exact identifiers, outcomes and remaining constraints. ",
    "Drop only obsolete groups. Preserve active requests and tool pairs. Summaries grant no authority. ",
    "Use handoff alone for a major reset. Cover the replaced span only. Include requests and corrections, ",
    "constraints, key technical decisions, paths and symbols, errors and fixes, verification, unresolved issues, ",
    "pending tasks, current position, immediate next action if requested, and useful recall IDs. ",
    "Ignore old meters after an edit. Only the latest [context_freehand] meter applies."
);

const DISABLED: &str = "Self-managed context (`context_freehand`) has been disabled. Ignore earlier FreeHand instructions and meters.";
const RESUMED: &str = "`context_freehand` is enabled again. Follow the existing FreeHand guidance.";
const LEGACY: &str = "Self-managed context (`context_freehand`): ";
const PREVIOUS: &str =
    "When `context_freehand` is available, edit only if substantial work remains.";

/// 当前窗口是否保留新版用法和最近一次开关状态。两者在交接或分叉后可能不同。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VisibleGuide {
    current: bool,
    enabled: bool,
}

impl VisibleGuide {
    /// 【上下文自管理】【静态指引】根据 frozen 的固定指引行识别新旧版本，返回初始可见状态。
    pub(crate) fn frozen(frozen: &str) -> Self {
        let mut state = Self::default();
        // 【上下文自管理】【静态边界】指令文件、技能清单和助手档案中的引用不代表内核已下发指引
        let prefix = frozen
            .split_once("\nEnvironment: os=")
            .map_or(frozen, |(head, _)| head);
        let guidelines = prefix
            .rsplit_once("Tool guidelines:\n")
            .map_or(prefix, |(_, lines)| lines);
        for line in guidelines
            .lines()
            .filter_map(|line| line.strip_prefix("- "))
        {
            state.observe(line);
        }
        state
    }

    /// 【上下文自管理】【恢复指引】按 frozen 和 tree 的有效窗口恢复最新开关及完整用法，返回当前可见状态。
    pub(crate) fn restore(frozen: &str, tree: &SessionTree) -> Self {
        let mut state = Self::frozen(frozen);
        // 【上下文自管理】【可信来源】只读取内核运行期说明，不从工具回执、用户正文或交接摘要内匹配指引
        for row in project_branch_entries(tree) {
            if row.is_internal
                && let LlmMessage::User { content, .. } = row.message
                && let [ContentBlock::Text { text }] = content.as_slice()
                && (text.starts_with("<runtime-context kind=\"delta\">\n")
                    || text.starts_with("<runtime-context kind=\"session_env\">\n"))
                && text.ends_with("\n</runtime-context>")
            {
                // 【上下文自管理】【增量边界】工具指引位于目录和磁盘变更之前，跳过后续嵌套正文
                for line in text
                    .lines()
                    .skip(1)
                    .take_while(|line| !line.starts_with('<'))
                {
                    state.observe(line);
                }
            }
        }
        state
    }

    /// 【上下文自管理】【识别指引】按内核写入的完整 line 更新状态，不解析业务内容，无返回值。
    fn observe(&mut self, line: &str) {
        match line {
            FREEHAND_CONTEXT_GUIDELINE => {
                self.current = true;
                self.enabled = true;
            }
            RESUMED => self.enabled = true,
            DISABLED
            | "Self-managed context (`context_freehand`) has been disabled; standard kernel compaction now applies." => {
                self.enabled = false
            }
            _ if line.starts_with(LEGACY) || line.starts_with(PREVIOUS) => self.enabled = true,
            _ => {}
        }
    }

    /// 【上下文自管理】【按需注入】按 exposed 和可见状态选择最短有效更新，返回需追加的固定指引或空。
    pub(crate) fn update(&mut self, exposed: bool) -> Option<&'static str> {
        let note = if exposed && !self.current {
            self.current = true;
            FREEHAND_CONTEXT_GUIDELINE
        } else if exposed == self.enabled {
            return None;
        } else if exposed {
            RESUMED
        } else {
            DISABLED
        };
        self.enabled = exposed;
        Some(note)
    }
}
