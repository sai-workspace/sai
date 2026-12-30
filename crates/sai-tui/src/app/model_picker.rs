//! 【模型选择】【目录合并】按已保存的模型范围显示，未指定模型的供应商独立更新目录。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::acp::ConfigOption;
use crate::i18n::t;
use crate::kernel::config_store::ModelSelection as Selection;
use crate::kernel::config_store::{ConfigUpdate, ProviderFileEntry, read_models_file};
use crate::kernel::discovery::targets::{ProviderTarget, provider_targets};
use crate::kernel::discovery::{
    DiscoveredModel, DiscoveredProviderResult, refresh_provider_models,
};
use crate::ui::overlay::{PickerItem, PickerKind, PickerState};

use super::{App, ConnectEvent, model_cache};

#[derive(Default)]
pub(super) struct ModelDirectory {
    selection: Selection,
    keys: HashMap<String, String>,
    models: HashMap<String, Vec<DiscoveredModel>>,
    pending: HashSet<String>,
}

impl ModelDirectory {
    /// 【模型选择】【停止补充】移除 provider 的刷新关联，忽略旧连接的迟到结果，保留向导的独立缓存。
    pub(super) fn stop_discovery(&mut self, provider: &str) {
        self.keys.retain(|id, _| !id.eq_ignore_ascii_case(provider));
    }

    /// 【模型接入】【恢复目录】按 key 读取内存或 dir 中非空缓存，返回可供表单修改的副本。
    pub(super) fn cached_models(
        &self,
        key: &str,
        dir: Option<&std::path::Path>,
    ) -> Vec<DiscoveredModel> {
        self.models
            .get(key)
            .filter(|models| !models.is_empty())
            .cloned()
            .or_else(|| dir.map(|dir| model_cache::read(dir, key)))
            .unwrap_or_default()
    }

    /// 【模型选择】【检查请求】无参数，返回当前连接中是否还有未完成的刷新。
    fn refreshing(&self) -> bool {
        self.keys.values().any(|key| self.pending.contains(key))
    }

    /// 【模型选择】【缓存接入结果】按发现结果 found 和表单凭据 raw_key 更新内存中的完整列表，无返回值。
    pub(super) fn remember_connected(
        &mut self,
        found: &DiscoveredProviderResult,
        raw_key: &str,
        request: &crate::kernel::ai::RequestConfig,
    ) {
        let key = model_cache::request_key(found, raw_key, &request.resolved());
        self.models.insert(key, found.models.clone());
    }
}

/// 【模型选择】【生成选项】根据后端选项和服务商目录返回分组列表，已配置的名称和参数优先。
fn model_items(option: &ConfigOption, directory: Option<&ModelDirectory>) -> Vec<PickerItem> {
    let mut items = Vec::new();
    let mut known = HashSet::new();
    for choice in &option.options {
        if directory.is_some_and(|d| !d.selection.allows(&choice.value)) {
            continue;
        }
        let provider = choice
            .value
            .split_once('/')
            .map_or_else(|| choice.description.as_str(), |(id, _)| id);
        let label = if choice.name.is_empty() {
            &choice.value
        } else {
            &choice.name
        };
        known.insert(choice.value.to_ascii_lowercase());
        items.push(PickerItem::simple(
            &choice.value,
            label,
            provider,
            choice.value == option.current_value,
        ));
    }
    if let Some(directory) = directory {
        for (provider, key) in &directory.keys {
            let Some(models) = directory.models.get(key) else {
                continue;
            };
            for model in models
                .iter()
                .filter(|m| !m.is_non_chat && !m.id.trim().is_empty())
            {
                let id = format!("{provider}/{}", model.id);
                if known.insert(id.to_ascii_lowercase()) {
                    items.push(PickerItem::simple(
                        &id,
                        &model.name,
                        provider,
                        id == option.current_value,
                    ));
                }
            }
        }
    }
    // 1. 【模型选择】【解析渠道】配置和发现结果共用完整标识，保留中间的渠道路径
    for item in &mut items {
        if let Some((_, model)) = item.id.split_once('/')
            && let Some((source, leaf)) = model.rsplit_once('/')
            && !source.is_empty()
            && !leaf.is_empty()
        {
            item.meta = source.to_owned();
            if item.label == model || item.label == item.id {
                item.label = leaf.to_owned();
            }
        }
    }
    // 2. 【模型选择】【排列分组】同一渠道保留原有顺序，外部后端的无前缀选项保持原位
    if items.iter().all(|i| i.id.contains('/')) {
        items.sort_by(|a, b| (&a.detail, &a.meta).cmp(&(&b.detail, &b.meta)));
    }
    items
}

