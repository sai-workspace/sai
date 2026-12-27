//! 【模型目录】【启动选择】对显式参数严格匹配，保留历史配置和宿主的默认选择规则。

use anyhow::{Result, bail, ensure};

use super::{BuiltinLaunchConfig, ModelRegistry, ModelSpec, ThinkingLevel};
use crate::kernel::config_store::load_config_checked;
use crate::kernel::session::SessionModelSelection;

impl ModelRegistry {
    /// 【模型目录】【校验加载】按 launch 指定的路径读取目录，返回注册表或配置错误。
    pub fn load_checked(launch: &BuiltinLaunchConfig) -> Result<Self> {
        let path = launch
            .models_path
            .clone()
            .or_else(crate::paths::kernel_models_path);
        let config = path
            .as_deref()
            .map(load_config_checked)
            .transpose()?
            .flatten();
        Ok(Self::from_config(launch, config))
    }

    /// 【模型目录】【恢复历史】根据历史记录 prior 查找原模型，旧模型缺失时沿用当前目录默认值。
    pub fn history_model(&self, prior: &SessionModelSelection) -> ModelSpec {
        prior
            .model
            .as_ref()
            .and_then(|(p, m)| self.find_or_derive(&format!("{p}/{m}")))
            .unwrap_or_else(|| self.default_model())
    }

    /// 【模型目录】【恢复选择】为历史记录 prior 和本次启动参数 launch 计算实际模型与等级。
    /// selected 仅在当前会话是显式恢复目标时为真，其他分支继续使用历史记录。
    pub(crate) fn restore_selection(
        &self,
        prior: &SessionModelSelection,
        launch: &BuiltinLaunchConfig,
        selected: bool,
    ) -> (ModelSpec, ThinkingLevel) {
        let model = if selected && launch.model.is_some() {
            self.default_model()
        } else {
            self.history_model(prior)
        };
        let explicit = if selected { launch.thinking } else { None };
        let fallback = if launch.thinking.is_some() {
            ThinkingLevel::Off
        } else {
            self.default_thinking()
        };
        let thinking = model.clamp_thinking(explicit.or(prior.thinking).unwrap_or(fallback));
        (model, thinking)
    }

    /// 【模型目录】【解析参数】按 provider 和 query 选择模型，返回模型与显式指定的思考等级。
    /// 未指定模型时使用历史模型 fallback 或目录默认项，thinking 与简写后缀须一致。
    pub fn select_model(
        &self,
        provider: Option<&str>,
        query: Option<&str>,
        thinking: Option<ThinkingLevel>,
        fallback: Option<&ModelSpec>,
    ) -> Result<(ModelSpec, Option<ThinkingLevel>)> {
        let provider = provider.map(str::trim);
        let default = self.default_model();
        let current = fallback.unwrap_or(&default);
        // 1. 【模型目录】【识别供应商】限制查找范围，避免指定供应商后仍切换到其他供应商
        let candidates: Vec<_> = self
            .models
            .iter()
            .filter(|m| provider.is_none_or(|p| m.provider.eq_ignore_ascii_case(p)))
            .collect();
        if let Some(p) = provider {
            ensure!(
                !candidates.is_empty(),
                "未知供应商 `{p}`，请用 `sai models` 查看目录"
            );
        }
        // 2. 【模型目录】【完整 ID 优先】只有原文未命中时才解释等级后缀
        let (model, suffix) = if let Some(raw) = query.map(str::trim) {
            if let Some(model) = match_id(&candidates, raw, provider.is_some())? {
                (model, None)
            } else if let Some((id, level)) = raw.rsplit_once(':')
                && let Some(model) = match_id(&candidates, id, provider.is_some())?
            {
                let Some(level) = ThinkingLevel::parse(level) else {
                    bail!(
                        "无法识别 `{raw}`，{} 支持的思考等级为 {}",
                        model.full_key(),
                        levels(model)
                    );
                };
                (model, Some(level))
            } else {
                let scope = provider
                    .map(|p| format!("供应商 `{p}` 下"))
                    .unwrap_or_default();
                bail!("{scope}找不到模型 `{raw}`，请用 `sai models` 查看完整 ID");
            }
        } else if let Some(p) = provider {
            let model = [current, &default]
                .into_iter()
                .find(|m| m.provider.eq_ignore_ascii_case(p))
                .or_else(|| candidates.iter().copied().find(|m| m.is_configured()))
                .unwrap_or(candidates[0]);
            (model, None)
        } else {
            (current, None)
        };
        // 3. 【模型目录】【校验等级】显式选择必须可用，自动偏好仍可按目录规则就近匹配
        if let (Some(arg), Some(inline)) = (thinking, suffix) {
            ensure!(
                arg == inline,
                "--thinking {} 与模型后缀 :{} 冲突，请只指定一个等级",
                arg.as_str(),
                inline.as_str()
            );
        }
        let requested = thinking.or(suffix);
        if let Some(level) = requested {
            ensure!(
                model.effective_thinking_levels().contains(&level),
                "{} 不支持思考等级 `{}`，可选值为 {}",
                model.full_key(),
                level.as_str(),
                levels(model)
            );
        }
        Ok((model.clone(), requested))
    }
}

