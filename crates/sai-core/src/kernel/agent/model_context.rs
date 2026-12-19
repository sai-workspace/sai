//! 【内置内核】【请求构造】统一普通推理与共享前缀摘要的消息来源，隔离客户端回放。

use super::runtime_context::{RuntimeToolGuides, diff_runtime_context_message_with_options};
use super::{
    BuiltinSession,
    loop_runner::{LoopRuntime, persist_entry_best_effort},
};
use crate::kernel::ai::{LlmContext, LlmMessage, ToolSchema};
use crate::kernel::personal::BotRunProfile;
use crate::kernel::session::SessionEntryKind;
use crate::kernel::session::{
    SessionEntry, SessionTree, freehand::projection::project_branch_entries,
};

impl SessionTree {
    /// 【上下文自管理】【模型请求】无参数，返回带固定来源和状态的有效消息副本。
    pub(crate) fn model_messages(&self) -> Vec<LlmMessage> {
        project_branch_entries(self)
            .into_iter()
            .map(|item| item.into_model_message())
            .collect()
    }
}

impl BuiltinSession {
    /// 【上下文自管理】【记录输入】追加 message 并绑定可选的助手节点 owner，返回待写盘记录。
    pub(crate) fn append_input(
        &mut self,
        message: LlmMessage,
        owner: Option<&str>,
    ) -> SessionEntry {
        self.tree
            .append_model_message(message, self.freehand.enabled, owner)
    }

    /// 【内置内核】【请求前增量】按 runtime、磁盘刷新标记 refresh 追加内部差异，返回冻结的系统提示词。
    pub(super) fn prepare_context(&mut self, runtime: &LoopRuntime, refresh: bool) -> String {
        let frozen = self
            .frozen_system_prompt
            .clone()
            .expect("frozen system prompt initialized");
        let guides = RuntimeToolGuides {
            history_recall_exposed: self.has_exposed_history_recall_tools(),
            goal_tools_exposed: self.has_exposed_goal_tools(),
            freehand_exposed: self.has_exposed_freehand_tool(),
            code_mode_catalog: self.tool_router.code_mode_catalog_snapshot().clone(),
        };
        if let Some(message) = diff_runtime_context_message_with_options(
            &mut self.runtime_context,
            &frozen,
            &self.cwd,
            self.mode,
            runtime.base_prompt().as_deref(),
            runtime.instruction_file().as_deref(),
            refresh,
            &self.skill_policy,
            self.jev_routing_enabled,
            guides,
        ) {
            let entry = self.tree.append(SessionEntryKind::Message { message });
            persist_entry_best_effort(&runtime.store, self.file_path.as_deref(), &entry);
        }
        frozen.text
    }

    /// 【内置内核】【工具前缀】根据 runtime 注册表和当前任务权限返回可发送给模型的工具定义。
    pub(crate) fn request_tools(&self, runtime: &LoopRuntime) -> Vec<ToolSchema> {
        match self.bot_guard.as_ref().map(|g| g.run_profile()) {
            Some(BotRunProfile::MemoryUpkeepToolFree) => Vec::new(),
            Some(BotRunProfile::LookAroundReadOnly) => self
                .tool_router
                .direct_schemas()
                .into_iter()
                .filter(|s| {
                    runtime.tools.get(&s.name).is_some_and(|t| {
                        BotRunProfile::LookAroundReadOnly.allows_tool_risk(t.risk())
                    })
                })
                .collect(),
            _ => self.tool_router.direct_schemas(),
        }
    }

    /// 【内置内核】【推理请求】按 runtime 权限、冻结的 system_prompt 与本轮 has_images 构造模型上下文，保持附件和标签同序。
    pub(super) fn model_context(
        &self,
        runtime: &LoopRuntime,
        system_prompt: String,
        has_images: bool,
    ) -> LlmContext {
        let mut messages = self.tree.model_messages();
        if self.bot_guard.is_some() && has_images {
            super::bot_execution::keep_image_prompt_last(&mut messages);
        }
        LlmContext {
            system_prompt,
            messages,
            tools: self.request_tools(runtime),
        }
    }
}
