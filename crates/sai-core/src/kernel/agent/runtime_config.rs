//! 【内置内核】【共享运行时配置与热重载引擎】统一托管 `ModelRegistry`、`instruction_file`、
//! `JevConfig` 与 `ToolPolicyConfig` 的并发读写，在模型修改配置文件后严格校验磁盘 JSON
//! 并原子切换内核运行态，杜绝损坏配置覆盖在线状态。

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::config::ModelRegistry;
use crate::kernel::config_store::load_config_checked;
use crate::kernel::jev::JevConfig;
use crate::kernel::session::freehand::ContextFreehandConfig;
use crate::kernel::session::memory_distill_config::MemoryDistillConfig;
use crate::kernel::session::title_config::SessionTitleConfig;
use crate::kernel::tools::exposure::ToolPolicyConfig;
use crate::kernel::tools::skill_policy::SkillPolicyConfig;
use crate::kernel::tools::web::WebConfig;
use crate::prefs::UserPrefs;
use crate::prefs::WorkerRolePreset;

/// 共享在 `LoopRuntime` 与 `adapter` 之间的最新运行时配置状态。
#[derive(Debug, Clone)]
pub struct RuntimeConfigState {
    pub registry: ModelRegistry,
    pub instruction_file: Option<PathBuf>,
    pub base_prompt: Option<String>,
    pub jev_config: JevConfig,
    pub tool_policy: ToolPolicyConfig,
    pub skill_policy: SkillPolicyConfig,
    pub session_title: SessionTitleConfig,
    pub memory_distill: MemoryDistillConfig,
    pub web_config: WebConfig,
    pub freehand: ContextFreehandConfig,
}

/// 单次配置校验/热重载执行后的结构化结果摘要。
#[derive(Debug, Clone)]
pub struct ReloadConfigReport {
    pub models_path: Option<PathBuf>,
    pub models_file_exists: bool,
    pub prefs_path: Option<PathBuf>,
    pub prefs_file_exists: bool,
    pub worker_roles_path: Option<PathBuf>,
    pub worker_roles_file_exists: bool,
    pub model_count: usize,
    pub default_model: String,
    pub instruction_file: Option<String>,
    pub jev_routing_enabled: bool,
    pub jev_audit_enabled: bool,
    pub tool_mode: String,
    pub skill_policy: SkillPolicyConfig,
}

impl RuntimeConfigState {
    /// 【内置内核】【从启动参数与磁盘构建初始配置状态】合并 CLI 覆盖与共享配置。
    ///
    /// 参数:
    /// - `launch`: 内核启动覆盖配置
    ///
    /// 返回:
    /// - 初始化完成的 `RuntimeConfigState`
    pub fn load_initial(launch: &BuiltinLaunchConfig) -> Self {
        let registry = ModelRegistry::load(launch);
        let instruction_file = resolve_effective_instruction_file(launch, &registry, None, false);
        let base_prompt = registry.base_prompt().map(ToOwned::to_owned);
        let jev_config = launch
            .jev
            .clone()
            .unwrap_or_else(|| registry.jev_config().clone());
        let tool_policy = launch
            .tool_policy
            .clone()
            .unwrap_or_else(|| registry.tool_policy().clone());
        let skill_policy = launch
            .skill_policy
            .clone()
            .unwrap_or_else(|| registry.skill_policy().clone());
        let session_title = launch
            .session_title
            .clone()
            .map(|c| c.normalized())
            .unwrap_or_else(|| registry.session_title().clone());
        let memory_distill = launch
            .memory_distill
            .clone()
            .map(|c| c.normalized())
            .unwrap_or_else(|| registry.memory_distill().clone());
        let web_config = launch
            .web
            .clone()
            .unwrap_or_else(|| registry.web_config().clone());
        let freehand = launch
            .freehand
            .map(ContextFreehandConfig::normalized)
            .unwrap_or_else(|| registry.freehand_config());
        Self {
            registry,
            instruction_file,
            base_prompt,
            jev_config,
            tool_policy,
            skill_policy,
            session_title,
            memory_distill,
            web_config,
            freehand,
        }
    }
}

/// 线程安全的共享配置控制器（持只读 `BuiltinLaunchConfig` 与可原子热切换的 `RuntimeConfigState`）。
#[derive(Clone)]
pub struct SharedRuntimeConfig {
    launch: Arc<BuiltinLaunchConfig>,
    state: Arc<RwLock<RuntimeConfigState>>,
}

impl SharedRuntimeConfig {
    /// 构建共享配置控制器。
    ///
    /// 参数:
    /// - `launch`: 启动覆盖参数
    ///
    /// 返回:
    /// - 初始化后的 `SharedRuntimeConfig`
    pub fn new(launch: BuiltinLaunchConfig) -> Self {
        let initial = RuntimeConfigState::load_initial(&launch);
        Self {
            launch: Arc::new(launch),
            state: Arc::new(RwLock::new(initial)),
        }
    }