impl App {
    /// 【模型选择】【定位缓存】无参数，返回用户缓存目录，测试时隔离在临时配置旁。
    pub(super) fn model_cache_dir(&self) -> Option<PathBuf> {
        if cfg!(test) {
            return self
                .connect_models_path()
                .map(|p| p.with_extension("cache"));
        }
        crate::paths::provider_model_cache_dir()
    }

    /// 【模型选择】【检查后端】无参数，返回当前是否使用本机内置主会话。
    fn uses_provider_directory(&self) -> bool {
        self.primary_host.is_builtin
            && self.active_backend_id == 0
            && self.child_tabs.active.is_none()
    }

    /// 【模型选择】【打开列表】以标题 title 和后端选项 option 创建弹窗，无返回值。
    pub(super) fn open_model_picker(&mut self, title: &str, option: ConfigOption) {
        let local = self.uses_provider_directory();
        if local {
            self.refresh_model_directory(&option);
        }
        let items = model_items(&option, local.then_some(&self.model_directory));
        if items.is_empty() && (!local || self.model_directory.keys.is_empty()) {
            self.toast(
                t(
                    self.tool_labels,
                    "暂无已配置凭据的模型，请先运行 /connect 接入供应商",
                    "No configured models available; run /connect to add a provider first",
                ),
                true,
            );
            return;
        }
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        let mut picker = PickerState::new(PickerKind::Model, title, items, selected);
        picker.refreshing_models = local && self.model_directory.refreshing();
        self.picker = Some(picker);
    }

    /// 【模型选择】【异步刷新】根据后端选项 option 和磁盘配置确定待更新的供应商，复用进行中的请求，无返回值。
    fn refresh_model_directory(&mut self, option: &ConfigOption) {
        let dir = self.model_cache_dir();
        self.model_directory.keys.clear();
        let Some(path) = self.connect_models_path() else {
            self.model_directory.selection = Selection::default();
            return;
        };
        let config = read_models_file(&path).unwrap_or_default();
        self.model_directory.selection = Selection::from_config(&path, &config);
        let Some(tx) = self.connect_tx.clone() else {
            return;
        };
        let visible: HashSet<_> = option
            .options
            .iter()
            .filter_map(|item| item.value.split_once('/').map(|(p, _)| p))
            .collect();

        // 1. 【模型选择】【恢复缓存】只读取当前连接的历史结果，内存命中后不再读取磁盘
        let state = &mut self.model_directory;
        let mut current = HashSet::new();
        for (id, target) in provider_targets(&config) {
            if !visible.contains(id.as_str()) && !config.providers.contains_key(&id) {
                continue;
            }
            let key = model_cache::cache_key(&target);
            current.insert(key.clone());
            if !state.selection.discovers(&id) {
                continue;
            }
            state.keys.insert(id, key.clone());
            if !state.models.contains_key(&key)
                && let Some(dir) = &dir
            {
                state
                    .models
                    .insert(key.clone(), model_cache::read(dir, &key));
            }
            // 2. 【模型选择】【并发请求】每个连接最多一个请求，失败时仍通知主循环释放标记
            if state.pending.insert(key.clone()) {
                let tx = tx.clone();
                let dir = dir.clone();
                tokio::spawn(async move {
                    let models = fetch_models(target, dir, &key).await;
                    let _ = tx.send(ConnectEvent::ModelsRefreshed { key, models });
                });
            }
        }
        // 【模型接入】【复用缓存】已勾选供应商的完整目录仅供 /connect 再次编辑时使用
        state.models.retain(|key, _| current.contains(key));
    }

    /// 【模型选择】【应用刷新】用 key 校验连接并替换成功返回的 models，保留筛选与光标，无返回值。
    pub(super) fn apply_model_refresh(
        &mut self,
        key: String,
        models: Option<Vec<DiscoveredModel>>,
    ) {
        self.model_directory.pending.remove(&key);
        if !self.model_directory.keys.values().any(|k| k == &key) {
            return;
        }
        if let Some(models) = models.filter(|m| !m.is_empty()) {
            self.model_directory.models.insert(key, models);
        }
        if !self.uses_provider_directory() {
            return;
        }
        let Some(picker) = self.picker.as_mut().filter(|p| p.kind == PickerKind::Model) else {
            return;
        };
        let Some(option) = self
            .config_options
            .iter()
            .find(|c| c.id == "model" || c.category == "model")
        else {
            return;
        };
        picker.refreshing_models = self.model_directory.refreshing();
        let focused = picker.selected_item().map(|item| item.id.clone());
        picker.items = model_items(option, Some(&self.model_directory));
        let filtered = picker.filtered();
        picker.selected = filtered
            .iter()
            .position(|(_, item)| Some(&item.id) == focused.as_ref())
            .unwrap_or_else(|| picker.selected.min(filtered.len().saturating_sub(1)));
    }

