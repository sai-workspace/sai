//! 【目标管理】【持续模式】仅对明确启用的普通会话生效，不切换模型、不修改权限或推理等级。

use crate::acp::{ConfigChoice, ConfigOption, ThreadGoal, ThreadGoalStatus};
use crate::kernel::agent::{
    BuiltinSession, hooks::ExecutionMode, runtime_context::is_internal_context_message,
};
use crate::kernel::config::ModelRegistry;
use crate::kernel::personal::session_binding;

pub const CONFIG_ID: &str = "persistent";

/// 【目标管理】【读取开关】从当前会话 options 读取状态，未声明能力时默认关闭。
pub fn enabled(options: &[ConfigOption]) -> bool {
    options
        .iter()
        .any(|o| o.id == CONFIG_ID && o.current_value == "on")
}

/// 【目标管理】【配置选择】解析 input，空参数切换 current，非法参数返回用法。
pub fn selection(input: &str, current: bool) -> Result<bool, String> {
    match input.trim() {
        "" | "toggle" => Ok(!current),
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err("用法：/persistent [on|off|status]".into()),
    }
}

impl BuiltinSession {
    /// 【目标管理】【设置持续模式】解析 input，仅普通会话允许启用，失败时不改变原值。
    pub(crate) fn set_persistent(&mut self, input: &str) -> Result<(), String> {
        let enabled = selection(input, self.persistent)?;
        if enabled
            && (self.active_bot_id.is_some()
                || self.bot_guard.is_some()
                || self.tree.header.parent_session.is_some()
                || session_binding::has_active_bot_binding_in_tree(&self.tree))
        {
            return Err("持续模式仅适用于普通会话".into());
        }
        self.persistent = enabled;
        Ok(())
    }
    /// 【目标管理】【会话选项】根据 registry 和当前会话构建完整配置，防止切换模型后开关丢失。
    pub(crate) fn config_options(&self, registry: &ModelRegistry) -> Vec<ConfigOption> {
        let mut opts =
            registry.build_config_options(&self.model, self.thinking, self.mode.as_str());
        opts.push(ConfigOption {
            id: CONFIG_ID.into(),
            name: "Persistent".into(),
            category: CONFIG_ID.into(),
            current_value: if self.persistent { "on" } else { "off" }.into(),
            options: [("off", "关闭"), ("on", "开启")]
                .into_iter()
                .map(|(value, name)| ConfigChoice {
                    value: value.into(),
                    name: name.into(),
                    description: String::new(),
                })
                .collect(),
        });
        opts
    }

    /// 【目标管理】【持续任务】按 text 判断本次空闲真人输入是否新建目标，不覆盖暂停、休眠、阻塞或超预算的目标。
    pub(crate) fn accept_persistent_task(&mut self, text: &str) -> Result<(), String> {
        let text = text.trim();
        if !self.persistent
            || self.mode == ExecutionMode::Plan
            || text.is_empty()
            || text.starts_with('/')
            || is_internal_context_message(text)
            || self.active_bot_id.is_some()
            || self.bot_guard.is_some()
            || self.tree.header.parent_session.is_some()
            || session_binding::has_active_bot_binding_in_tree(&self.tree)
            || self
                .tree
                .current_goal()
                .is_some_and(|g| g.status != ThreadGoalStatus::Complete)
        {
            return Ok(());
        }
        ThreadGoal::validate_objective(text)?;
        let runtime = self.goal_runtime.clone().ok_or("会话不支持持续模式")?;
        let goal = super::mutations::new_goal(text.to_owned(), None);
        runtime.commit_external(self, Some(&goal), true);
        Ok(())
    }
}
