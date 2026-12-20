//! 【内置内核】【请求构造】统一普通推理与共享前缀摘要的消息来源，隔离客户端回放。

use super::runtime_context::{RuntimeToolGuides, diff_runtime_context_message_with_options};
use super::{
    BuiltinSession,
    loop_runner::{LoopRuntime, persist_entry_best_effort},
};
use crate::kernel::ai::{LlmContext, LlmMessage, ToolSchema};
use crate::kernel::personal::BotRunProfile;
use crate::kernel::session::SessionEntry;
use crate::kernel::session::freehand::guidance::VisibleGuide;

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

    /// 【内置内核】【请求前增量】按 runtime、磁盘刷新标记 refresh 和本轮图文标记 has_images 追加内部差异，返回冻结的系统提示词。
    pub(crate) fn prepare_context(
        &mut self,
        runtime: &LoopRuntime,
        refresh: bool,
        has_images: bool,
    ) -> String {
        let frozen = self
            .frozen_system_prompt
            .clone()
            .expect("frozen system prompt initialized");
        // 【上下文自管理】【恢复指引】仅在恢复、切换分支或出现新检查点后检查有效历史，普通追加复用基线
        if !self.runtime_context.initialized || self.runtime_context.freehand_guide.is_none() {
            self.runtime_context.freehand_guide =
                Some(VisibleGuide::restore(&frozen.text, &self.tree));
        }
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
            let entry = self
                .tree
                .append_context_hint(message, self.bot_guard.is_some() && has_images);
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

    /// 【内置内核】【推理请求】按 runtime 权限和冻结的 system_prompt 返回统一的模型请求。
    pub(super) fn model_context(&self, runtime: &LoopRuntime, system_prompt: String) -> LlmContext {
        LlmContext {
            system_prompt,
            messages: self.tree.model_messages(),
            tools: self.request_tools(runtime),
        }
    }
}