    /// 返回启动覆盖参数只读引用。
    pub fn launch(&self) -> &BuiltinLaunchConfig {
        &self.launch
    }

    /// 以只读闭包访问当前 `ModelRegistry`。
    pub fn with_registry<R>(&self, f: impl FnOnce(&ModelRegistry) -> R) -> R {
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&guard.registry)
    }

    /// 以可变闭包原地更新当前 `ModelRegistry`（如运行中调整上下文甜点上限）。
    pub fn with_registry_mut<R>(&self, f: impl FnOnce(&mut ModelRegistry) -> R) -> R {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard.registry)
    }

    /// 获取当前生效的单指令文件路径。
    pub fn instruction_file(&self) -> Option<PathBuf> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .instruction_file
            .clone()
    }

    /// 获取当前生效的自定义开头内置系统提示词（未自定义时返回 `None`）。
    pub fn base_prompt(&self) -> Option<String> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .base_prompt
            .clone()
    }

    /// 获取当前生效的 `JevConfig` 快照。
    pub fn jev_config(&self) -> JevConfig {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .jev_config
            .clone()
    }

    /// 获取当前生效的 `ToolPolicyConfig` 快照。
    pub fn tool_policy(&self) -> ToolPolicyConfig {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tool_policy
            .clone()
    }

    /// 获取当前生效的 `SkillPolicyConfig` 快照。
    pub fn skill_policy(&self) -> SkillPolicyConfig {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .skill_policy
            .clone()
    }

    /// 获取当前生效的 `SessionTitleConfig` 快照。
    pub fn session_title(&self) -> SessionTitleConfig {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .session_title
            .clone()
    }

    /// 获取当前生效的 `MemoryDistillConfig` 快照。
    pub fn memory_distill(&self) -> MemoryDistillConfig {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .memory_distill
            .clone()
    }

    /// 运行期原地更新内存中的 `MemoryDistillConfig`（供 `/memory distill` 实时生效）。
    ///
    /// 参数:
    /// - `cfg`: 最新规范化后的记忆提炼配置
    pub fn set_memory_distill(&self, cfg: MemoryDistillConfig) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.memory_distill = cfg.normalized();
    }

    /// 获取当前生效的多供应商网络搜索与抓取配置 `WebConfig` 快照。
    pub fn web_config(&self) -> WebConfig {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .web_config
            .clone()
    }

    /// 获取当前生效的实验性 FreeHand 上下文自管理配置快照。
    pub fn freehand_config(&self) -> ContextFreehandConfig {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .freehand
    }

    /// 运行期原地更新内存中的 `ContextFreehandConfig`（供 `/freehand` 实时切换生效）。
    ///
    /// 参数:
    /// - `cfg`: 最新规范化后的 FreeHand 配置
    pub fn set_freehand_config(&self, cfg: ContextFreehandConfig) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.freehand = cfg.normalized();
    }

    /// 运行期原地更新内存中的 `SessionTitleConfig`（供 `SetConfigOption` 实时生效）。
    ///
    /// 参数:
    /// - `cfg`: 最新规范化后的标题配置
    pub fn set_session_title(&self, cfg: SessionTitleConfig) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.session_title = cfg.normalized();
    }

    /// 【内置内核】【校验并热重载磁盘配置】先严格校验共享配置、`prefs.json` 与
    /// `worker-roles.json` 语法，全部通过后按需原子替换运行期状态。
    ///
    /// 参数:
    /// - `validate_only`: 为 `true` 时仅校验磁盘文件，不修改内存运行态
    ///
    /// 返回:
    /// - 成功返回 `(ReloadConfigReport, RuntimeConfigState)`；任意文件损坏返回精确错误说明
    pub fn reload_from_disk(
        &self,
        validate_only: bool,
    ) -> Result<(ReloadConfigReport, RuntimeConfigState), String> {
        // 1. 【共享配置】【热重载】即使没有模型文件，也要校验独立的行为和后端配置
        let models_path = self.launch.models_path.clone().or_else(|| {
            (!self.launch.ephemeral)
                .then(crate::paths::kernel_models_path)
                .flatten()
        });
        let models_file_exists = models_path.as_ref().is_some_and(|p| p.is_file());
        let checked = models_path
            .as_deref()
            .map(load_config_checked)
            .transpose()
            .map_err(|e| format!("{e:#}"))?
            .flatten();

        // 2. 非临时模式下同步严格校验 prefs.json 与 worker-roles.json
        let (prefs_path, prefs_file_exists, prefs_instruction) = if !self.launch.ephemeral {
            let p_path = crate::paths::prefs_path();
            let exists = p_path.as_ref().is_some_and(|p| p.is_file());
            let mut parsed_instr = None;
            if let Some(path) = &p_path
                && exists
            {
                let raw = std::fs::read_to_string(path)
                    .map_err(|e| format!("读取配置文件 {} 失败: {e}", path.display()))?;
                let prefs = serde_json::from_str::<UserPrefs>(&raw)
                    .map_err(|e| format!("解析配置文件 {} 失败: {e}", path.display()))?;
                parsed_instr = prefs
                    .instruction_file
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
            }
            (p_path, exists, parsed_instr)
        } else {
            (None, false, None)
        };

        let (worker_roles_path, worker_roles_file_exists) = if !self.launch.ephemeral {
            let r_path = crate::paths::worker_roles_path();
            let exists = r_path.as_ref().is_some_and(|p| p.is_file());
            if let Some(path) = &r_path
                && exists
            {
                let raw = std::fs::read_to_string(path)
                    .map_err(|e| format!("读取配置文件 {} 失败: {e}", path.display()))?;
                let _ = serde_json::from_str::<Vec<WorkerRolePreset>>(&raw)
                    .map_err(|e| format!("解析配置文件 {} 失败: {e}", path.display()))?;
            }
            (r_path, exists)
        } else {
            (None, false)
        };

        // 3. 构造新的 ModelRegistry 与派生策略快照
        let prev_default = self.with_registry(|reg| reg.default_model());
        let mut new_registry = if models_path.is_some() {
            ModelRegistry::from_config(&self.launch, checked)
        } else {
            // 【共享配置】【临时会话】未显式指定路径时沿用启动时的默认配置读取方式
            ModelRegistry::load(&self.launch)
        };
        // 临时模式且未指定磁盘路径时保留运行期切换过的默认模型，避免热重载回退为初始默认值
        if self.launch.ephemeral
            && self.launch.models_path.is_none()
            && self.launch.provider.is_none()
            && self.launch.model.is_none()
            && new_registry.find(&prev_default.full_key()).is_some()
        {
            new_registry.set_default_model(&prev_default);
        }
        let new_instruction_file = resolve_effective_instruction_file(
            &self.launch,
            &new_registry,
            prefs_instruction.as_ref(),
            !self.launch.ephemeral,
        );
        let new_base_prompt = new_registry.base_prompt().map(ToOwned::to_owned);
        let new_jev = self
            .launch
            .jev
            .clone()
            .unwrap_or_else(|| new_registry.jev_config().clone());
        let new_tool_policy = self
            .launch
            .tool_policy
            .clone()
            .unwrap_or_else(|| new_registry.tool_policy().clone());
        let new_skill_policy = self
            .launch
            .skill_policy
            .clone()
            .unwrap_or_else(|| new_registry.skill_policy().clone());
        let new_session_title = self
            .launch
            .session_title
            .clone()
            .map(|c| c.normalized())
            .unwrap_or_else(|| new_registry.session_title().clone());
        let new_memory_distill = self
            .launch
            .memory_distill
            .clone()
            .map(|c| c.normalized())
            .unwrap_or_else(|| new_registry.memory_distill().clone());
        let new_web_config = self
            .launch
            .web
            .clone()
            .unwrap_or_else(|| new_registry.web_config().clone());
        new_web_config.validate()?;
        let new_freehand = self
            .launch
            .freehand
            .map(ContextFreehandConfig::normalized)
            .unwrap_or_else(|| new_registry.freehand_config());

        let report = ReloadConfigReport {
            models_path,
            models_file_exists,
            prefs_path,
            prefs_file_exists,
            worker_roles_path,
            worker_roles_file_exists,
            model_count: new_registry.model_count(),
            default_model: new_registry.default_model().full_key(),
            instruction_file: new_instruction_file
                .as_ref()
                .map(|p| p.display().to_string()),
            jev_routing_enabled: new_jev.routing.enabled,
            jev_audit_enabled: new_jev.audit.enabled,
            tool_mode: new_tool_policy.mode.as_str().to_string(),
            skill_policy: new_skill_policy.clone(),
        };

        let next_state = RuntimeConfigState {
            registry: new_registry,
            instruction_file: new_instruction_file,
            base_prompt: new_base_prompt,
            jev_config: new_jev,
            tool_policy: new_tool_policy,
            skill_policy: new_skill_policy,
            session_title: new_session_title,
            memory_distill: new_memory_distill,
            web_config: new_web_config,
            freehand: new_freehand,
        };

        // 4. 非只校验模式下原子写入共享运行状态
        if !validate_only {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = next_state.clone();
        }

        Ok((report, next_state))
    }
}

/// 按优先级解析最终生效的单个指令文件路径（CLI `--instruction-file` > `agent.json` > `prefs.json`）。
fn resolve_effective_instruction_file(
    launch: &BuiltinLaunchConfig,
    registry: &ModelRegistry,
    reloaded_prefs_instruction: Option<&PathBuf>,
    prefs_reloaded: bool,
) -> Option<PathBuf> {
    launch
        .instruction_file
        .clone()
        .or_else(|| registry.instruction_file().map(PathBuf::from))
        .or_else(|| reloaded_prefs_instruction.cloned())
        .or_else(|| {
            (!prefs_reloaded)
                .then(|| launch.fallback_instruction_file.clone())
                .flatten()
        })
}