    /// 【模型选择】【切换模型】按完整模型键 id 切换，确认新增条目时先保存，返回是否已下发切换。
    pub(super) fn choose_model(&mut self, id: &str) -> bool {
        let configured = self
            .config_options
            .iter()
            .filter(|c| c.id == "model" || c.category == "model")
            .any(|c| c.options.iter().any(|o| o.value == id));
        if self.uses_provider_directory()
            && let Some(path) = self.connect_models_path()
        {
            let config = read_models_file(&path).unwrap_or_default();
            if !Selection::from_config(&path, &config).allows(id) {
                self.toast(
                    t(
                        self.tool_labels,
                        "模型配置已变更，请重新打开 /model",
                        "Model settings changed. Reopen /model.",
                    ),
                    true,
                );
                return false;
            }
        }
        if !self.uses_provider_directory() || configured {
            self.set_config_option("model", id);
            return true;
        }
        if self.save_discovered_model(id).is_err() {
            self.toast(
                t(
                    self.tool_labels,
                    "无法保存模型，请检查服务商配置后重试",
                    "Could not save model. Check provider settings and retry.",
                ),
                true,
            );
            return false;
        }
        self.primary_host.builtin_launch.provider = None;
        self.primary_host.builtin_launch.model = None;
        self.set_config_option("__reload_models__", id);
        true
    }

    /// 【模型选择】【保存新模型】按完整键 id 查找候选，在配置锁内验证连接并追加单个模型，返回保存结果。
    fn save_discovered_model(&self, id: &str) -> anyhow::Result<()> {
        let (provider, model_id) = id
            .split_once('/')
            .ok_or_else(|| anyhow::anyhow!("invalid model"))?;
        let path = self
            .connect_models_path()
            .ok_or_else(|| anyhow::anyhow!("missing config path"))?;
        let mut update = ConfigUpdate::open(&path)?;
        anyhow::ensure!(
            Selection::from_config(&path, &update.config).discovers(provider),
            "model selection changed"
        );
        let target = provider_targets(&update.config)
            .remove(provider)
            .ok_or_else(|| anyhow::anyhow!("unknown provider"))?;
        let key = model_cache::cache_key(&target);
        anyhow::ensure!(
            self.model_directory.keys.get(provider) == Some(&key),
            "provider changed"
        );
        let model = self
            .model_directory
            .models
            .get(&key)
            .and_then(|models| models.iter().find(|m| m.id == model_id))
            .ok_or_else(|| anyhow::anyhow!("unknown model"))?;
        let entry = update
            .config
            .providers
            .entry(provider.into())
            .or_insert_with(|| ProviderFileEntry {
                api: Some(target.api),
                base_url: None,
                api_key: None,
                request: Default::default(),
                cache_retention: None,
                models: Vec::new(),
            });
        if !entry
            .models
            .iter()
            .any(|m| m.id.eq_ignore_ascii_case(model_id))
        {
            let mut saved = model.to_file_entry(&target.base_url, target.api, None);
            if entry.api.is_none() {
                saved.api = Some(model.api.unwrap_or(target.api));
            }
            // 【模型选择】【校验地址】自动发现只接受同源的模型专用路径，避免凭据随候选地址转发
            if let Some(url) = &saved.base_url {
                let endpoint = reqwest::Url::parse(url)?;
                let base = reqwest::Url::parse(&target.base_url)?;
                anyhow::ensure!(
                    endpoint.origin() == base.origin(),
                    "unexpected model origin"
                );
            }
            entry.models.push(saved);
            update.save()?;
        }
        Ok(())
    }
}

/// 【模型选择】【更新缓存】按 target 请求模型，成功时更新 dir 下的 key，返回新列表或空结果。
async fn fetch_models(
    target: ProviderTarget,
    dir: Option<PathBuf>,
    key: &str,
) -> Option<Vec<DiscoveredModel>> {
    let found = refresh_provider_models(
        &target.id,
        &target.base_url,
        &target.key,
        target.api,
        &target.request,
    )
    .await
    .ok()?;
    if let Some(dir) = dir {
        let _ = model_cache::write(&dir, key, &found.models);
    }
    Some(found.models)
}
