//! 【命令行】【启动校验】在启动 Worker 服务、后端和备用屏前解析并核实显式参数。

use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};

use crate::acp::{ResolvedAcpSpec, resolve_acp_spec_with_config};
use crate::app::UserPrefs;
use crate::app::backend_prefs::{BackendPrefs, backend_key};
use crate::cli_args::Cli;
use crate::cli_resume;
use crate::kernel::agent::{hooks::ExecutionMode, prompt::load_configured_instruction_file};
use crate::kernel::{BuiltinLaunchConfig, config::ModelRegistry, config_store};
use crate::theme;

pub struct Startup {
    pub cwd: String,
    pub resolved: ResolvedAcpSpec,
    pub backend_id: String,
    pub selected: BackendPrefs,
    pub builtin_launch: BuiltinLaunchConfig,
}

/// 【命令行】【准备启动】解析 cli 与 prefs，返回已校验的主后端、工作区、偏好和启动配置。
pub async fn prepare(cli: &mut Cli, prefs: &UserPrefs) -> Result<Startup> {
    // 1. 【命令行】【确定后端】内置模型参数优先于默认后端，明确选择外部 ACP 时禁止忽略冲突项
    let config = config_store::load_acp_config(None);
    let model = cli.target.model.is_some() || cli.target.provider.is_some();
    let builtin_only = model
        || cli.thinking.is_some()
        || cli.instruction_file.is_some()
        || cli.bot.is_some()
        || cli.continue_last;
    let requested = cli
        .acp
        .as_deref()
        .or_else(|| (cli.builtin || builtin_only).then_some("builtin"));
    let default = config.effective_default_backend();
    let mut resolved = resolve_acp_spec_with_config(requested, default, &config);
    let mut backend_id = backend_key(requested.unwrap_or(default), &resolved);
    ensure!(
        resolved.is_builtin || !builtin_only,
        "--acp 外部后端不能与内置的 --model、--provider、--thinking、--continue、--bot 或 --instruction-file 同用"
    );

    // 2. 【命令行】【定位历史】自动路由只在本地确认未命中时沿用默认外部后端
    let mut cwd = cli_resume::directory(cli.cwd.as_deref().unwrap_or(Path::new(".")))?;
    let mut launch = BuiltinLaunchConfig {
        input_predictions: true,
        fallback_instruction_file: prefs
            .instruction_file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
        default_bot_id: cli.bot.clone(),
        ..Default::default()
    };
    let try_builtin = !cli.demo && (resolved.is_builtin || requested.is_none());
    let loaded = try_builtin && cli_resume::loaded(cli, &launch, &mut cwd).await?;
    let history = if try_builtin && !loaded {
        cli_resume::resolve(cli, &launch, &mut cwd, resolved.is_builtin)?
    } else {
        None
    };
    if (loaded || history.is_some()) && !resolved.is_builtin {
        resolved = resolve_acp_spec_with_config(Some("builtin"), default, &config);
        backend_id = "builtin".into();
    }

    // 3. 【命令行】【应用后端偏好】使用最终后端选择，显式参数只覆盖当前进程
    let mut selected = BackendPrefs::load(&backend_id, prefs);
    let mode = if cli.yolo {
        Some(ExecutionMode::Yolo)
    } else if cli.plan {
        Some(ExecutionMode::Plan)
    } else {
        cli.mode
    };
    if let Some(mode) = mode {
        selected.execution_mode = Some(mode.as_str().into());
    }
    let builtin_mode = if resolved.is_builtin {
        selected.execution_mode.clone()
    } else {
        BackendPrefs::load("builtin", prefs).execution_mode
    };
    launch.default_mode = builtin_mode.as_deref().and_then(ExecutionMode::parse);

    // 4. 【命令行】【校验模型与指令】按历史模型检查单独指定的等级，在会话目录解析相对指令路径
    if resolved.is_builtin && !cli.demo {
        if model || cli.thinking.is_some() {
            let registry = ModelRegistry::load_checked(&launch)?;
            let prior = history
                .as_ref()
                .map(|tree| registry.history_model(&tree.model_selection()));
            let (spec, level) = registry.select_model(
                cli.target.provider.as_deref(),
                cli.target.model.as_deref(),
                cli.thinking,
                prior.as_ref(),
            )?;
            if model {
                launch.model = Some(spec.full_key());
            }
            if let Some(level) = level {
                selected.thought_level = Some(level.as_str().into());
                launch.thinking = Some(level);
            }
            launch.resume_override.clone_from(&cli.resume);
        }
        if let Some(file) = &cli.instruction_file {
            let Some((path, _)) = load_configured_instruction_file(file, Path::new(&cwd)) else {
                anyhow::bail!(
                    "--instruction-file {} 不存在、为空或无法作为 UTF-8 文本读取（工作目录 {cwd}）",
                    file.display()
                );
            };
            launch.instruction_file = Some(path);
        }
    }

    // 5. 【命令行】【主题选择】对失效的旧偏好保留默认主题，仅显式参数出错时中止启动
    launch.resume_seed = history.map(|snapshot| snapshot.into_seed());
    let theme_id = cli.theme.as_deref().unwrap_or(&prefs.theme);
    let found = theme::init_by_id(theme_id, !cli.transparent && prefs.paint_bg);
    ensure!(
        cli.theme.is_none() || found,
        "未知主题 `{theme_id}`，请用 /theme 查看可用主题"
    );
    Ok(Startup {
        cwd,
        resolved,
        backend_id,
        selected,
        builtin_launch: launch,
    })
}
