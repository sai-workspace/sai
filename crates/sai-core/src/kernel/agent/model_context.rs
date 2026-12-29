//! 【内置内核】【请求构造】统一普通推理与共享前缀摘要的消息来源，隔离客户端回放。

use super::runtime_context::{RuntimeToolGuides, diff_runtime_context_message_with_options};
use super::{
    BuiltinSession,
    loop_runner::{LoopRuntime, persist_entry_best_effort},
};
use crate::kernel::ai::{LlmContext, LlmMessage, ToolSchema};
use crate::kernel::personal::BotRunProfile;
use crate::kernel::session::{SessionEntry, SessionEntryKind};

impl BuiltinSession {
    /// 【Shell】【同步解释器】在请求前按 runtime 最新快照更新命令工具，不影响已发出的调用。
    pub(crate) fn sync_agent_shell(&mut self, runtime: &LoopRuntime) {
        let current = runtime.config.agent_shell();
        if current != self.agent_shell {
            self.agent_shell = current;
            self.rebuild_tool_router(&runtime.tools);
        }
    }

    /// 【Shell】【运行时提示】返回当前路由对应的语法说明和动态工具清单。
    pub(crate) fn tool_guides(&self) -> RuntimeToolGuides {
        RuntimeToolGuides {
            shell_guidance: self.agent_shell.guidance(),
            history_recall_exposed: self.has_exposed_history_recall_tools(),
            goal_tools_exposed: self.has_exposed_goal_tools(),
            code_mode_catalog: self.tool_router.code_mode_catalog_snapshot().clone(),
        }
    }

    /// 【内置内核】【记录输入】追加 message 并返回待写盘记录。
    pub(crate) fn append_input(
        &mut self,
        message: LlmMessage,
        _owner: Option<&str>,
    ) -> SessionEntry {
        self.tree.append(SessionEntryKind::Message { message })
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
        let guides = self.tool_guides();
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