/// 【模型目录】【展示能力】返回 model 当前允许的所有思考等级。
fn levels(model: &ModelSpec) -> String {
    model
        .effective_thinking_levels()
        .iter()
        .map(|level| level.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// 【模型目录】【消除歧义】在 candidates 中匹配 id，已限定供应商 scoped 时优先视作原始 ID。
/// 返回唯一模型或空值，多个可选供应商时返回可直接使用的完整 ID。
fn match_id<'a>(
    candidates: &[&'a ModelSpec],
    id: &str,
    scoped: bool,
) -> Result<Option<&'a ModelSpec>> {
    let mut matches: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|m| m.id.eq_ignore_ascii_case(id))
        .collect();
    if (!scoped || matches.is_empty())
        && let Some(found) = candidates
            .iter()
            .copied()
            .find(|m| m.full_key().eq_ignore_ascii_case(id))
    {
        return Ok(Some(found));
    }
    if matches.len() > 1 && matches.iter().any(|m| m.is_configured()) {
        matches.retain(|m| m.is_configured());
    }
    if matches.len() > 1 {
        let ids = matches
            .iter()
            .map(|m| m.full_key())
            .collect::<Vec<_>>()
            .join(", ");
        bail!("模型 ID `{id}` 对应多个供应商，请指定 --provider 或使用完整 ID（{ids}）");
    }
    Ok(matches.first().copied())
}

/// 【模型目录】【宿主选择】按 launch 和文件默认值选择启动模型，返回完整键与默认思考等级。
pub(super) fn initial_model(
    models: &[ModelSpec],
    launch: &BuiltinLaunchConfig,
    file_provider: Option<String>,
    file_model: Option<String>,
) -> (String, ThinkingLevel) {
    // 1. 【模型目录】【字面匹配】保留模型 ID 内的斜线、冒号以及与等级同名的标签
    let provider = launch.provider.as_deref();
    let model = launch.model.as_deref();
    let exact = model.and_then(|id| {
        let id = id.trim();
        let scoped = provider.or(file_provider.as_deref()).and_then(|p| {
            models
                .iter()
                .find(|m| m.provider.eq_ignore_ascii_case(p) && m.id.eq_ignore_ascii_case(id))
        });
        let full = models
            .iter()
            .find(|m| m.full_key().eq_ignore_ascii_case(id));
        let preferred = if provider.is_some() {
            scoped.or(full)
        } else {
            full.or(scoped)
        };
        preferred.or_else(|| models.iter().find(|m| m.id.eq_ignore_ascii_case(id)))
    });
    if let Some(found) = exact {
        return (found.full_key(), launch.thinking.unwrap_or_default());
    }
    // 2. 【模型目录】【兼容简写】旧宿主仍可传入带等级的模型规格
    let (p, m, suffix) = parse_model_shorthand(provider, model);
    let key = resolve_initial_model(
        models,
        p.or(file_provider).as_deref(),
        m.or(file_model).as_deref(),
    );
    (key, launch.thinking.or(suffix).unwrap_or_default())
}

/// 解析 `provider/model:thinking` 形式简写参数。
///
/// 参数:
/// - `provider_arg`: 显式 `--provider` 参数
/// - `model_arg`: 显式 `--model` 参数
///
/// 返回:
/// - `(供应商, 模型名, 思考等级)` 三元组
pub fn parse_model_shorthand(
    provider_arg: Option<&str>,
    model_arg: Option<&str>,
) -> (Option<String>, Option<String>, Option<ThinkingLevel>) {
    let mut provider = provider_arg
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let Some(raw_model) = model_arg.map(str::trim).filter(|s| !s.is_empty()) else {
        return (provider, None, None);
    };

    // 1. 若末尾携带 `:thinking` 后缀且为合法思考等级，拆离出来
    let (without_think, thinking) = match raw_model.rsplit_once(':') {
        Some((left, right)) if ThinkingLevel::parse(right).is_some() => {
            (left, ThinkingLevel::parse(right))
        }
        _ => (raw_model, None),
    };

    // 2. 若包含 `provider/model` 前缀，拆离供应商名
    let model_id = match without_think.split_once('/') {
        Some((p, m)) if !p.is_empty() && !m.is_empty() => {
            if provider.is_none() {
                provider = Some(p.to_string());
            }
            m.to_string()
        }
        _ => without_think.to_string(),
    };
    (provider, Some(model_id), thinking)
}

/// 【模型目录】【解析默认项】从 models 中按 provider 与 model 解析配置，返回启动时使用的完整模型键。
fn resolve_initial_model(
    models: &[ModelSpec],
    provider: Option<&str>,
    model: Option<&str>,
) -> String {
    // 1. 【模型目录】【匹配设置】先按供应商与原始 ID 匹配，再兼容只保存模型名的设置
    if let (Some(p), Some(m)) = (provider, model)
        && let Some(found) = models
            .iter()
            .find(|x| x.provider.eq_ignore_ascii_case(p) && x.id.eq_ignore_ascii_case(m))
    {
        return found.full_key();
    }
    if let Some(m) = model
        && let Some(found) = models
            .iter()
            .find(|x| x.full_key().eq_ignore_ascii_case(m) || x.id.eq_ignore_ascii_case(m))
    {
        return found.full_key();
    }
    // 2. 【模型目录】【选择默认项】保留密钥优先级，同时识别自定义请求头和本机免密服务
    let mut candidates = models
        .iter()
        .filter(|m| provider.is_none_or(|p| m.provider.eq_ignore_ascii_case(p)));
    candidates
        .clone()
        .find(|m| m.resolve_api_key().is_some())
        .or_else(|| candidates.clone().find(|m| m.is_configured()))
        .or_else(|| candidates.next())
        .or_else(|| models.iter().find(|m| m.is_configured()))
        .or_else(|| models.first())
        .map(ModelSpec::full_key)
        .unwrap_or_else(|| "anthropic/claude-sonnet-4-6".into())
}
