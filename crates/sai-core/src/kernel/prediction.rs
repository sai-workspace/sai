//! 【输入预测】【共享设置】统一两端的模型列表、命令参数与 agent.json 增量写入。

use std::path::Path;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use super::BuiltinLaunchConfig;
use super::config::ModelRegistry;
use super::config_store::{ConfigUpdate, ModelSelection, ModelsFile, load_config_checked};

/// 【输入预测】【磁盘配置】未指定独立模型时继承实际完成正文的模型。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct PredictionConfig {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl Default for PredictionConfig {
    /// 【输入预测】【初始化】无参数，返回默认开启、跟随正文模型的配置。
    fn default() -> Self {
        Self {
            enabled: true,
            model: None,
        }
    }
}

impl PredictionConfig {
    /// 【输入预测】【规范键名】读取 file，返回去除空白和默认占位的配置。
    fn normalized(file: &ModelsFile) -> Self {
        let mut config = file.prediction.clone().unwrap_or_default();
        config.model = config
            .model
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty() && !key.eq_ignore_ascii_case("auto"))
            .map(str::to_owned);
        config
    }

    /// 【输入预测】【核对授权范围】根据 launch 和 file 生成运行值，已移除的连接不能借用目录同名预设。
    pub(crate) fn from_file(launch: &BuiltinLaunchConfig, file: &ModelsFile) -> Self {
        let mut config = Self::normalized(file);
        if let Some(key) = config.model.as_deref()
            && let Some(path) = launch
                .models_path
                .clone()
                .or_else(crate::paths::kernel_models_path)
            && !allowed(&ModelSelection::from_config(&path, file), launch, key)
        {
            config.enabled = false;
        }
        config
    }

    /// 【输入预测】【当前选项】无参数，返回供选择器定位的模型键或开关名称。
    pub fn selected(&self) -> &str {
        if self.enabled {
            self.model.as_deref().unwrap_or("auto")
        } else {
            "off"
        }
    }
}

/// 【输入预测】【可选模型】按 selection 和 launch 检查 key，允许桌面设置独立注入的模型。
fn allowed(selection: &ModelSelection, launch: &BuiltinLaunchConfig, key: &str) -> bool {
    selection.allows(key) || (key.starts_with("winc/") && launch.winc_bridge.is_some())
}

/// 【输入预测】【选择器】使用本地配置构建选项，避免外部后端的同名模型混入。
pub struct PredictionMenu {
    pub config: PredictionConfig,
    pub models: Vec<(String, String)>,
}

impl PredictionMenu {
    /// 【输入预测】【加载选项】使用 path 所在配置组和宿主 launch，返回当前配置与模型键、显示名列表。
    pub fn load(path: &Path, launch: &BuiltinLaunchConfig) -> Result<Self> {
        let file = load_config_checked(path)?.unwrap_or_default();
        Ok(Self::from_file(path, launch, file))
    }

    /// 【输入预测】【构建选项】按 path 对应的 file 和宿主 launch 返回已接入且允许选择的模型。
    fn from_file(path: &Path, launch: &BuiltinLaunchConfig, file: ModelsFile) -> Self {
        let mut config = PredictionConfig::normalized(&file);
        let selection = ModelSelection::from_config(path, &file);
        let registry = ModelRegistry::from_config(launch, Some(file));
        let mut models: Vec<_> = registry
            .sorted_models()
            .into_iter()
            .filter(|model| model.is_configured() && allowed(&selection, launch, &model.full_key()))
            .map(|model| (model.full_key(), model.name.clone()))
            .collect();
        models.sort_unstable();
        // 1. 【输入预测】【失效模型】独立模型被移除后，选择器须反映暂停状态，不把跟随正文显示为生效项
        if let Some(key) = &config.model
            && !models.iter().any(|(id, _)| id.eq_ignore_ascii_case(key))
        {
            config.enabled = false;
        }
        Self { config, models }
    }

    /// 【输入预测】【保存选择】将命令参数或选项 arg 应用到 path，按 launch 校验可用模型，返回保存后的设置。
    pub fn save(path: &Path, launch: &BuiltinLaunchConfig, arg: &str) -> Result<PredictionConfig> {
        // 1. 【输入预测】【锁内校验】使用保存时的配置重新确认候选，避免恢复已经移除的供应商
        let mut update = ConfigUpdate::open(path)?;
        let mut config = PredictionConfig::normalized(&update.config);
        let arg = arg.trim();
        let key = arg.strip_prefix("model ").unwrap_or(arg).trim();
        match key {
            "off" => config.enabled = false,
            "on" => config.enabled = true,
            "auto" | "reset" => config = PredictionConfig::default(),
            key if key.contains('/') => {
                config.model = Some(key.to_owned());
                config.enabled = true;
            }
            _ => bail!("/predict [on|off|auto|model provider/model]"),
        }
        if config.enabled
            && let Some(key) = &mut config.model
        {
            let menu = Self::from_file(path, launch, update.config.clone());
            let Some((id, _)) = menu
                .models
                .into_iter()
                .find(|(id, _)| id.eq_ignore_ascii_case(key))
            else {
                bail!("{key} · /predict model");
            };
            *key = id;
        }
        // 2. 【输入预测】【增量保存】仅修改预测设置，保留正文模型和其他独立配置
        update.config.prediction = (config != PredictionConfig::default()).then(|| config.clone());
        update.save()?;
        Ok(config)
    }
}
