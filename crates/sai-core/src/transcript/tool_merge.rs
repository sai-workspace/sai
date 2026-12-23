//! 【ACP 适配】【工具条目增量合并】负责将 `tool_call` / `tool_call_update` / 流式输出增量合并到会话时间线，
//! 防止占位名覆盖真实工具名，并在补齐 `rawInput` 或 `diffs` 后自动重归一化语义标题。

use serde_json::Value;

use crate::acp::tool_norm::{is_placeholder_name, refine_merged_tool};
use crate::acp::{ToolDiff, ToolImage};

use super::question::is_question_tool;
use super::{Entry, EntryKind, ToolSnapshot, Transcript};

impl Transcript {
    /// 插入或增量合并一条工具调用记录（兼容 Codex / Claude 分步补全元信息的更新序列）。
    ///
    /// 参数:
    /// - `call_id`: ACP 工具调用唯一标识
    /// - `name`: 可选工具名
    /// - `title`: 可选工具标题
    /// - `kind`: 可选工具类别
    /// - `status`: 可选状态
    /// - `raw_input`: 可选入参 JSON
    /// - `output`: 可选完整输出文本
    /// - `diffs`: 可选文件差异列表
    ///
    /// 返回:
    /// - 对应时间线条目 ID
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_tool(
        &mut self,
        call_id: String,
        name: Option<String>,
        title: Option<String>,
        kind: Option<String>,
        status: Option<String>,
        raw_input: Option<Value>,
        output: Option<String>,
        diffs: Vec<ToolDiff>,
    ) -> u64 {
        self.finish_open_thoughts();
        self.preparing_tools.remove(&call_id);
        // 1. 优先命中已有同 call_id 的工具条目，安全合并非占位字段并重归一化标题
        if let Some(e) = self.entries.iter_mut().rev().find(
            |entry| matches!(&entry.kind, EntryKind::Tool { call_id: cid, .. } if *cid == call_id),
        ) {
            let matched_id = e.id;
            let mut touch_changes = false;
            if let EntryKind::Tool {
                name: n,
                title: t,
                kind: k,
                status: s,
                raw_input: ri,
                output: out,
                diffs: existing_diffs,
                expanded,
                ..
            } = &mut e.kind
            {
                let was_question = is_question_tool(n, k);
                if let Some(v) = name
                    && (!is_placeholder_name(&v) || is_placeholder_name(n))
                {
                    *n = v;
                }
                if let Some(v) = title
                    && !v.trim().is_empty()
                {
                    *t = v;
                }
                if let Some(v) = kind
                    && (v != "other" || *k == "other")
                {
                    *k = v;
                }
                if let Some(v) = status {
                    if *s != v && !existing_diffs.is_empty() {
                        touch_changes = true;
                    }
                    *s = v;
                }
                if let Some(v) = raw_input {
                    *ri = Some(v);
                }
                if let Some(v) = output {
                    *out = v;
                }
                if !diffs.is_empty() {
                    *existing_diffs = diffs;
                    touch_changes = true;
                }
                let refined = refine_merged_tool(n, k, t, ri.as_ref(), existing_diffs);
                *n = refined.name;
                *k = refined.kind;
                *t = refined.title;
                if !was_question && is_question_tool(n, k) {
                    *expanded = true;
                }
                let terminal_question = is_question_tool(n, k)
                    && matches!(
                        s.trim().to_ascii_lowercase().as_str(),
                        "completed" | "failed" | "error" | "cancelled" | "canceled"
                    );
                if terminal_question
                    && self
                        .question_records
                        .get(&matched_id)
                        .is_some_and(|r| r.pending)
                {
                    self.question_records.remove(&matched_id);
                }
            }
            if touch_changes {
                self.refresh_file_changes();
            }
            return matched_id;
        }

        // 2. 首次出现时归一化并新建工具条目（向用户提问类工具默认展开，便于直接查看问题与回答细则）
        let id = self.alloc_id();
        let raw_name = name.unwrap_or_else(|| "tool".into());
        let raw_kind = kind.unwrap_or_else(|| "other".into());
        let raw_title = title.unwrap_or_else(|| raw_name.clone());
        let refined =
            refine_merged_tool(&raw_name, &raw_kind, &raw_title, raw_input.as_ref(), &diffs);
        let default_expanded = is_question_tool(&refined.name, &refined.kind);
        let has_diffs = !diffs.is_empty();
        self.entries.push(Entry {
            id,
            text: String::new(),
            kind: EntryKind::Tool {
                call_id,
                name: refined.name,
                title: refined.title,
                kind: refined.kind,
                status: status.unwrap_or_else(|| "in_progress".into()),
                raw_input,
                output: output.unwrap_or_default(),
                diffs,
                images: Vec::new(),
                expanded: default_expanded,
                image_collapsed: false,
            },
        });
        if has_diffs {
            self.refresh_file_changes();
        }
        id
    }

