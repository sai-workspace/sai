//! 【模型接入】【目录刷新】按同一连接恢复可编辑列表，后台更新保留当前操作。

use std::collections::HashMap;
use std::path::Path;

use super::{
    ConnectModalState, ConnectStep, EditFormState, ProbeSuccessKind, apply_model_selection,
};
use crate::app::{model_cache, model_picker::ModelDirectory};
use crate::kernel::discovery::DiscoveredProviderResult;

impl ModelDirectory {
    /// 【模型接入】【加载缓存】根据已规范化的表单 form 和缓存目录 dir 返回此前发现的模型。
    pub(super) fn cached_provider(
        &self,
        form: &EditFormState,
        dir: Option<&Path>,
    ) -> Option<DiscoveredProviderResult> {
        let mut found = DiscoveredProviderResult {
            provider_id: form.provider_id.clone(),
            base_url: form.base_url.clone(),
            api: form.protocol.resolve(&form.base_url, &form.provider_id),
            models: Vec::new(),
            catalog_enriched_count: 0,
        };
        let key =
            model_cache::request_key(&found, &form.api_key, &form.requests.provider.resolved());
        found.models = self.cached_models(&key, dir);
        (!found.models.is_empty()).then_some(found)
    }
}

impl ConnectModalState {
    /// 【模型接入】【首帧】用 form 和 found 构建列表，pending 标识后台请求，path 用于恢复已启用项。
    pub(super) fn show_models(
        &mut self,
        form: Box<EditFormState>,
        mut found: DiscoveredProviderResult,
        pending: Option<u64>,
        path: Option<&Path>,
    ) {
        let saved_path = path.filter(|_| form.is_existing);
        apply_model_selection(saved_path, &found.provider_id, &mut found.models);
        let probe_kind = match pending {
            Some(id) => ProbeSuccessKind::Cached {
                request_id: Some(id),
                context_edits: Default::default(),
                thinking_edits: Default::default(),
            },
            None => ProbeSuccessKind::Listed {
                total: found.models.len(),
            },
        };
        self.step = ConnectStep::SelectModels {
            api_key: form.api_key.clone(),
            origin_form: Some(form),
            provider_id: found.provider_id,
            base_url: found.base_url,
            api: found.api,
            models: found.models,
            default_model_id: None,
            selected_row: 0,
            filter: String::new(),
            filtering: false,
            probe_kind,
        };
    }

    /// 【模型接入】【更新列表】校验 id 和连接，按 path 恢复旧配置，更新目录 directory 与弹窗。空结果保留原列表。
    pub(super) fn apply_refresh(
        &mut self,
        id: u64,
        result: Option<DiscoveredProviderResult>,
        directory: &mut ModelDirectory,
        path: Option<&Path>,
    ) {
        let before = self.filtered_model_indices();
        let ConnectStep::SelectModels {
            origin_form,
            provider_id,
            base_url,
            api,
            api_key,
            models,
            selected_row,
            default_model_id,
            probe_kind,
            ..
        } = &mut self.step
        else {
            return;
        };
        let ProbeSuccessKind::Cached {
            request_id,
            context_edits,
            thinking_edits,
        } = probe_kind
        else {
            return;
        };
        if *request_id != Some(id) {
            return;
        }
        *request_id = None;
        let Some(mut found) = result.filter(|r| {
            !r.models.is_empty()
                && r.provider_id == *provider_id
                && r.base_url == *base_url
                && r.api == *api
        }) else {
            return;
        };
        // 1. 原始目录与表单编辑分开，未修改的参数使用新数据
        if let Some(form) = origin_form.as_deref() {
            directory.remember_connected(&found, api_key, &form.requests.provider);
        }
        let saved_path = path.filter(|_| origin_form.as_ref().is_some_and(|f| f.is_existing));
        apply_model_selection(saved_path, provider_id, &mut found.models);
        let focused = before
            .get(*selected_row)
            .and_then(|&i| models.get(i))
            .map(|m| m.id.clone());
        let old: HashMap<_, _> = models.iter().map(|m| (m.id.as_str(), m)).collect();
        for model in &mut found.models {
            if let Some(prev) = old.get(model.id.as_str()) {
                model.selected = prev.selected;
                if context_edits.contains(&model.id) {
                    model.context_window = prev.context_window;
                }
                if thinking_edits.contains(&model.id) {
                    model.reasoning = prev.reasoning;
                    model.thinking_levels.clone_from(&prev.thinking_levels);
                }
            }
        }
        // 2. 只保留仍存在的默认模型，按过滤后的索引找回光标
        *models = found.models;
        if default_model_id
            .as_ref()
            .is_some_and(|id| !models.iter().any(|m| &m.id == id))
        {
            *default_model_id = None;
        }
        *probe_kind = ProbeSuccessKind::Listed {
            total: models.len(),
        };
        let visible = self.filtered_model_indices();
        if let ConnectStep::SelectModels {
            models,
            selected_row,
            ..
        } = &mut self.step
        {
            *selected_row = visible
                .iter()
                .position(|&i| Some(&models[i].id) == focused.as_ref())
                .unwrap_or_else(|| (*selected_row).min(visible.len().saturating_sub(1)));
        }
    }
}
