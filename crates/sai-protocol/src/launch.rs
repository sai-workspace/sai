//! 【共享服务】【启动参数】只传输可复制的配置，不传客户端的执行句柄、授权对象或历史树。
use anyhow::{Result, ensure};
use sai_core::{
    BuiltinLaunchConfig, WincAiBridge,
    kernel::{
        agent::hooks::ExecutionMode,
        ai::ThinkingLevel,
        jev::JevConfig,
        session::{memory_distill_config::MemoryDistillConfig, title_config::SessionTitleConfig},
        tools::{exposure::ToolPolicyConfig, skill_policy::SkillPolicyConfig, web::WebConfig},
    },
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub thinking: Option<ThinkingLevel>,
    pub resume_override: Option<String>,
    pub compaction_reports: bool,
    pub input_predictions: bool,
    pub default_mode: Option<ExecutionMode>,
    pub instruction_file: Option<PathBuf>,
    pub fallback_instruction_file: Option<PathBuf>,
    pub models_path: Option<PathBuf>,
    pub sessions_dir: Option<PathBuf>,
    pub memories_dir: Option<PathBuf>,
    pub jev: Option<JevConfig>,
    pub tool_policy: Option<ToolPolicyConfig>,
    pub skill_policy: Option<SkillPolicyConfig>,
    pub session_title: Option<SessionTitleConfig>,
    pub memory_distill: Option<MemoryDistillConfig>,
    pub web: Option<WebConfig>,
    pub winc_bridge: Option<WincAiBridge>,
    pub default_bot_id: Option<String>,
    pub personal_root: Option<PathBuf>,
}

impl std::fmt::Debug for Launch {
    /// 【共享服务】【配置脱敏】向格式化器写入固定描述，返回写入结果，避免暴露供应商凭据。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Launch { .. }")
    }
}

impl TryFrom<&BuiltinLaunchConfig> for Launch {
    type Error = anyhow::Error;
    /// 【共享服务】【导出配置】传入宿主启动配置，拒绝将受限子任务降级为普通会话，返回可传输参数。
    fn try_from(c: &BuiltinLaunchConfig) -> Result<Self> {
        ensure!(
            !c.ephemeral
                && c.worker_guard.is_none()
                && c.worker_depth == 0
                && c.parent_session_id.is_none()
                && c.worker_allowed_kinds.is_empty(),
            "临时或受限子任务不能作为普通会话启动"
        );
        ensure!(
            c.web_runtime.is_none() && c.im_runtime.is_none(),
            "自定义运行时需要使用进程内模式"
        );
        Ok(Self {
            provider: c.provider.clone(),
            model: c.model.clone(),
            thinking: c.thinking,
            resume_override: c.resume_override.clone(),
            compaction_reports: c.compaction_reports,
            input_predictions: c.input_predictions,
            default_mode: c.default_mode,
            instruction_file: c.instruction_file.clone(),
            fallback_instruction_file: c.fallback_instruction_file.clone(),
            models_path: c.models_path.clone(),
            sessions_dir: c.sessions_dir.clone(),
            memories_dir: c.memories_dir.clone(),
            jev: c.jev.clone(),
            tool_policy: c.tool_policy.clone(),
            skill_policy: c.skill_policy.clone(),
            session_title: c.session_title.clone(),
            memory_distill: c.memory_distill.clone(),
            web: c.web.clone(),
            winc_bridge: c.winc_bridge.clone(),
            default_bot_id: c.default_bot_id.clone(),
            personal_root: c.personal_root.clone(),
        })
    }
}
impl From<Launch> for BuiltinLaunchConfig {
    /// 【共享服务】【恢复配置】按客户端选择创建内核配置，运行时和 Worker 权限仅由后端建立。
    fn from(c: Launch) -> Self {
        Self {
            provider: c.provider,
            model: c.model,
            thinking: c.thinking,
            resume_override: c.resume_override,
            compaction_reports: c.compaction_reports,
            input_predictions: c.input_predictions,
            default_mode: c.default_mode,
            instruction_file: c.instruction_file,
            fallback_instruction_file: c.fallback_instruction_file,
            models_path: c.models_path,
            sessions_dir: c.sessions_dir,
            memories_dir: c.memories_dir,
            jev: c.jev,
            tool_policy: c.tool_policy,
            skill_policy: c.skill_policy,
            session_title: c.session_title,
            memory_distill: c.memory_distill,
            web: c.web,
            winc_bridge: c.winc_bridge,
            default_bot_id: c.default_bot_id,
            personal_root: c.personal_root,
            ..Default::default()
        }
    }
}