    /// 【会话】【工具参数测速】记录工具参数流式增量，不创建工具时间线条目，但会进入准备态。
    pub fn append_tool_argument_delta(&mut self, call_id: &str, chunk: &str) {
        if !call_id.trim().is_empty() && !self.preparing_tools.contains_key(call_id.trim()) {
            self.mark_tool_call_preparing(call_id, "");
        }
        if !chunk.is_empty() {
            self.note_tool_argument_chunk(chunk);
        }
    }

    /// 根据 ACP `call_id` 读取已合并的工具条目快照。
    ///
    /// 参数:
    /// - `call_id`: ACP 工具调用唯一标识
    ///
    /// 返回:
    /// - 找到匹配工具条目时返回 `Some(ToolSnapshot)`
    pub fn tool_snapshot(&self, call_id: &str) -> Option<ToolSnapshot<'_>> {
        for e in self.entries.iter().rev() {
            if let EntryKind::Tool {
                call_id: cid,
                name,
                title,
                status,
                raw_input,
                output,
                ..
            } = &e.kind
                && cid == call_id
            {
                return Some(ToolSnapshot {
                    entry_id: e.id,
                    name,
                    title,
                    status,
                    raw_input: raw_input.as_ref(),
                    output,
                });
            }
        }
        None
    }

    /// 切换指定工具条目的默认小图展开/收起状态（不影响整条工具详情展开）。
    ///
    /// 参数:
    /// - `entry_id`: 工具条目 ID
    ///
    /// 返回:
    /// - 找到对应工具条目时返回 `true`
    pub fn toggle_tool_images_collapsed(&mut self, entry_id: u64) -> bool {
        for e in &mut self.entries {
            if e.id == entry_id {
                if let EntryKind::Tool {
                    image_collapsed, ..
                } = &mut e.kind
                {
                    *image_collapsed = !*image_collapsed;
                    return true;
                }
                break;
            }
        }
        false
    }

    /// 读取指定工具条目中第 `image_index` 张显式图片附件（供无本地路径图片落盘后用 `xdg-open` 打开）。
    pub fn tool_image_item(&self, entry_id: u64, image_index: usize) -> Option<&ToolImage> {
        self.entries.iter().find_map(|e| {
            if e.id == entry_id
                && let EntryKind::Tool { images, .. } = &e.kind
            {
                images.get(image_index)
            } else {
                None
            }
        })
    }

    /// 向指定 `call_id` 工具条目追加流式终端或 MCP 输出增量片段。
    ///
    /// 参数:
    /// - `call_id`: ACP 工具调用 ID
    /// - `chunk`: 新增输出片段
    ///
    /// 返回:
    /// - 命中并追加成功时返回 `true`
    pub fn append_tool_output_delta(&mut self, call_id: &str, chunk: &str) -> bool {
        if call_id.is_empty() || chunk.is_empty() {
            return false;
        }
        for e in self.entries.iter_mut().rev() {
            if let EntryKind::Tool {
                call_id: cid,
                output,
                ..
            } = &mut e.kind
                && cid == call_id
            {
                output.push_str(chunk);
                return true;
            }
        }
        false
    }
}
